//! Bounded catalog/filesystem drift inspection. Reports never authorize arbitrary path deletion.

use super::{
    FileIdentity, MAX_RECORDINGS, MAX_SCAN_RECORDINGS, ReadRequest, check_deadline,
    validate_identifier,
};
use crate::storage::catalog::{
    BUSY_TIMEOUT, CatalogDeletionReason, Command, RecordingCatalogHandle, SearchCommand,
    record_deletion,
};
use crate::storage::long_term::inspection::{Archive, IDENTITY_BYTES_MAX, PATH_BYTES_MAX};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt,
    fmt::Write as _,
    io::ErrorKind,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

mod fingerprint;
pub(in crate::storage::catalog) mod reindex;

// Separate the Turso read budget from bounded filesystem inspection so 4,096 files do not
// share the catalog's short BUSY_TIMEOUT.
const RECONCILIATION_READ_TIMEOUT: Duration = Duration::from_secs(5);
const RECONCILIATION_INSPECT_TIMEOUT: Duration = Duration::from_secs(10);
// Chunk IN clauses well below Turso's bind limit while replacing 4*N per-row lookups.
const FINGERPRINT_BATCH_SIZE: usize = 128;
const MAX_FINGERPRINT_TABLE_ROWS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    MissingFile,
    UnknownFile,
    DuplicatePath,
    SizeMismatch,
    IdentityMismatch,
    PathRejected,
    TemporaryFile,
    InterruptedWork,
    InspectionFailed,
    CorruptFile,
    DuplicateIdentity,
    IndexMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remedy {
    Ignore,
    RetainTombstone,
    Reindex,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub recording_id: Option<String>,
    pub kind: Kind,
    pub label: String,
    pub bytes: Option<u64>,
    pub remedies: Vec<Remedy>,
}

#[derive(Clone)]
pub struct Report {
    pub id: String,
    pub revision: u64,
    pub complete: bool,
    pub items: Vec<Item>,
    pub inspected: u32,
    pub(crate) actor: String,
    pub(crate) deadline: Instant,
    candidates: HashMap<String, (Row, Kind)>,
}

impl fmt::Debug for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Report")
            .field("id", &self.id)
            .field("revision", &self.revision)
            .field("complete", &self.complete)
            .field("items", &self.items)
            .field("inspected", &self.inspected)
            .finish_non_exhaustive()
    }
}

pub(in crate::storage::catalog) struct Inputs {
    revision: u64,
    rows: Vec<Row>,
    complete: bool,
}

#[derive(Clone)]
pub(in crate::storage::catalog) struct Row {
    id: String,
    path: Option<PathBuf>,
    bytes: u64,
    identity: Option<FileIdentity>,
    active: bool,
    protected: bool,
    pending: bool,
    started_ms: i64,
    ended_ms: Option<i64>,
    init_offset: u64,
    init_len: u64,
    index_fingerprint: [u8; 32],
}

impl RecordingCatalogHandle {
    /// Applies an explicit remedy from an actor-owned, unexpired complete dry run.
    ///
    /// Ignoring a finding leaves media untouched. Retaining a tombstone removes only a
    /// still-missing, unprotected catalog row and its playback indexes without deleting any
    /// filesystem object.
    ///
    /// # Errors
    /// Rejects stale reports, wrong owners, incomplete scans, incompatible remedies, reappeared
    /// files, changed catalog evidence, and unavailable workers.
    pub fn apply_recording_reconciliation(
        &self,
        actor: &str,
        report: &Report,
        id: &str,
        remedy: Remedy,
        archive: &Archive,
    ) -> anyhow::Result<()> {
        use super::jobs::Failure;
        anyhow::ensure!(actor == report.actor, Failure::NotFound);
        anyhow::ensure!(
            report.complete && Instant::now() < report.deadline,
            Failure::Expired
        );
        anyhow::ensure!(
            report.items.iter().any(|item| item.id == id),
            Failure::NotFound
        );
        if remedy == Remedy::Ignore {
            return Ok(());
        }
        let (row, kind) = report.candidates.get(id).ok_or(Failure::Invalid)?;
        if remedy == Remedy::Reindex {
            anyhow::ensure!(
                *kind == Kind::IndexMismatch && !row.pending && !row.active && !row.protected,
                Failure::Blocked
            );
            return reindex::submit(self, report, row, archive);
        }
        anyhow::ensure!(
            *kind == Kind::MissingFile && !row.pending && !row.active && !row.protected,
            Failure::Blocked
        );
        let deadline = Instant::now() + BUSY_TIMEOUT;
        let path = row.path.as_ref().ok_or(Failure::Invalid)?;
        match archive.inspect_until(path, row.bytes, deadline) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            _ => return Err(Failure::Conflict.into()),
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::ReconcileMissing {
                expected: row.clone(),
                revision: report.revision,
                deadline,
                reply,
            })
            .map_err(|_| Failure::Unavailable)?;
        response
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| Failure::Unavailable)?
            .map_err(|error| {
                error
                    .downcast_ref::<Failure>()
                    .copied()
                    .unwrap_or(Failure::Unavailable)
                    .into()
            })
    }

    /// Inspects at most 4,096 catalog rows and archive entries and retains at most 128 findings.
    ///
    /// Callers must authorize Administrator access. Reconciliation changes no media or catalog
    /// rows, marks incomplete scans explicitly, and omits host paths.
    ///
    /// # Errors
    /// Rejects invalid actors, corrupt catalog rows, unavailable workers, and timeouts.
    pub fn recording_reconciliation(
        &self,
        actor: &str,
        archive: &Archive,
    ) -> anyhow::Result<Report> {
        validate_identifier(actor)?;
        let read_deadline = Instant::now() + RECONCILIATION_READ_TIMEOUT.max(BUSY_TIMEOUT);
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .try_send(SearchCommand::Maintenance(ReadRequest::Reconcile {
                deadline: read_deadline,
                reply,
            }))
            .map_err(|_| anyhow::anyhow!("catalog inspection worker queue is unavailable"))?;
        let inputs = response
            .recv_timeout(read_deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                anyhow::anyhow!("catalog inspection timed out while reading snapshot")
            })??;
        let inspect_deadline = Instant::now() + RECONCILIATION_INSPECT_TIMEOUT;
        inspect(inputs, actor, archive, inspect_deadline)
    }
}

pub(in crate::storage::catalog) async fn read(
    connection: &turso::Connection,
    deadline: Instant,
) -> anyhow::Result<Inputs> {
    check_deadline(deadline)?;
    connection.execute_batch("BEGIN").await?;
    let result = read_rows(connection, deadline).await;
    match result {
        Ok(inputs) => {
            connection.execute_batch("COMMIT").await?;
            Ok(inputs)
        }
        Err(error) => {
            connection.execute_batch("ROLLBACK").await?;
            Err(error)
        }
    }
}

async fn read_rows(connection: &turso::Connection, deadline: Instant) -> anyhow::Result<Inputs> {
    let mut revisions = connection
        .query(
            "SELECT revision FROM recording_catalog_state WHERE id = 1",
            (),
        )
        .await?;
    let revision = u64::try_from(
        revisions
            .next()
            .await?
            .ok_or(super::jobs::Failure::Invalid)?
            .get::<i64>(0)?,
    )?;
    drop(revisions);
    let mut rows = connection.query(
        "SELECT id, CASE WHEN length(CAST(path AS BLOB)) <= ?2 THEN path END, file_bytes,
         CASE WHEN length(CAST(file_identity AS BLOB)) <= ?3 THEN file_identity END,
            cleanup_pending = 1 OR EXISTS
            (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = recording_files.id AND active = 1)
            , finalized = 0, protected = 1
            , started_at_ms, ended_at_ms, init_offset, init_len
         FROM recording_files
         WHERE NOT EXISTS (SELECT 1 FROM archive_replicas a
                           WHERE a.recording_id=recording_files.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0))
         ORDER BY id LIMIT ?1",
        turso::params![i64::try_from(MAX_SCAN_RECORDINGS + 1)?, i64::try_from(PATH_BYTES_MAX)?, i64::try_from(IDENTITY_BYTES_MAX)?],
    ).await?;
    let mut inputs = Inputs {
        revision,
        rows: Vec::new(),
        complete: true,
    };
    let mut row_index = HashMap::new();
    while let Some(row) = rows.next().await? {
        check_deadline(deadline)?;
        if inputs.rows.len() == MAX_SCAN_RECORDINGS {
            inputs.complete = false;
            break;
        }
        let id: String = row.get(0)?;
        validate_identifier(&id)?;
        row_index.insert(id.clone(), inputs.rows.len());
        inputs.rows.push(Row {
            id,
            path: row.get::<Option<String>>(1)?.map(PathBuf::from),
            bytes: u64::try_from(row.get::<i64>(2)?)?,
            identity: row
                .get::<Option<String>>(3)?
                .and_then(|value| FileIdentity::parse(&value)),
            pending: row.get::<i64>(4)? != 0,
            active: row.get::<i64>(5)? != 0,
            protected: row.get::<i64>(6)? != 0,
            started_ms: row.get(7)?,
            ended_ms: row.get(8)?,
            init_offset: u64::try_from(row.get::<i64>(9)?)?,
            init_len: u64::try_from(row.get::<i64>(10)?)?,
            index_fingerprint: [0; 32],
        });
    }
    drop(rows);
    if !inputs.rows.is_empty() {
        populate_fingerprints(connection, &mut inputs.rows, &row_index, deadline).await?;
    }
    Ok(inputs)
}

async fn populate_fingerprints(
    connection: &turso::Connection,
    rows: &mut [Row],
    row_index: &HashMap<String, usize>,
    deadline: Instant,
) -> anyhow::Result<()> {
    let mut digests = vec![Sha256::new(); rows.len()];
    for (columns, query_prefix, query_suffix) in [
        (
            6_usize,
            "SELECT recording_id, sequence, start_ms, duration_ms, byte_offset, byte_len, random_access FROM recording_fragments WHERE recording_id IN (",
            ") ORDER BY recording_id, sequence",
        ),
        (
            3,
            "SELECT recording_id, fragment_sequence, byte_offset, byte_len FROM recording_keyframes WHERE recording_id IN (",
            ") ORDER BY recording_id, fragment_sequence",
        ),
        (
            2,
            "SELECT recording_id, start_ms, end_ms FROM recording_coverage_ranges WHERE recording_id IN (",
            ") ORDER BY recording_id, start_ms, end_ms",
        ),
        (
            3,
            "SELECT recording_id, fragment_count, fragment_bytes, coverage_ms FROM recording_coverage_files WHERE recording_id IN (",
            ")",
        ),
    ] {
        for digest in &mut digests {
            digest.update([0]);
        }
        for chunk in rows.chunks(FINGERPRINT_BATCH_SIZE) {
            check_deadline(deadline)?;
            let sql = batched_in_query(query_prefix, chunk.len(), query_suffix);
            let params = chunk
                .iter()
                .map(|row| turso::Value::Text(row.id.clone()))
                .collect::<Vec<_>>();
            let mut query_rows = connection
                .query(&sql, turso::params_from_iter(params))
                .await?;
            let mut chunk_counts = HashMap::<usize, usize>::with_capacity(chunk.len());
            while let Some(row) = query_rows.next().await? {
                check_deadline(deadline)?;
                let id: String = row.get(0)?;
                let Some(&idx) = row_index.get(&id) else {
                    continue;
                };
                let count = chunk_counts.entry(idx).or_insert(0);
                *count += 1;
                anyhow::ensure!(
                    *count <= MAX_FINGERPRINT_TABLE_ROWS,
                    "recording index exceeds inspection limit"
                );
                digests[idx].update([1]);
                for column in 1..=columns {
                    digests[idx].update(row.get::<i64>(column)?.to_be_bytes());
                }
            }
        }
    }
    for (row, digest) in rows.iter_mut().zip(digests) {
        row.index_fingerprint = digest.finalize().into();
    }
    Ok(())
}

fn batched_in_query(prefix: &str, count: usize, suffix: &str) -> String {
    let mut sql = String::with_capacity(prefix.len() + suffix.len() + count * 4);
    sql.push_str(prefix);
    for index in 1..=count {
        if index > 1 {
            sql.push(',');
        }
        let _ = write!(sql, "?{index}");
    }
    sql.push_str(suffix);
    sql
}

fn inspect(
    inputs: Inputs,
    actor: &str,
    archive: &Archive,
    deadline: Instant,
) -> anyhow::Result<Report> {
    let mut report = Report {
        id: format!("{:032x}", rand::random::<u128>()),
        revision: inputs.revision,
        complete: inputs.complete,
        items: Vec::new(),
        inspected: 0,
        actor: actor.to_owned(),
        deadline: Instant::now() + std::time::Duration::from_secs(600),
        candidates: HashMap::new(),
    };
    let mut paths = HashMap::new();
    let mut identities = HashMap::new();
    for row in &inputs.rows {
        if let Some(path) = &row.path {
            *paths.entry(path.clone()).or_insert(0_u32) += 1;
        }
        if let Some(identity) = row.identity {
            *identities.entry(identity.0).or_insert(0_u32) += 1;
        }
    }
    for row in inputs.rows {
        if Instant::now() >= deadline {
            if report.inspected > 0 {
                report.complete = false;
                break;
            }
            anyhow::bail!("catalog inspection timed out before inspecting files");
        }
        report.inspected += 1;
        let kind = if row
            .identity
            .is_some_and(|identity| identities.get(&identity.0).is_some_and(|count| *count > 1))
        {
            Some(Kind::DuplicateIdentity)
        } else {
            match classify(&row, archive, &paths, deadline) {
                Ok(kind) => kind,
                Err(error) if is_timeout_error(&error, deadline) && report.inspected > 1 => {
                    report.inspected = report.inspected.saturating_sub(1);
                    report.complete = false;
                    break;
                }
                Err(error) => return Err(error),
            }
        };
        if let Some(kind) = kind {
            report.push(Some(row), kind, "Catalog recording".to_owned(), None);
        }
    }
    if report.complete {
        match archive.inventory(deadline).map_err(anyhow::Error::from) {
            Ok((files, complete)) => {
                report.complete &= complete;
                for (path, temporary) in files {
                    if Instant::now() >= deadline {
                        report.complete = false;
                        break;
                    }
                    if paths.contains_key(&path) {
                        continue;
                    }
                    report.inspected += 1;
                    let label = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .filter(|name| name.len() <= 512)
                        .unwrap_or("Unindexed file")
                        .to_owned();
                    report.push(
                        None,
                        if temporary {
                            Kind::TemporaryFile
                        } else {
                            Kind::UnknownFile
                        },
                        label,
                        None,
                    );
                }
            }
            Err(error) if is_timeout_error(&error, deadline) && report.inspected > 0 => {
                report.complete = false;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(report)
}

fn is_timeout_error(error: &anyhow::Error, deadline: Instant) -> bool {
    Instant::now() >= deadline
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io_error| io_error.kind() == ErrorKind::TimedOut)
        })
        || error.to_string().contains("deadline expired")
}

fn classify(
    row: &Row,
    archive: &Archive,
    paths: &HashMap<PathBuf, u32>,
    deadline: Instant,
) -> anyhow::Result<Option<Kind>> {
    let Some(path) = &row.path else {
        return Ok(Some(Kind::PathRejected));
    };
    if row.pending {
        return Ok(Some(Kind::InterruptedWork));
    }
    if row.active {
        return Ok(None);
    }
    if paths.get(path).is_some_and(|count| *count > 1) {
        return Ok(Some(Kind::DuplicatePath));
    }
    let kind = match archive.inspect_until(path, row.bytes, deadline) {
        Ok(observation)
            if row.identity == Some(FileIdentity::from_observed(observation.identity())) =>
        {
            return match archive.container_index(&observation, deadline) {
                Ok(index) => Ok((index.initialization.offset != row.init_offset
                    || index.initialization.size != row.init_len
                    || fingerprint::expected(&index, row.started_ms)? != row.index_fingerprint)
                    .then_some(Kind::IndexMismatch)),
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|error| error.kind() == ErrorKind::TimedOut)
                    }) =>
                {
                    Err(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "catalog inspection timed out while checking container index",
                    )
                    .into())
                }
                Err(_) => Ok(Some(Kind::CorruptFile)),
            };
        }
        Ok(_) => Kind::IdentityMismatch,
        Err(error) => match error.kind() {
            ErrorKind::NotFound => Kind::MissingFile,
            ErrorKind::InvalidData => Kind::SizeMismatch,
            ErrorKind::PermissionDenied => Kind::PathRejected,
            ErrorKind::TimedOut => {
                return Err(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "catalog inspection timed out while reading recording file",
                )
                .into());
            }
            _ => Kind::InspectionFailed,
        },
    };
    Ok(Some(kind))
}

impl Report {
    fn push(&mut self, row: Option<Row>, kind: Kind, label: String, bytes: Option<u64>) {
        if self.items.len() == MAX_RECORDINGS {
            self.complete = false;
            return;
        }
        let id = format!("{:032x}", rand::random::<u128>());
        let mut remedies = vec![Remedy::Ignore];
        if row
            .as_ref()
            .is_some_and(|row| !row.pending && !row.active && !row.protected)
        {
            match kind {
                Kind::MissingFile => remedies.push(Remedy::RetainTombstone),
                Kind::IndexMismatch => remedies.push(Remedy::Reindex),
                _ => {}
            }
        }
        self.items.push(Item {
            id: id.clone(),
            recording_id: row.as_ref().map(|row| row.id.clone()),
            kind,
            label,
            bytes: row.as_ref().map(|row| row.bytes).or(bytes),
            remedies,
        });
        if let Some(row) = row {
            self.candidates.insert(id, (row, kind));
        }
    }
}

pub(in crate::storage::catalog) async fn remove_missing(
    connection: &turso::Connection,
    expected: &Row,
    revision: u64,
    deadline: Instant,
) -> anyhow::Result<()> {
    check_deadline(deadline)?;
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        validate_current(connection, expected, revision).await?;
        super::super::archive_playback::ensure_index_deletable(connection, &expected.id).await?;
        check_deadline(deadline)?;
        record_deletion(
            connection,
            &expected.id,
            CatalogDeletionReason::Reconciliation,
        )
        .await?;
        connection
            .execute(
                "DELETE FROM recording_files WHERE id = ?1",
                turso::params![expected.id.as_str()],
            )
            .await?;
        check_deadline(deadline)?;
        connection.execute_batch("COMMIT").await?;
        anyhow::Ok(())
    }
    .await;
    if result.is_err() && !connection.is_autocommit()? {
        connection.execute_batch("ROLLBACK").await?;
    }
    result
}

async fn validate_current(
    connection: &turso::Connection,
    expected: &Row,
    revision: u64,
) -> anyhow::Result<()> {
    use super::jobs::Failure;
    let mut rows = connection
        .query(
            "SELECT path, file_bytes, file_identity, finalized, protected, cleanup_pending,
         (SELECT revision FROM recording_catalog_state WHERE id = 1)
         FROM recording_files WHERE id = ?1",
            turso::params![expected.id.as_str()],
        )
        .await?;
    let row = rows.next().await?.ok_or(Failure::Conflict)?;
    anyhow::ensure!(
        u64::try_from(row.get::<i64>(6)?)? == revision,
        Failure::Conflict
    );
    anyhow::ensure!(
        row.get::<i64>(3)? == 1 && row.get::<i64>(4)? == 0 && row.get::<i64>(5)? == 0,
        Failure::Blocked
    );
    let identity = row
        .get::<Option<String>>(2)?
        .and_then(|value| FileIdentity::parse(&value));
    anyhow::ensure!(
        Some(PathBuf::from(row.get::<String>(0)?)) == expected.path
            && u64::try_from(row.get::<i64>(1)?)? == expected.bytes
            && identity == expected.identity,
        Failure::Conflict
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::catalog::initialize_schema;

    async fn seed_batched_fingerprint_rows(connection: &turso::Connection, total_rows: usize) {
        connection.execute_batch("BEGIN IMMEDIATE").await.unwrap();
        let mut insert_file = connection
            .prepare_cached(
                "INSERT INTO recording_files
                 (id, stream_id, source_id, logical_stream_id, started_at_ms, ended_at_ms,
                  path, init_offset, init_len, finalized, file_bytes)
                 VALUES (?1, 'front/main', 'front', 'main', ?2, ?3, ?4, 0, 8, 1, 1024)",
            )
            .await
            .unwrap();
        let mut insert_fragment = connection
            .prepare_cached(
                "INSERT INTO recording_fragments
                 (recording_id, sequence, start_ms, duration_ms, byte_offset, byte_len, random_access)
                 VALUES (?1, ?2, ?3, 1000, ?4, 256, 1)",
            )
            .await
            .unwrap();
        let mut insert_keyframe = connection
            .prepare_cached(
                "INSERT INTO recording_keyframes
                 (recording_id, fragment_sequence, byte_offset, byte_len)
                 VALUES (?1, ?2, ?3, 64)",
            )
            .await
            .unwrap();
        let mut insert_range = connection
            .prepare_cached(
                "INSERT INTO recording_coverage_ranges (recording_id, start_ms, end_ms)
                 VALUES (?1, ?2, ?3)",
            )
            .await
            .unwrap();
        let mut insert_coverage_file = connection
            .prepare_cached(
                "INSERT INTO recording_coverage_files
                 (recording_id, stream_id, source_id, logical_stream_id, fragment_count, fragment_bytes, coverage_ms, committed_at_ms)
                 VALUES (?1, 'front/main', 'front', 'main', 3, 768, 3000, ?2)",
            )
            .await
            .unwrap();
        for ordinal in 0..total_rows {
            let id = format!("rec-{ordinal:04}");
            let started_ms = i64::try_from(ordinal).unwrap() * 10_000;
            insert_file
                .execute(turso::params![
                    id.as_str(),
                    started_ms,
                    started_ms + 5_000,
                    format!("/archive/{id}.mp4")
                ])
                .await
                .unwrap();
            if ordinal % 5 != 0 {
                for seq in 0..3_i64 {
                    let offset = 8 + seq * 256;
                    insert_fragment
                        .execute(turso::params![
                            id.as_str(),
                            seq,
                            started_ms + seq * 1_000,
                            offset
                        ])
                        .await
                        .unwrap();
                    insert_keyframe
                        .execute(turso::params![id.as_str(), seq, offset])
                        .await
                        .unwrap();
                }
                insert_range
                    .execute(turso::params![id.as_str(), started_ms, started_ms + 3_000])
                    .await
                    .unwrap();
                insert_coverage_file
                    .execute(turso::params![id.as_str(), started_ms + 3_000])
                    .await
                    .unwrap();
            }
        }
        connection.execute_batch("COMMIT").await.unwrap();
    }

    #[test]
    fn batched_fingerprints_match_single_row_reader_across_batches() {
        pollster::block_on(async {
            let database = turso::Builder::new_local(":memory:").build().await.unwrap();
            let connection = database.connect().unwrap();
            initialize_schema(&connection).await.unwrap();
            let total_rows = FINGERPRINT_BATCH_SIZE + 17;
            seed_batched_fingerprint_rows(&connection, total_rows).await;

            let deadline = Instant::now() + Duration::from_secs(10);
            let inputs = read(&connection, deadline).await.unwrap();
            assert_eq!(inputs.rows.len(), total_rows);
            for row in &inputs.rows {
                let single = fingerprint::read(&connection, &row.id, deadline)
                    .await
                    .unwrap();
                assert_eq!(
                    row.index_fingerprint, single,
                    "batched fingerprint differed for {}",
                    row.id
                );
            }
        });
    }

    #[test]
    fn reconciliation_timeout_and_unavailable_messages_avoid_deletion_intent_text() {
        assert!(
            !crate::storage::catalog::maintenance::jobs::Failure::Unavailable
                .to_string()
                .contains("deletion intent outcome is unknown")
        );

        let dir = std::env::temp_dir().join(format!(
            "keeppeek-reconcile-timeout-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = Archive::open(&dir).unwrap();
        let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        let err = inspect(
            Inputs {
                revision: 1,
                rows: vec![Row {
                    id: "rec-timeout".to_owned(),
                    path: Some(dir.join("missing.mp4")),
                    bytes: 64,
                    identity: None,
                    active: false,
                    protected: false,
                    pending: false,
                    started_ms: 1_000,
                    ended_ms: Some(2_000),
                    init_offset: 0,
                    init_len: 8,
                    index_fingerprint: [0; 32],
                }],
                complete: true,
            },
            "administrator",
            &archive,
            expired,
        )
        .unwrap_err();
        assert!(
            !err.to_string()
                .contains("deletion intent outcome is unknown"),
            "unexpected error text: {err}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
