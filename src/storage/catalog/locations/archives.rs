//! Captures automatic archive intent before a recording writer creates its file.

use super::{Allocation, Kind, Location, Object, Reply, identifier, moves, ownership};
use crate::storage::volumes::{CANDIDATES_MAX, RULES_MAX, VolumeConfiguration, VolumeRole};
use serde::{Deserialize, Serialize};

const POLICY_BYTES_MAX: usize = 131_072;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub configuration: VolumeConfiguration,
    pub source: String,
    pub groups: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Intent {
    pub id: String,
    pub policy: Policy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub source: Location,
    pub policy: Policy,
}

impl Intent {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            uuid::Uuid::parse_str(&self.id).is_ok(),
            "invalid archive job ID"
        );
        self.policy.validate()
    }
}

impl Policy {
    fn validate(&self) -> anyhow::Result<()> {
        identifier(&self.source)?;
        anyhow::ensure!(
            self.groups.len() <= RULES_MAX,
            "too many archive source groups"
        );
        for group in &self.groups {
            identifier(group)?;
        }
        anyhow::ensure!(
            self.configuration.volumes.len() <= CANDIDATES_MAX,
            "too many archive candidates"
        );
        anyhow::ensure!(
            self.configuration.placement.len() == 1
                && self.configuration.placement[0].role == VolumeRole::Archive,
            "archive requires one captured archive rule"
        );
        self.configuration.validate()?;
        anyhow::ensure!(
            serde_json::to_vec(self)?.len() <= POLICY_BYTES_MAX,
            "archive policy is too large"
        );
        Ok(())
    }
}

pub(super) async fn initialize(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute_batch("CREATE TABLE IF NOT EXISTS storage_volume_archives (
        id TEXT PRIMARY KEY,
        operation TEXT NOT NULL UNIQUE REFERENCES storage_volume_allocations(operation),
        policy TEXT NOT NULL CHECK(length(policy) <= 131072),
        done INTEGER NOT NULL DEFAULT 0 CHECK(done IN (0,1))
    );
    CREATE INDEX IF NOT EXISTS storage_volume_archive_pending ON storage_volume_archives(id) WHERE done = 0;").await?;
    Ok(())
}

pub(super) async fn reserve(
    connection: &turso::Connection,
    allocation: &Allocation,
    intent: &Intent,
) -> anyhow::Result<Reply> {
    let policy = serde_json::to_string(&intent.policy)?;
    let mut rows = connection
        .query(
            "SELECT q.id, q.policy FROM storage_volume_allocations a
        LEFT JOIN storage_volume_archives q ON q.operation = a.operation WHERE a.operation = ?1",
            [allocation.operation.as_str()],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        anyhow::ensure!(
            row.get::<Option<String>>(0)?.as_deref() == Some(&intent.id)
                && row.get::<Option<String>>(1)?.as_deref() == Some(&policy),
            "archive reservation intent changed"
        );
        drop(rows);
        return super::reserve(connection, allocation).await;
    }
    drop(rows);
    let reply = super::reserve(connection, allocation).await?;
    connection
        .execute(
            "INSERT INTO storage_volume_archives(id,operation,policy) VALUES (?1,?2,?3)",
            turso::params![intent.id.clone(), allocation.operation.clone(), policy],
        )
        .await?;
    Ok(reply)
}

macro_rules! pending_moves_sql {
    (first) => {
        pending_moves_sql!(
            "?1",
            " AND id >= ''",
            " AND q.id >= ''",
            " AND operation >= ''",
            " AND a.operation >= ''",
            " AND object_id >= ''",
            " AND i.object_id >= ''"
        )
    };
    (after) => {
        pending_moves_sql!(
            "?2",
            " AND id > ?1",
            " AND q.id > ?1",
            " AND operation > ?1",
            " AND a.operation > ?1",
            " AND object_id > ?1",
            " AND i.object_id > ?1"
        )
    };
    ($limit:literal, $after_id:literal, $after_qid:literal, $after_op:literal, $after_aop:literal, $after_obj:literal, $after_iobj:literal) => {
        concat!(
            "SELECT id FROM (",
            "SELECT id FROM (SELECT id FROM storage_volume_moves WHERE phase NOT IN ('complete','cancelled')",
            $after_id,
            " ORDER BY id LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT id FROM storage_volume_moves WHERE phase IN ('complete','cancelled') AND receipt_acknowledged = 0",
            $after_id,
            " ORDER BY id LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT q.id AS id FROM storage_volume_archives q JOIN storage_volume_allocations a ON a.operation = q.operation WHERE q.done = 0 AND a.state = 'published'",
            $after_qid,
            " ORDER BY q.id LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT operation AS id FROM storage_image_retirements WHERE acknowledged = 0",
            $after_op,
            " ORDER BY operation LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT operation AS id FROM storage_recording_retirements WHERE acknowledged = 0",
            $after_op,
            " ORDER BY operation LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT operation AS id FROM storage_recording_recovery WHERE mode = 'abandon' AND acknowledged = 0",
            $after_op,
            " ORDER BY operation LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT a.operation AS id FROM storage_volume_allocations a WHERE a.kind = 'recording' AND a.state = 'reserved'",
            $after_aop,
            " AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation = a.operation) ORDER BY a.operation LIMIT ",
            $limit,
            ") UNION ALL ",
            "SELECT id FROM (SELECT a.operation AS id FROM storage_volume_allocations a WHERE a.kind = 'thumbnail' AND a.state = 'reserved'",
            $after_aop,
            " AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation = a.operation) AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r WHERE r.operation = a.operation) ORDER BY a.operation LIMIT ",
            $limit,
            ") UNION ",
            "SELECT id FROM (SELECT DISTINCT object_id AS id FROM storage_export_cleanup WHERE acknowledged = 0",
            $after_obj,
            " ORDER BY object_id LIMIT ",
            $limit,
            ") UNION ",
            "SELECT id FROM (SELECT DISTINCT i.object_id AS id FROM storage_event_images i CROSS JOIN storage_volume_allocations a ON a.object_id = i.object_id AND a.kind = 'thumbnail' WHERE i.active = 0",
            $after_iobj,
            " AND a.state = 'published' AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r JOIN storage_volume_allocations retired ON retired.operation = r.operation WHERE retired.object_id = i.object_id AND retired.kind = 'thumbnail') AND NOT EXISTS(SELECT 1 FROM storage_event_images current WHERE current.object_id = i.object_id AND current.active = 1) ORDER BY i.object_id LIMIT ",
            $limit,
            ")) ORDER BY id LIMIT ",
            $limit
        )
    };
}

// ponytail: Push per-arm keyset bounds, split OR predicates, and CROSS JOIN retired images so idle scans never materialize full tables.
pub(in crate::storage::catalog) const PENDING_MOVES_FIRST_SQL: &str = pending_moves_sql!(first);
pub(in crate::storage::catalog) const PENDING_MOVES_AFTER_SQL: &str = pending_moves_sql!(after);

pub(super) async fn pending(
    connection: &turso::Connection,
    page: &moves::Page,
) -> anyhow::Result<Vec<String>> {
    // ponytail: Both kinds of work share one bounded scan and one local worker.
    let limit = i64::from(page.limit);
    let mut rows = match page.after.as_deref() {
        Some(after) => {
            super::super::query_cached(connection, PENDING_MOVES_AFTER_SQL, (after, limit)).await?
        }
        None => super::super::query_cached(connection, PENDING_MOVES_FIRST_SQL, [limit]).await?,
    };
    let mut ids = Vec::with_capacity(usize::from(page.limit));
    while let Some(row) = rows.next().await? {
        ids.push(row.get::<String>(0)?);
    }
    Ok(ids)
}

pub(super) async fn load(connection: &turso::Connection, id: &str) -> anyhow::Result<Option<Job>> {
    let mut rows = connection
        .query(
            "SELECT a.object_id, q.policy FROM storage_volume_archives q
        JOIN storage_volume_allocations a ON a.operation = q.operation
        WHERE q.id = ?1 AND q.done = 0 AND a.state = 'published'",
            [id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    let object = Object {
        kind: Kind::Recording,
        id: row.get::<String>(0)?,
    };
    let encoded = row.get::<String>(1)?;
    anyhow::ensure!(
        encoded.len() <= POLICY_BYTES_MAX,
        "archive policy is too large"
    );
    let policy: Policy = serde_json::from_str(&encoded)?;
    policy.validate()?;
    drop(rows);
    let Reply::Location(Some(source)) = ownership::lookup(connection, &object).await? else {
        anyhow::bail!("archive source is not published");
    };
    Ok(Some(Job {
        id: id.to_owned(),
        source,
        policy,
    }))
}

pub(super) async fn begin_move(
    connection: &turso::Connection,
    intent: &moves::Intent,
) -> anyhow::Result<moves::Job> {
    if let Some(job) = load(connection, &intent.id).await? {
        anyhow::ensure!(
            job.source.object == intent.object && job.source.revision == intent.expected_revision,
            "archive source changed before admission"
        );
        connection
            .execute(
                "UPDATE storage_volume_archives SET done = 1 WHERE id = ?1",
                [intent.id.as_str()],
            )
            .await?;
    }
    let mut pending = connection.query("SELECT 1 FROM storage_volume_archives q JOIN storage_volume_allocations a ON a.operation = q.operation WHERE q.done = 0 AND a.kind = ?1 AND a.object_id = ?2", turso::params![intent.object.kind.as_str(), intent.object.id.clone()]).await?;
    anyhow::ensure!(
        pending.next().await?.is_none(),
        "pending archive owns this recording"
    );
    drop(pending);
    // A refused destination rolls back the archive acknowledgement in the same transaction.
    moves::begin(connection, intent).await
}

pub(super) async fn complete(
    connection: &turso::Connection,
    id: &str,
    source: &Location,
) -> anyhow::Result<Reply> {
    if let Some(job) = load(connection, id).await? {
        anyhow::ensure!(
            job.source == *source,
            "archive source changed before completion"
        );
        connection
            .execute(
                "UPDATE storage_volume_archives SET done = 1 WHERE id = ?1",
                [id],
            )
            .await?;
        super::bump_revision(connection).await?;
    }
    Ok(Reply::Bound)
}
