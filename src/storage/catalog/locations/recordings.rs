//! Journals volume-scoped recording retirement before filesystem removal.

use super::{Kind, Location, Object, Publication, Reply, bump_revision, to_u64};
mod bytes;
#[cfg(test)]
pub(in crate::storage::catalog) use bytes::READ_UNOWNED_SQL;

#[cfg(test)]
#[path = "recordings/bytes_tests.rs"]
mod bytes_tests;

impl super::RecordingCatalogHandle {
    pub(crate) fn legacy_recording_bytes(&self) -> anyhow::Result<u64> {
        match self.volume_location_read_only_retried(super::Request::LegacyRecordingBytes, None)? {
            Reply::Bytes(bytes) => Ok(bytes),
            _ => unreachable!("legacy byte count reply"),
        }
    }
}

pub(super) enum LegacyBytesScan {
    Total(u64),
    Negative,
    Overflow,
}

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn legacy_bytes_read_only(
    connection: &turso::Connection,
) -> anyhow::Result<Option<u64>> {
    match bytes::read_unowned(connection).await? {
        bytes::UnownedTotal::Available(total) => Ok(Some(total)),
        bytes::UnownedTotal::Unavailable | bytes::UnownedTotal::Missing => Ok(None),
    }
}

#[tracing::instrument(level = "trace", skip_all)]
pub(super) async fn legacy_bytes(connection: &turso::Connection) -> anyhow::Result<u64> {
    match bytes::read_unowned(connection).await? {
        bytes::UnownedTotal::Available(total) => return Ok(total),
        bytes::UnownedTotal::Unavailable => {
            if !connection.is_autocommit()? {
                let total = compute_legacy_bytes_uncached(connection).await?;
                let _ = bytes::store_unowned(connection, total).await;
                return Ok(total);
            }
            return heal_and_read_unowned(connection).await;
        }
        bytes::UnownedTotal::Missing => {}
    }
    compute_legacy_bytes_uncached(connection).await
}

pub(super) async fn read_snapshot_uncached(connection: &turso::Connection) -> anyhow::Result<u64> {
    if connection.execute_batch("BEGIN").await.is_err() {
        return compute_legacy_bytes_uncached(connection).await;
    }
    let result = compute_legacy_bytes_uncached(connection).await;
    super::rollback(connection).await?;
    result
}

async fn heal_and_read_unowned(connection: &turso::Connection) -> anyhow::Result<u64> {
    // Acquire an immediate write lock before scanning so triggers cannot race the stored baseline.
    if connection.execute_batch("BEGIN IMMEDIATE").await.is_err() {
        return read_snapshot_uncached(connection).await;
    }
    let result: anyhow::Result<(u64, bool)> = async {
        if let bytes::UnownedTotal::Available(total) = bytes::read_unowned(connection).await? {
            return Ok((total, false));
        }
        let total = compute_legacy_bytes_uncached(connection).await?;
        Ok((total, bytes::store_unowned(connection, total).await.is_ok()))
    }
    .await;
    match result {
        Ok((total, true)) => {
            if connection.execute_batch("COMMIT").await.is_err() {
                super::rollback(connection).await?;
            }
            Ok(total)
        }
        Ok((total, false)) => {
            super::rollback(connection).await?;
            Ok(total)
        }
        Err(error) => {
            super::rollback(connection).await?;
            Err(error)
        }
    }
}

async fn compute_legacy_bytes_uncached(connection: &turso::Connection) -> anyhow::Result<u64> {
    if !has_active_recording_allocations(connection).await?
        && let Some(total) = bytes::read(connection).await?
    {
        return Ok(total);
    }
    match scan_legacy_bytes(connection).await? {
        LegacyBytesScan::Total(total) => Ok(total),
        LegacyBytesScan::Negative => Err(anyhow::anyhow!("negative legacy recording bytes")),
        LegacyBytesScan::Overflow => Err(anyhow::anyhow!("legacy recording byte total overflow")),
    }
}

pub(super) async fn has_active_recording_allocations(
    connection: &turso::Connection,
) -> anyhow::Result<bool> {
    Ok(super::super::query_optional_row_cached(
        connection,
        "SELECT 1 FROM storage_volume_allocations
        INDEXED BY storage_active_recording_allocations
        WHERE kind='recording' AND state!='cancelled' LIMIT 1",
        (),
    )
    .await?
    .is_some())
}

pub(super) async fn scan_legacy_bytes(
    connection: &turso::Connection,
) -> anyhow::Result<LegacyBytesScan> {
    const MAX_LEGACY_SCAN_ROWS: usize = 1_000_000;
    const PATH_POINT_LOOKUP_LIMIT: usize = 8;
    // ponytail: Let Turso filter object_id ownership via its proven indexed NOT EXISTS plan first;
    // check destination_path aliases only for rows without a matching object_id.
    let mut rows = connection
        .query(
            "SELECT r.path, r.file_bytes
             FROM recording_files AS r
             WHERE NOT EXISTS (
                 SELECT 1 FROM storage_volume_allocations AS a
                 WHERE a.kind = 'recording' AND a.object_id = r.id AND a.state != 'cancelled'
             )",
            (),
        )
        .await?;
    let mut candidates = Vec::new();
    for _ in 0..MAX_LEGACY_SCAN_ROWS {
        let Some(row) = rows.next().await? else {
            break;
        };
        candidates.push((row.get::<String>(0)?, row.get::<i64>(1)?));
    }
    anyhow::ensure!(
        rows.next().await?.is_none(),
        "recording file scan exceeded row bound"
    );
    drop(rows);
    if candidates.is_empty() {
        return Ok(LegacyBytesScan::Total(0));
    }
    if candidates.len() <= PATH_POINT_LOOKUP_LIMIT {
        return sum_unowned_point_lookups(connection, candidates).await;
    }
    sum_unowned_with_path_set(connection, candidates, MAX_LEGACY_SCAN_ROWS).await
}

async fn sum_unowned_point_lookups(
    connection: &turso::Connection,
    candidates: Vec<(String, i64)>,
) -> anyhow::Result<LegacyBytesScan> {
    let mut total = 0_i64;
    for (path, file_bytes) in candidates {
        let normalized = path.replace('\\', "/");
        let mut matched = connection
            .query(
                "SELECT 1 FROM storage_volume_allocations
                 WHERE kind = 'recording'
                   AND destination_path = ?1 COLLATE NOCASE
                   AND state != 'cancelled'
                 LIMIT 1",
                [normalized],
            )
            .await?;
        let owned = matched.next().await?.is_some();
        drop(matched);
        if !owned {
            if file_bytes < 0 {
                return Ok(LegacyBytesScan::Negative);
            }
            let Some(next) = total.checked_add(file_bytes) else {
                return Ok(LegacyBytesScan::Overflow);
            };
            total = next;
        }
    }
    Ok(LegacyBytesScan::Total(to_u64(
        total,
        "legacy recording bytes",
    )?))
}

async fn sum_unowned_with_path_set(
    connection: &turso::Connection,
    candidates: Vec<(String, i64)>,
    max_rows: usize,
) -> anyhow::Result<LegacyBytesScan> {
    let mut paths = std::collections::HashSet::new();
    let mut alloc_rows = connection
        .query(
            "SELECT destination_path FROM storage_volume_allocations
             WHERE kind = 'recording' AND state != 'cancelled'",
            (),
        )
        .await?;
    for _ in 0..max_rows {
        let Some(row) = alloc_rows.next().await? else {
            break;
        };
        if let Some(path) = row.get::<Option<String>>(0)? {
            paths.insert(path.replace('\\', "/").to_ascii_lowercase());
        }
    }
    anyhow::ensure!(
        alloc_rows.next().await?.is_none(),
        "recording allocation scan exceeded row bound"
    );
    drop(alloc_rows);
    let mut total = 0_i64;
    for (path, file_bytes) in candidates {
        let normalized = path.replace('\\', "/").to_ascii_lowercase();
        if !paths.contains(&normalized) {
            if file_bytes < 0 {
                return Ok(LegacyBytesScan::Negative);
            }
            let Some(next) = total.checked_add(file_bytes) else {
                return Ok(LegacyBytesScan::Overflow);
            };
            total = next;
        }
    }
    Ok(LegacyBytesScan::Total(to_u64(
        total,
        "legacy recording bytes",
    )?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Capacity,
    DiskPressure,
    Expiry,
}

impl Reason {
    const fn deletion(self) -> super::super::CatalogDeletionReason {
        match self {
            Self::Capacity => super::super::CatalogDeletionReason::ArchiveLimit,
            Self::DiskPressure => super::super::CatalogDeletionReason::DiskPressure,
            Self::Expiry => super::super::CatalogDeletionReason::RetentionExpiry,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Begin {
        volume: String,
        reason: Reason,
    },
    Expire {
        volume: String,
        recording_id: String,
    },
    Load(String),
    Complete(Publication),
    Acknowledge(String),
}

impl Action {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        match self {
            Self::Expire {
                volume,
                recording_id,
            } => {
                super::identifier(volume)?;
                super::identifier(recording_id)
            }
            Self::Begin { volume, .. } => super::identifier(volume),
            Self::Load(id) | Self::Acknowledge(id) => super::identifier(id),
            Self::Complete(evidence) => super::validate_publication(evidence),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub operation: String,
    pub location: Location,
    pub reason: Reason,
    pub complete: bool,
    pub acknowledged: bool,
}

pub(super) async fn initialize(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute_batch("CREATE TABLE IF NOT EXISTS storage_recording_retirements (
        operation TEXT PRIMARY KEY REFERENCES storage_volume_allocations(operation),
        recording_id TEXT NOT NULL UNIQUE,
        volume_id TEXT NOT NULL,
        reason TEXT NOT NULL CHECK(reason IN ('archive_limit','disk_pressure')),
        complete INTEGER NOT NULL DEFAULT 0 CHECK(complete IN (0,1)),
        acknowledged INTEGER NOT NULL DEFAULT 0 CHECK(acknowledged IN (0,1))
    );
    CREATE INDEX IF NOT EXISTS storage_recording_retirement_pending ON storage_recording_retirements(volume_id,acknowledged);
    CREATE TRIGGER IF NOT EXISTS storage_recording_retirement_update_fence
    BEFORE UPDATE ON recording_files WHEN EXISTS(SELECT 1 FROM storage_recording_retirements WHERE recording_id=OLD.id AND complete=0)
    BEGIN SELECT RAISE(ABORT,'recording retirement owns this object'); END;").await?;
    super::super::ensure_column(
        connection,
        "storage_recording_retirements",
        "retention_expiry",
        "INTEGER NOT NULL DEFAULT 0 CHECK(retention_expiry IN(0,1))",
    )
    .await?;
    bytes::initialize(connection).await?;
    Ok(())
}

pub(super) async fn dispatch(
    connection: &turso::Connection,
    action: Action,
) -> anyhow::Result<Reply> {
    match action {
        Action::Begin { volume, reason } => {
            return Ok(Reply::RecordingRetirement(
                begin(connection, &volume, reason, None)
                    .await?
                    .map(Box::new),
            ));
        }
        Action::Expire {
            volume,
            recording_id,
        } => {
            return Ok(Reply::RecordingRetirement(
                begin(connection, &volume, Reason::Expiry, Some(&recording_id))
                    .await?
                    .map(Box::new),
            ));
        }
        Action::Load(id) => {
            return Ok(Reply::RecordingRetirement(
                load(connection, &id).await?.map(Box::new),
            ));
        }
        Action::Complete(evidence) => complete(connection, &evidence).await?,
        Action::Acknowledge(id) => {
            let job = load(connection, &id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("recording retirement is missing"))?;
            anyhow::ensure!(job.complete, "recording retirement is not complete");
            connection
                .execute(
                    "UPDATE storage_recording_retirements SET acknowledged=1 WHERE operation=?1",
                    [id],
                )
                .await?;
        }
    }
    Ok(Reply::Bound)
}

const SPARSE_VOLUME_RECORDINGS_MAX: i64 = 256;

const CANDIDATE_FENCES_SQL: &str = "
    AND (?3=0 OR (r.retention_generation=(SELECT generation FROM recording_retention_runtime WHERE singleton=1)
        AND EXISTS(SELECT 1 FROM recording_retention_policies p WHERE p.camera_id=r.source_id OR p.camera_id='')
        AND EXISTS(SELECT 1 FROM recording_retention_decisions d WHERE d.recording_id=r.id)))
    AND NOT EXISTS(SELECT 1 FROM recording_retention_camera_work w WHERE w.camera_id=r.source_id)
    AND NOT EXISTS(SELECT 1 FROM recording_retention_decisions d WHERE d.recording_id=r.id AND d.deadline_ms>?2)
    AND NOT EXISTS(SELECT 1 FROM storage_recording_retirements WHERE recording_id=r.id)
    AND NOT EXISTS(SELECT 1 FROM archive_replicas q WHERE q.kind='recording' AND q.recording_id=r.id AND (q.state IN('ready','deleting') OR q.local_evicted!=0))
    AND NOT EXISTS(SELECT 1 FROM recording_maintenance_claims c WHERE c.recording_id=r.id AND c.active=1)
    AND NOT EXISTS(SELECT 1 FROM recording_maintenance_claims c WHERE c.active=1 AND replace(c.path,char(92),'/') COLLATE NOCASE=a.destination_path)
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.kind='recording' AND m.object_id=r.id AND m.phase NOT IN ('complete','cancelled'))
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.kind='recording' AND m.object_id=r.id AND m.receipt_acknowledged=0)
    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.source_operation=a.operation AND m.phase IN ('published','retiring','complete'))";

fn sparse_volume_candidate_query_sql() -> String {
    // ponytail: Drive sparse volumes from storage_volume_object_page so sibling dense volumes are not scanned.
    format!(
        "SELECT a.operation,r.id FROM storage_volume_allocations a INDEXED BY storage_volume_object_page
        JOIN recording_files r ON r.id=a.object_id
        WHERE a.volume_id=?1 AND a.state='published' AND a.kind='recording'
        AND r.finalized=1 AND r.protected=0 AND r.cleanup_pending=0 AND r.retention_pending=0
        {CANDIDATE_FENCES_SQL}
        ORDER BY r.started_at_ms,r.id LIMIT 1"
    )
}

fn candidate_query_sql(by_id: bool) -> String {
    // ponytail: Drive the unordered oldest-first scan through recording_files_retirement_order and
    // split maintenance claim OR checks so every fence uses an index seek with zero temp sort.
    // Multi-dense-volume setups above SPARSE_VOLUME_RECORDINGS_MAX still scan past sibling rows;
    // add a per-volume ordered index if multiple dense recording volumes share one catalog.
    if by_id {
        format!(
            "SELECT a.operation,r.id FROM recording_files r
            JOIN storage_volume_allocations a ON a.kind='recording' AND a.object_id=r.id
            WHERE r.id=?4 AND a.volume_id=?1 AND a.state='published'
            AND r.finalized=1 AND r.protected=0 AND r.cleanup_pending=0 AND r.retention_pending=0
            {CANDIDATE_FENCES_SQL}
            LIMIT 1"
        )
    } else {
        format!(
            "SELECT a.operation,r.id FROM recording_files r INDEXED BY recording_files_retirement_order
            JOIN storage_volume_allocations a ON a.kind='recording' AND a.object_id=r.id
            WHERE r.finalized=1 AND r.protected=0 AND r.cleanup_pending=0 AND r.retention_pending=0
            AND a.volume_id=?1 AND a.state='published'
            {CANDIDATE_FENCES_SQL}
            ORDER BY r.started_at_ms,r.id LIMIT 1"
        )
    }
}

async fn count_published_recordings_bounded(
    connection: &turso::Connection,
    volume: &str,
) -> anyhow::Result<i64> {
    let limit = SPARSE_VOLUME_RECORDINGS_MAX + 1;
    let mut rows = connection
        .query(
            "SELECT COUNT(*) FROM (
                SELECT 1 FROM storage_volume_allocations INDEXED BY storage_volume_object_page
                WHERE volume_id=?1 AND state='published' AND kind='recording'
                LIMIT ?2
            )",
            turso::params![volume, limit],
        )
        .await?;
    let count = rows
        .next()
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or(0);
    Ok(count)
}

async fn is_writable_binding(connection: &turso::Connection, volume: &str) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT 1 FROM storage_volume_bindings WHERE id=?1 AND writable=1 LIMIT 1",
            [volume],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

async fn select_retirement_candidate(
    connection: &turso::Connection,
    volume: &str,
    reason: Reason,
    recording_id: Option<&str>,
) -> anyhow::Result<Option<(String, String)>> {
    let now_ms = super::super::retention::now_ms()?;
    let expiry = i64::from(matches!(reason, Reason::Expiry));
    let mut rows = if let Some(id) = recording_id {
        let sql = candidate_query_sql(true);
        connection
            .query(&sql, turso::params![volume, now_ms, expiry, id])
            .await?
    } else {
        let published_count = count_published_recordings_bounded(connection, volume).await?;
        if published_count == 0 {
            return Ok(None);
        }
        let sql = if published_count <= SPARSE_VOLUME_RECORDINGS_MAX {
            sparse_volume_candidate_query_sql()
        } else {
            candidate_query_sql(false)
        };
        connection
            .query(&sql, turso::params![volume, now_ms, expiry])
            .await?
    };
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some((row.get(0)?, row.get(1)?)))
}

async fn begin(
    connection: &turso::Connection,
    volume: &str,
    reason: Reason,
    recording_id: Option<&str>,
) -> anyhow::Result<Option<Job>> {
    let mut pending = connection.query("SELECT operation FROM storage_recording_retirements WHERE volume_id=?1 AND acknowledged=0 LIMIT 1", [volume]).await?;
    if let Some(row) = pending.next().await? {
        let id: String = row.get(0)?;
        drop(pending);
        return load(connection, &id).await;
    }
    drop(pending);
    super::super::retention::runtime::ensure_admission_ready(connection).await?;
    if !is_writable_binding(connection, volume).await? {
        return Ok(None);
    }
    let Some((operation, recording)) =
        select_retirement_candidate(connection, volume, reason, recording_id).await?
    else {
        return Ok(None);
    };
    super::super::retention::ensure_cleanup_allowed(connection, &recording).await?;
    let expiry = matches!(reason, Reason::Expiry);
    let journal_reason = if expiry {
        super::super::CatalogDeletionReason::ArchiveLimit
    } else {
        reason.deletion()
    };
    connection.execute("INSERT INTO storage_recording_retirements(operation,recording_id,volume_id,reason,retention_expiry) VALUES (?1,?2,?3,?4,?5)",
        turso::params![operation.clone(), recording, volume, journal_reason.as_str(),i64::from(expiry)]).await?;
    connection
        .execute(
            "UPDATE storage_volume_archives SET done=1 WHERE operation=?1",
            [operation.as_str()],
        )
        .await?;
    bump_revision(connection).await?;
    load(connection, &operation).await
}

async fn load(connection: &turso::Connection, operation: &str) -> anyhow::Result<Option<Job>> {
    let mut rows = connection.query("SELECT r.recording_id,a.volume_id,a.generation,a.relative_key,a.location_revision,a.bytes,a.file_identity,a.digest,r.complete,r.acknowledged,r.reason,r.retention_expiry FROM storage_recording_retirements r JOIN storage_volume_allocations a ON a.operation=r.operation WHERE r.operation=?1", [operation]).await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let complete = row.get::<i64>(8)? != 0;
    if !complete {
        super::super::retention::ensure_cleanup_allowed(connection, &row.get::<String>(0)?).await?;
    }
    let retention_expiry = row.get::<i64>(11)? != 0;
    let reason = if retention_expiry {
        Reason::Expiry
    } else {
        match row.get::<String>(10)?.as_str() {
            "disk_pressure" => Reason::DiskPressure,
            "archive_limit" => Reason::Capacity,
            other => anyhow::bail!("unknown recording retirement reason: {other}"),
        }
    };
    Ok(Some(Job {
        operation: operation.into(),
        location: Location {
            object: Object {
                kind: Kind::Recording,
                id: row.get(0)?,
            },
            volume: row.get(1)?,
            generation: to_u64(row.get(2)?, "volume generation")?,
            relative_key: row.get(3)?,
            revision: to_u64(row.get(4)?, "location revision")?,
            bytes: to_u64(row.get(5)?, "recording bytes")?,
            file_identity: row.get(6)?,
            digest: row
                .get::<Vec<u8>>(7)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid recording digest"))?,
        },
        reason,
        complete,
        acknowledged: row.get::<i64>(9)? != 0,
    }))
}

async fn complete(connection: &turso::Connection, evidence: &Publication) -> anyhow::Result<()> {
    let job = load(connection, &evidence.operation)
        .await?
        .ok_or_else(|| anyhow::anyhow!("recording retirement is missing"))?;
    anyhow::ensure!(
        job.location.bytes == evidence.bytes
            && job.location.file_identity == evidence.file_identity
            && job.location.digest == evidence.digest,
        "recording retirement evidence changed"
    );
    if job.complete {
        return Ok(());
    }
    let mut rows = connection
        .query(
            "SELECT reason,retention_expiry FROM storage_recording_retirements WHERE operation=?1",
            [evidence.operation.as_str()],
        )
        .await?;
    let row = rows.next().await?.expect("retirement exists");
    let reason = super::super::CatalogDeletionReason::parse(&row.get::<String>(0)?)
        .ok_or_else(|| anyhow::anyhow!("invalid retirement reason"))?;
    let reason = if row.get::<i64>(1)? != 0 {
        super::super::CatalogDeletionReason::RetentionExpiry
    } else {
        reason
    };
    drop(rows);
    super::super::archive_playback::ensure_index_deletable(connection, &job.location.object.id)
        .await?;
    super::super::record_deletion(connection, &job.location.object.id, reason).await?;
    connection
        .execute(
            "UPDATE storage_volume_allocations SET state='cancelled' WHERE operation=?1",
            [evidence.operation.as_str()],
        )
        .await?;
    connection
        .execute(
            "DELETE FROM recording_files WHERE id=?1",
            [job.location.object.id],
        )
        .await?;
    connection
        .execute(
            "UPDATE storage_recording_retirements SET complete=1 WHERE operation=?1",
            [evidence.operation.as_str()],
        )
        .await?;
    bump_revision(connection).await
}

pub(super) async fn ensure_active(
    connection: &turso::Connection,
    object: &Object,
) -> anyhow::Result<()> {
    if object.kind != Kind::Recording {
        return Ok(());
    }
    let mut rows = connection
        .query(
            "SELECT 1 FROM storage_recording_retirements WHERE recording_id=?1",
            [object.id.as_str()],
        )
        .await?;
    anyhow::ensure!(
        rows.next().await?.is_none(),
        "recording retirement owns this object"
    );
    Ok(())
}

#[cfg(test)]
mod retirement_tests {
    use super::*;

    #[test]
    fn retirement_candidate_plan_uses_ordered_index_without_temp_sort() -> anyhow::Result<()> {
        pollster::block_on(async {
            let root = crate::storage::catalog::tests::test_dir("retirement-query-plan");
            let catalog =
                crate::storage::catalog::RecordingCatalog::open(&root.join("catalog.db"))?;
            catalog.shutdown();
            let database = turso::Builder::new_local(root.join("catalog.db").to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            let explain = format!("EXPLAIN QUERY PLAN {}", candidate_query_sql(false));
            let mut rows = connection
                .query(&explain, ("media", 1_000_i64, 0_i64))
                .await?;
            let mut plan_lines = Vec::new();
            while let Some(row) = rows.next().await? {
                plan_lines.push(row.get::<String>(3)?);
            }
            let joined = plan_lines.join("\n");
            assert!(
                joined.contains("recording_files_retirement_order"),
                "expected recording_files_retirement_order in plan:\n{joined}"
            );
            assert!(
                !joined.contains("USE SORTER") && !joined.contains("USE TEMP B-TREE"),
                "unexpected sorter in plan:\n{joined}"
            );
            assert!(
                !joined.contains("SCAN "),
                "unexpected full scan in plan:\n{joined}"
            );
            let sparse_explain =
                format!("EXPLAIN QUERY PLAN {}", sparse_volume_candidate_query_sql());
            let mut sparse_rows = connection
                .query(&sparse_explain, ("media", 1_000_i64, 0_i64))
                .await?;
            let mut sparse_lines = Vec::new();
            while let Some(row) = sparse_rows.next().await? {
                sparse_lines.push(row.get::<String>(3)?);
            }
            let sparse_joined = sparse_lines.join("\n");
            assert!(
                sparse_joined.contains("storage_volume_object_page"),
                "expected storage_volume_object_page in sparse plan:\n{sparse_joined}"
            );
            assert!(
                !sparse_joined.contains("SCAN "),
                "unexpected full scan in sparse plan:\n{sparse_joined}"
            );
            Ok(())
        })
    }

    async fn seed_sparse_test_catalog(
        connection: &turso::Connection,
        dense_rows: i64,
    ) -> anyhow::Result<()> {
        connection
            .execute_batch("PRAGMA synchronous = NORMAL; BEGIN IMMEDIATE;")
            .await?;
        for volume in ["media", "exports", "sparse"] {
            connection
                .execute(
                    "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
                     VALUES (?1,1,?2,'ntfs',?3,1,0)",
                    (volume, format!("D:/{volume}"), format!("id-{volume}")),
                )
                .await?;
        }
        let mut start = 0_i64;
        while start < dense_rows {
            let end = (start + 200).min(dense_rows);
            let mut files_sql = String::from(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,protected,cleanup_pending,retention_pending,file_bytes) VALUES ",
            );
            let mut allocs_sql = String::from(
                "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state) VALUES ",
            );
            for index in start..end {
                if index > start {
                    files_sql.push(',');
                    allocs_sql.push(',');
                }
                use std::fmt::Write as _;
                write!(
                    files_sql,
                    "('rec-media-{index:04}','cam/sub','cam','sub',{},{},'D:/media/cam/{index:04}.mp4',0,16,1,0,0,0,1024)",
                    1_000 + index,
                    1_500 + index,
                )?;
                write!(
                    allocs_sql,
                    "('op-media-{index:04}','recording','rec-media-{index:04}','media',1,'cam/{index:04}.mp4','D:/media/cam/{index:04}.mp4',1024,1024,'published')"
                )?;
            }
            connection.execute_batch(&files_sql).await?;
            connection.execute_batch(&allocs_sql).await?;
            start = end;
        }
        seed_sparse_volume_rows(connection).await?;
        connection.execute_batch("COMMIT").await?;
        Ok(())
    }

    async fn seed_sparse_volume_rows(connection: &turso::Connection) -> anyhow::Result<()> {
        for (index, started_at_ms, protected) in [
            ("prot-0", 500_i64, 1_i64),
            ("prot-1", 501, 1),
            ("elig-late", 700, 0),
            ("elig-early", 600, 0),
        ] {
            let rec = format!("rec-sparse-{index}");
            let op = format!("op-sparse-{index}");
            let key = format!("sparse/{index}.mp4");
            let dest = format!("D:/sparse/{key}");
            connection
                .execute(
                    "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,protected,cleanup_pending,retention_pending,file_bytes)
                     VALUES (?1,'cam/sub','cam','sub',?2,?3,?4,0,16,1,?5,0,0,1024)",
                    (rec.as_str(), started_at_ms, started_at_ms + 100, dest.as_str(), protected),
                )
                .await?;
            connection
                .execute(
                    "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,location_revision,file_identity,digest,state)
                     VALUES (?1,'recording',?2,'sparse',1,?3,?4,1024,1024,1,?5,zeroblob(32),'published')",
                    (op.as_str(), rec.as_str(), key.as_str(), dest.as_str(), rec.as_str()),
                )
                .await?;
        }
        Ok(())
    }

    #[test]
    fn empty_and_sparse_volumes_do_not_scan_dense_sibling_volume() -> anyhow::Result<()> {
        pollster::block_on(async {
            let root = crate::storage::catalog::tests::test_dir("sparse-volume-retirement");
            let catalog =
                crate::storage::catalog::RecordingCatalog::open(&root.join("catalog.db"))?;
            catalog.shutdown();
            let database = turso::Builder::new_local(root.join("catalog.db").to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            seed_sparse_test_catalog(&connection, 400).await?;
            let exports_job = begin(&connection, "exports", Reason::DiskPressure, None).await?;
            let sparse_job = begin(&connection, "sparse", Reason::DiskPressure, None).await?;
            assert!(exports_job.is_none());
            assert_eq!(
                sparse_job
                    .as_ref()
                    .map(|job| job.location.object.id.as_str()),
                Some("rec-sparse-elig-early")
            );
            Ok(())
        })
    }
}
