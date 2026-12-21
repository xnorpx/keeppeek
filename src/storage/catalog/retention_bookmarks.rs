//! Durable retention-protected recording bookmarks and cleanup exclusion state.

use super::{RecordingCatalogHandle, current_unix_time_ms, mpsc, to_u64};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const MAX_RETENTION_BOOKMARKS: i64 = 10_000;
pub(crate) const MAX_ID_BYTES: usize = 128;
pub(crate) const MAX_SOURCE_ID_BYTES: usize = 256;
pub(crate) const MAX_LABEL_BYTES: usize = 256;
pub(crate) const MAX_NOTE_BYTES: usize = 1_024;
pub(crate) const MAX_PIN_SPAN_MS: i64 = 366 * 86_400_000;
pub(crate) const MAX_PAGE_SIZE: u32 = 64;
pub(crate) const DEFAULT_PAGE_SIZE: u32 = 16;
pub(crate) const MAX_SOURCE_FILTER_COUNT: usize = 128;
pub(crate) const MAX_PAGE_TOKEN_BYTES: usize = 4_096;
const RESPONSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionBookmark {
    pub id: String,
    pub source_id: String,
    pub stream_id: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub event_id: Option<String>,
    pub label: String,
    pub note: String,
    pub created_by: String,
    pub created_at_ms: i64,
    pub protected_files: u64,
}

#[derive(Debug, Clone)]
pub struct CreateRetentionBookmarkInput {
    pub source_id: String,
    pub stream_id: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub event_id: Option<String>,
    pub label: String,
    pub note: String,
    pub created_by: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetentionBookmarkQuery {
    pub source_ids: Vec<String>,
    pub all_sources: bool,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub page_size: u32,
    #[serde(skip)]
    pub page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionBookmarkPage {
    pub bookmarks: Vec<RetentionBookmark>,
    pub total: u64,
    pub next_page_token: String,
    pub catalog_protected_files: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRetentionBookmarkResult {
    pub bookmark_id: String,
    pub deleted: bool,
    pub catalog_protected_files: u64,
}

#[derive(Debug)]
pub(crate) enum Failure {
    Invalid(&'static str),
    Limit(&'static str),
    Conflict(&'static str),
    CameraForbidden,
    Forbidden,
    NotFound,
    Unavailable,
}

impl Failure {
    pub(crate) const fn message(&self) -> &'static str {
        match self {
            Self::Invalid(message) | Self::Limit(message) | Self::Conflict(message) => message,
            Self::CameraForbidden => "camera access is not permitted",
            Self::Forbidden => {
                "only the bookmark creator or an administrator can remove this retention pin"
            }
            Self::NotFound => "retention bookmark does not exist",
            Self::Unavailable => "retention bookmark store is unavailable",
        }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for Failure {}

pub(super) enum Command {
    Create {
        input: CreateRetentionBookmarkInput,
        reply: mpsc::SyncSender<anyhow::Result<RetentionBookmark>>,
    },
    Delete {
        bookmark_id: String,
        actor: String,
        administrator: bool,
        allowed_sources: Option<Vec<String>>,
        reply: mpsc::SyncSender<anyhow::Result<DeleteRetentionBookmarkResult>>,
    },
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    fingerprint: String,
    revision: i64,
    created_at_ms: i64,
    id: String,
}

impl RecordingCatalogHandle {
    pub fn create_retention_bookmark(
        &self,
        input: CreateRetentionBookmarkInput,
    ) -> anyhow::Result<RetentionBookmark> {
        validate_create_input(&input)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(super::Command::RetentionBookmark {
                command: Command::Create { input, reply },
            })
            .map_err(|_| Failure::Unavailable)?;
        response
            .recv_timeout(RESPONSE_TIMEOUT)
            .map_err(|_| Failure::Unavailable)?
    }

    pub fn list_retention_bookmarks(
        &self,
        query: RetentionBookmarkQuery,
    ) -> anyhow::Result<RetentionBookmarkPage> {
        validate_query(&query)?;
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .try_send(super::SearchCommand::RetentionBookmarks { query, reply })
            .map_err(|_| Failure::Unavailable)?;
        response
            .recv_timeout(RESPONSE_TIMEOUT)
            .map_err(|_| Failure::Unavailable)?
    }

    pub fn delete_retention_bookmark(
        &self,
        bookmark_id: &str,
        actor: &str,
        administrator: bool,
        allowed_sources: Option<Vec<String>>,
    ) -> anyhow::Result<DeleteRetentionBookmarkResult> {
        validate_bounded_id(bookmark_id, MAX_ID_BYTES, "retention bookmark ID")?;
        validate_bounded_id(actor, MAX_SOURCE_ID_BYTES, "retention bookmark actor")?;
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(super::Command::RetentionBookmark {
                command: Command::Delete {
                    bookmark_id: bookmark_id.to_owned(),
                    actor: actor.to_owned(),
                    administrator,
                    allowed_sources,
                    reply,
                },
            })
            .map_err(|_| Failure::Unavailable)?;
        response
            .recv_timeout(RESPONSE_TIMEOUT)
            .map_err(|_| Failure::Unavailable)?
    }
}

pub(super) fn validate_create_input(input: &CreateRetentionBookmarkInput) -> anyhow::Result<()> {
    validate_bounded_id(&input.source_id, MAX_SOURCE_ID_BYTES, "camera source ID")?;
    validate_bounded_id(
        &input.created_by,
        MAX_SOURCE_ID_BYTES,
        "retention bookmark creator",
    )?;
    if let Some(stream_id) = &input.stream_id {
        validate_bounded_id(stream_id, MAX_SOURCE_ID_BYTES, "stream ID")?;
    }
    if let Some(event_id) = &input.event_id {
        validate_bounded_id(event_id, MAX_SOURCE_ID_BYTES, "event ID")?;
    }
    validate_span(input.start_ms, input.end_ms)?;
    anyhow::ensure!(
        input.label.len() <= MAX_LABEL_BYTES && !input.label.chars().any(char::is_control),
        Failure::Invalid("retention bookmark label is invalid or exceeds 256 UTF-8 bytes")
    );
    anyhow::ensure!(
        input.note.len() <= MAX_NOTE_BYTES
            && !input
                .note
                .chars()
                .any(|ch| ch.is_control() && ch != '\n' && ch != '\t'),
        Failure::Invalid("retention bookmark note is invalid or exceeds 1,024 UTF-8 bytes")
    );
    Ok(())
}

fn validate_span(start_ms: i64, end_ms: i64) -> anyhow::Result<()> {
    anyhow::ensure!(
        start_ms >= 0,
        Failure::Invalid("retention bookmark start timestamp must be non-negative")
    );
    anyhow::ensure!(
        start_ms <= end_ms,
        Failure::Invalid("retention bookmark start_ms must be <= end_ms")
    );
    let span = end_ms
        .checked_sub(start_ms)
        .ok_or(Failure::Invalid("retention bookmark span overflows"))?;
    anyhow::ensure!(
        span <= MAX_PIN_SPAN_MS,
        Failure::Invalid("retention bookmark span exceeds 366 days")
    );
    Ok(())
}

pub(super) fn validate_query(query: &RetentionBookmarkQuery) -> anyhow::Result<()> {
    anyhow::ensure!(
        query.source_ids.len() <= MAX_SOURCE_FILTER_COUNT,
        Failure::Invalid("too many retention bookmark camera filters")
    );
    for source_id in &query.source_ids {
        validate_bounded_id(source_id, MAX_SOURCE_ID_BYTES, "camera source ID")?;
    }
    if let Some(start_ms) = query.start_ms {
        anyhow::ensure!(
            start_ms >= 0,
            Failure::Invalid("retention bookmark filter start_ms must be non-negative")
        );
    }
    if let Some(end_ms) = query.end_ms {
        anyhow::ensure!(
            end_ms >= 0,
            Failure::Invalid("retention bookmark filter end_ms must be non-negative")
        );
    }
    if let (Some(start_ms), Some(end_ms)) = (query.start_ms, query.end_ms) {
        anyhow::ensure!(
            start_ms <= end_ms,
            Failure::Invalid("retention bookmark filter start_ms must be <= end_ms")
        );
    }
    anyhow::ensure!(
        (1..=MAX_PAGE_SIZE).contains(&query.page_size),
        Failure::Invalid("retention bookmark page_size must be between 1 and 64")
    );
    anyhow::ensure!(
        query.page_token.len() <= MAX_PAGE_TOKEN_BYTES,
        Failure::Invalid("retention bookmark page_token exceeds its bound")
    );
    Ok(())
}

fn validate_bounded_id(value: &str, max_bytes: usize, field: &'static str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control),
        Failure::Invalid(match field {
            "retention bookmark ID" => "retention bookmark ID is invalid",
            "retention bookmark actor" => "retention bookmark actor is invalid",
            "retention bookmark creator" => "retention bookmark creator is invalid",
            "stream ID" => "retention bookmark stream ID is invalid",
            "event ID" => "retention bookmark event ID is invalid",
            _ => "retention bookmark camera source ID is invalid",
        })
    );
    Ok(())
}

macro_rules! recording_overlap_clause {
    ($rec:literal, $pin:literal) => {
        concat!(
            "(", $rec, ".source_id = ", $pin, ".source_id
            OR (", $rec, ".source_id IS NULL AND (
                ", $rec, ".stream_id = ", $pin, ".source_id
                OR substr(", $rec, ".stream_id, 1, length(", $pin, ".source_id) + 1) = ", $pin, ".source_id || '/'
            )))
         AND (", $pin, ".stream_id IS NULL
            OR ", $rec, ".logical_stream_id = ", $pin, ".stream_id
            OR (", $rec, ".logical_stream_id IS NULL AND (
                ", $rec, ".stream_id = ", $pin, ".stream_id
                OR (length(", $rec, ".stream_id) > length(", $pin, ".stream_id)
                    AND substr(", $rec, ".stream_id, length(", $rec, ".stream_id) - length(", $pin, ".stream_id)) = '/' || ", $pin, ".stream_id)
            )))
         AND (
            (", $pin, ".start_ms < ", $pin, ".end_ms
                AND ", $rec, ".started_at_ms < ", $pin, ".end_ms
                AND COALESCE(
                    ", $rec, ".ended_at_ms,
                    (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = ", $rec, ".id),
                    ", $rec, ".started_at_ms
                ) > ", $pin, ".start_ms)
            OR (", $pin, ".start_ms = ", $pin, ".end_ms
                AND ", $rec, ".started_at_ms <= ", $pin, ".start_ms
                AND (
                    COALESCE(
                        ", $rec, ".ended_at_ms,
                        (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = ", $rec, ".id),
                        ", $rec, ".started_at_ms
                    ) > ", $pin, ".start_ms
                    OR (
                        COALESCE(
                            ", $rec, ".ended_at_ms,
                            (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = ", $rec, ".id),
                            ", $rec, ".started_at_ms
                        ) = ", $rec, ".started_at_ms
                        AND ", $rec, ".started_at_ms = ", $pin, ".start_ms
                    )
                ))
         )"
        )
    };
}

const HAS_RETENTION_BOOKMARKS_SQL: &str = "SELECT 1 FROM retention_bookmarks LIMIT 1";

const PROTECT_MATCHING_RECORDING_SQL: &str = concat!(
    "UPDATE recording_files
     SET protected = 1
     WHERE id = ?1
       AND finalized = 1
       AND protected = 0
       AND cleanup_pending = 0
       AND EXISTS (SELECT 1 FROM retention_bookmarks AS b WHERE ",
    recording_overlap_clause!("recording_files", "b"),
    ")"
);

const HAS_OVERLAPPING_PIN_SQL: &str = concat!(
    "SELECT 1 FROM recording_files AS r
     JOIN retention_bookmarks AS b ON ",
    recording_overlap_clause!("r", "b"),
    "
     WHERE r.id = ?1 AND r.finalized = 1 LIMIT 1"
);

fn recording_overlap_sql(alias_rec: &str, alias_pin: &str) -> String {
    format!(
        "({alias_rec}.source_id = {alias_pin}.source_id
            OR ({alias_rec}.source_id IS NULL AND (
                {alias_rec}.stream_id = {alias_pin}.source_id
                OR substr({alias_rec}.stream_id, 1, length({alias_pin}.source_id) + 1) = {alias_pin}.source_id || '/'
            )))
         AND ({alias_pin}.stream_id IS NULL
            OR {alias_rec}.logical_stream_id = {alias_pin}.stream_id
            OR ({alias_rec}.logical_stream_id IS NULL AND (
                {alias_rec}.stream_id = {alias_pin}.stream_id
                OR (length({alias_rec}.stream_id) > length({alias_pin}.stream_id)
                    AND substr({alias_rec}.stream_id, length({alias_rec}.stream_id) - length({alias_pin}.stream_id)) = '/' || {alias_pin}.stream_id)
            )))
         AND (
            ({alias_pin}.start_ms < {alias_pin}.end_ms
                AND {alias_rec}.started_at_ms < {alias_pin}.end_ms
                AND COALESCE(
                    {alias_rec}.ended_at_ms,
                    (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = {alias_rec}.id),
                    {alias_rec}.started_at_ms
                ) > {alias_pin}.start_ms)
            OR ({alias_pin}.start_ms = {alias_pin}.end_ms
                AND {alias_rec}.started_at_ms <= {alias_pin}.start_ms
                AND (
                    COALESCE(
                        {alias_rec}.ended_at_ms,
                        (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = {alias_rec}.id),
                        {alias_rec}.started_at_ms
                    ) > {alias_pin}.start_ms
                    OR (
                        COALESCE(
                            {alias_rec}.ended_at_ms,
                            (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = {alias_rec}.id),
                            {alias_rec}.started_at_ms
                        ) = {alias_rec}.started_at_ms
                        AND {alias_rec}.started_at_ms = {alias_pin}.start_ms
                    )
                ))
         )"
    )
}

pub(in crate::storage::catalog) async fn initialize(
    connection: &turso::Connection,
) -> anyhow::Result<()> {
    let added_manual = super::ensure_column(
        connection,
        "recording_files",
        "manual_protected",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    if added_manual {
        connection
            .execute(
                "UPDATE recording_files SET manual_protected = 1 WHERE protected = 1",
                (),
            )
            .await?;
    }
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS retention_bookmarks (
                 id TEXT PRIMARY KEY,
                 source_id TEXT NOT NULL,
                 stream_id TEXT,
                 start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
                 end_ms INTEGER NOT NULL CHECK (end_ms >= start_ms),
                 event_id TEXT,
                 label TEXT NOT NULL DEFAULT '',
                 note TEXT NOT NULL DEFAULT '',
                 created_by TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS retention_bookmarks_source_span
                 ON retention_bookmarks(source_id, start_ms, end_ms, id);
             CREATE INDEX IF NOT EXISTS retention_bookmarks_created
                 ON retention_bookmarks(created_at_ms DESC, id);
             CREATE TABLE IF NOT EXISTS retention_bookmark_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 revision INTEGER NOT NULL CHECK (revision >= 0)
             );
             INSERT OR IGNORE INTO retention_bookmark_state VALUES (1, 0);
             CREATE TRIGGER IF NOT EXISTS retention_bookmarks_revision_insert
             AFTER INSERT ON retention_bookmarks BEGIN
                 UPDATE retention_bookmark_state SET revision = revision + 1 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS retention_bookmarks_revision_delete
             AFTER DELETE ON retention_bookmarks BEGIN
                 UPDATE retention_bookmark_state SET revision = revision + 1 WHERE id = 1;
             END;",
        )
        .await?;
    let overlap = recording_overlap_sql("recording_files", "b");
    connection
        .execute(
            &format!(
                "UPDATE recording_files
                 SET protected = 1
                 WHERE finalized = 1
                   AND protected = 0
                   AND cleanup_pending = 0
                   AND EXISTS (SELECT 1 FROM retention_bookmarks AS b WHERE {overlap})"
            ),
            (),
        )
        .await?;
    Ok(())
}

pub(in crate::storage::catalog) async fn protect_matching_recording(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<()> {
    if super::query_optional_row_cached(connection, HAS_RETENTION_BOOKMARKS_SQL, ())
        .await?
        .is_none()
    {
        return Ok(());
    }
    super::execute_cached(
        connection,
        PROTECT_MATCHING_RECORDING_SQL,
        turso::params![recording_id],
    )
    .await?;
    Ok(())
}

pub(in crate::storage::catalog) async fn has_overlapping_pin(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<bool> {
    if super::query_optional_row_cached(connection, HAS_RETENTION_BOOKMARKS_SQL, ())
        .await?
        .is_none()
    {
        return Ok(false);
    }
    Ok(super::query_optional_row_cached(
        connection,
        HAS_OVERLAPPING_PIN_SQL,
        turso::params![recording_id],
    )
    .await?
    .is_some())
}

pub(super) async fn execute(
    connection: &turso::Connection,
    command: Command,
    read_cache: &super::read_cache::CatalogReadCache,
) -> anyhow::Result<()> {
    match command {
        Command::Create { input, reply } => {
            let result = create(connection, input).await;
            if result.is_ok() {
                read_cache.invalidate_file_stats();
            }
            let _ = reply.send(result);
        }
        Command::Delete {
            bookmark_id,
            actor,
            administrator,
            allowed_sources,
            reply,
        } => {
            let result = delete(
                connection,
                &bookmark_id,
                &actor,
                administrator,
                allowed_sources.as_deref(),
            )
            .await;
            if result.is_ok() {
                read_cache.invalidate_file_stats();
            }
            let _ = reply.send(result);
        }
    }
    Ok(())
}

async fn create(
    connection: &turso::Connection,
    input: CreateRetentionBookmarkInput,
) -> anyhow::Result<RetentionBookmark> {
    validate_create_input(&input)?;
    let now_ms = current_unix_time_ms();
    let id = uuid::Uuid::new_v4().to_string();
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        check_capacity(connection).await?;
        connection
            .execute(
                "INSERT INTO retention_bookmarks (
                     id, source_id, stream_id, start_ms, end_ms,
                     event_id, label, note, created_by, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                turso::params![
                    id.clone(),
                    input.source_id.clone(),
                    input.stream_id.clone(),
                    input.start_ms,
                    input.end_ms,
                    input.event_id.clone(),
                    input.label.clone(),
                    input.note.clone(),
                    input.created_by.clone(),
                    now_ms,
                ],
            )
            .await?;
        let overlap = recording_overlap_sql("r", "b");
        ensure_overlapping_recordings_pinnable(connection, &id, &overlap).await?;
        connection
            .execute(
                &format!(
                    "UPDATE recording_files
                     SET protected = 1
                     WHERE finalized = 1
                       AND protected = 0
                       AND EXISTS (
                           SELECT 1 FROM retention_bookmarks AS b
                           WHERE b.id = ?1
                             AND {rec_overlap}
                       )",
                    rec_overlap = recording_overlap_sql("recording_files", "b")
                ),
                turso::params![id.clone()],
            )
            .await
            .map_err(map_protection_fence_error)?;
        let protected_files = count_pin_protected_files(connection, &id, &overlap).await?;
        Ok(RetentionBookmark {
            id,
            source_id: input.source_id,
            stream_id: input.stream_id,
            start_ms: input.start_ms,
            end_ms: input.end_ms,
            event_id: input.event_id,
            label: input.label,
            note: input.note,
            created_by: input.created_by,
            created_at_ms: now_ms,
            protected_files,
        })
    }
    .await;
    finish_tx(connection, result).await
}

async fn ensure_overlapping_recordings_pinnable(
    connection: &turso::Connection,
    bookmark_id: &str,
    overlap: &str,
) -> anyhow::Result<()> {
    let mut fenced = connection
        .query(
            &format!(
                "SELECT 1 FROM recording_files AS r
                 JOIN retention_bookmarks AS b ON b.id = ?1 AND {overlap}
                 WHERE r.finalized = 1
                   AND r.protected = 0
                   AND (
                       r.cleanup_pending != 0
                       OR EXISTS (SELECT 1 FROM storage_recording_retirements AS sr WHERE sr.recording_id = r.id AND sr.complete = 0)
                       OR EXISTS (SELECT 1 FROM storage_recording_recovery AS rr WHERE rr.recording_id = r.id AND rr.complete = 0)
                       OR EXISTS (
                           SELECT 1 FROM recording_maintenance_claims AS mc
                           WHERE (mc.recording_id = r.id OR mc.path = r.path)
                             AND NOT EXISTS (
                                 SELECT 1 FROM recording_maintenance_execution AS me
                                 WHERE me.job_id = mc.job_id
                                   AND me.recording_id = mc.recording_id
                                   AND me.phase IN ('deleted', 'cancelled')
                             )
                       )
                       OR EXISTS (SELECT 1 FROM archive_replicas AS ar WHERE ar.kind = 'recording' AND ar.recording_id = r.id AND (ar.local_evicted = 2 OR ar.state = 'deleting'))
                   )
                 LIMIT 1"
            ),
            turso::params![bookmark_id],
        )
        .await?;
    anyhow::ensure!(
        fenced.next().await?.is_none(),
        Failure::Conflict(
            "overlapping recording is already claimed for cleanup and cannot be pinned"
        )
    );
    Ok(())
}

fn map_protection_fence_error(error: turso::Error) -> anyhow::Error {
    let message = error.to_string();
    if message.contains("automatic cleanup owns this recording")
        || message.contains("archive deletion is in progress")
        || message.contains("archive eviction is in progress")
        || message.contains("recording retirement owns this object")
        || message.contains("recording maintenance is pending")
        || message.contains("recording recovery owns this object")
    {
        Failure::Conflict("overlapping recording cannot be protected while deletion is active")
            .into()
    } else {
        error.into()
    }
}

async fn delete(
    connection: &turso::Connection,
    bookmark_id: &str,
    actor: &str,
    administrator: bool,
    allowed_sources: Option<&[String]>,
) -> anyhow::Result<DeleteRetentionBookmarkResult> {
    validate_bounded_id(bookmark_id, MAX_ID_BYTES, "retention bookmark ID")?;
    validate_bounded_id(actor, MAX_SOURCE_ID_BYTES, "retention bookmark actor")?;
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut rows = connection
            .query(
                "SELECT source_id, stream_id, start_ms, end_ms, created_by
                 FROM retention_bookmarks WHERE id = ?1",
                turso::params![bookmark_id],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(Failure::NotFound.into());
        };
        let source_id: String = row.get(0)?;
        let stream_id: Option<String> = row.get(1)?;
        let start_ms: i64 = row.get(2)?;
        let end_ms: i64 = row.get(3)?;
        let created_by: String = row.get(4)?;
        drop(rows);
        anyhow::ensure!(
            allowed_sources.is_none_or(|sources| sources.iter().any(|id| id == &source_id)),
            Failure::CameraForbidden
        );
        anyhow::ensure!(administrator || created_by == actor, Failure::Forbidden);
        let deleted = connection
            .execute(
                "DELETE FROM retention_bookmarks WHERE id = ?1",
                turso::params![bookmark_id],
            )
            .await?
            > 0;
        if deleted {
            release_unpinned_recordings(
                connection,
                &source_id,
                stream_id.as_deref(),
                start_ms,
                end_ms,
            )
            .await?;
        }
        let catalog_protected_files = query_catalog_protected_files(connection).await?;
        Ok(DeleteRetentionBookmarkResult {
            bookmark_id: bookmark_id.to_owned(),
            deleted,
            catalog_protected_files,
        })
    }
    .await;
    finish_tx(connection, result).await
}

async fn release_unpinned_recordings(
    connection: &turso::Connection,
    source_id: &str,
    stream_id: Option<&str>,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<()> {
    let overlap = recording_overlap_sql("recording_files", "b");
    connection
        .execute(
            &format!(
                "UPDATE recording_files
                 SET protected = 0
                 WHERE finalized = 1
                   AND protected = 1
                   AND manual_protected = 0
                   AND (recording_files.source_id = ?1 OR (recording_files.source_id IS NULL AND (recording_files.stream_id = ?1 OR substr(recording_files.stream_id, 1, length(?1) + 1) = ?1 || '/')))
                   AND (?2 IS NULL OR recording_files.logical_stream_id = ?2 OR (recording_files.logical_stream_id IS NULL AND (recording_files.stream_id = ?2 OR (length(recording_files.stream_id) > length(?2) AND substr(recording_files.stream_id, length(recording_files.stream_id) - length(?2)) = '/' || ?2))))
                   AND recording_files.started_at_ms <= ?4
                   AND COALESCE(
                       recording_files.ended_at_ms,
                       (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments AS f WHERE f.recording_id = recording_files.id),
                       recording_files.started_at_ms
                   ) >= ?3
                   AND NOT EXISTS (SELECT 1 FROM retention_bookmarks AS b WHERE {overlap})"
            ),
            turso::params![source_id, stream_id, start_ms, end_ms],
        )
        .await?;
    Ok(())
}

async fn count_pin_protected_files(
    connection: &turso::Connection,
    bookmark_id: &str,
    overlap: &str,
) -> anyhow::Result<u64> {
    let mut rows = connection
        .query(
            &format!(
                "SELECT COUNT(*) FROM recording_files AS r
                 JOIN retention_bookmarks AS b ON b.id = ?1 AND {overlap}
                 WHERE r.finalized = 1 AND r.protected = 1"
            ),
            turso::params![bookmark_id],
        )
        .await?;
    let count = rows
        .next()
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or(0);
    to_u64(count, "retention bookmark protected files")
}

async fn check_capacity(connection: &turso::Connection) -> anyhow::Result<()> {
    let mut rows = connection
        .query("SELECT COUNT(*) FROM retention_bookmarks", ())
        .await?;
    let count = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("retention bookmark count is missing"))?
        .get::<i64>(0)?;
    anyhow::ensure!(
        count < MAX_RETENTION_BOOKMARKS,
        Failure::Limit("retention bookmark limit reached")
    );
    Ok(())
}

async fn query_catalog_protected_files(connection: &turso::Connection) -> anyhow::Result<u64> {
    let mut rows = connection
        .query(
            "SELECT protected_files FROM recording_file_totals WHERE singleton = 1",
            (),
        )
        .await?;
    if let Some(row) = rows.next().await?
        && let Some(count) = row.get::<Option<i64>>(0)?
    {
        return to_u64(count, "catalog protected files");
    }
    drop(rows);
    let mut rows = connection
        .query(
            "SELECT COALESCE(SUM(CASE WHEN protected = 1 THEN 1 ELSE 0 END), 0) FROM recording_files",
            (),
        )
        .await?;
    let count = rows
        .next()
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or(0);
    to_u64(count, "catalog protected files")
}

pub(super) async fn list(
    connection: &turso::Connection,
    query: &RetentionBookmarkQuery,
) -> anyhow::Result<RetentionBookmarkPage> {
    validate_query(query)?;
    super::workflow::snapshot(connection, list_snapshot(connection, query)).await
}

async fn decode_list_cursor(
    connection: &turso::Connection,
    page_token: &str,
    fingerprint: &str,
) -> anyhow::Result<(i64, Option<Cursor>)> {
    let mut rev_rows = connection
        .query(
            "SELECT revision FROM retention_bookmark_state WHERE id = 1",
            (),
        )
        .await?;
    let revision = rev_rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("retention bookmark revision is missing"))?
        .get::<i64>(0)?;
    drop(rev_rows);
    if page_token.is_empty() {
        return Ok((revision, None));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(page_token)
        .map_err(|_| Failure::Invalid("retention bookmark page token is invalid"))?;
    let cursor: Cursor = serde_json::from_slice(&decoded)
        .map_err(|_| Failure::Invalid("retention bookmark page token is invalid"))?;
    anyhow::ensure!(
        cursor.fingerprint == fingerprint && cursor.revision == revision,
        Failure::Conflict("retention bookmarks changed; reload bookmarks")
    );
    Ok((revision, Some(cursor)))
}

async fn list_snapshot(
    connection: &turso::Connection,
    query: &RetentionBookmarkQuery,
) -> anyhow::Result<RetentionBookmarkPage> {
    let fingerprint = super::encode_lower_hex(Sha256::digest(serde_json::to_vec(query)?));
    let (revision, cursor) =
        decode_list_cursor(connection, &query.page_token, &fingerprint).await?;
    let catalog_protected_files = query_catalog_protected_files(connection).await?;
    let (mut from_sql, mut params) = list_conditions(query);
    let mut count_rows = connection
        .query(
            format!("SELECT COUNT(*) {from_sql}"),
            turso::params_from_iter(params.iter().cloned()),
        )
        .await?;
    let total = to_u64(
        count_rows
            .next()
            .await?
            .ok_or_else(|| anyhow::anyhow!("retention bookmark total is missing"))?
            .get(0)?,
        "retention bookmark total",
    )?;
    drop(count_rows);
    if let Some(cursor) = cursor {
        let ts_idx = params.len() + 1;
        let id_idx = ts_idx + 1;
        from_sql.push_str(&format!(
            " AND (b.created_at_ms < ?{ts_idx} OR (b.created_at_ms = ?{ts_idx} AND b.id > ?{id_idx}))"
        ));
        params.push(turso::Value::Integer(cursor.created_at_ms));
        params.push(turso::Value::Text(cursor.id));
    }
    let (bookmarks, next_page_token) = fetch_bookmark_page(
        connection,
        &from_sql,
        params,
        query.page_size,
        &fingerprint,
        revision,
    )
    .await?;
    Ok(RetentionBookmarkPage {
        bookmarks,
        total,
        next_page_token,
        catalog_protected_files,
    })
}

async fn fetch_bookmark_page(
    connection: &turso::Connection,
    from_sql: &str,
    mut params: Vec<turso::Value>,
    page_size: u32,
    fingerprint: &str,
    revision: i64,
) -> anyhow::Result<(Vec<RetentionBookmark>, String)> {
    let limit_idx = params.len() + 1;
    params.push(turso::Value::Integer(i64::from(page_size) + 1));
    let overlap = recording_overlap_sql("r", "b");
    let mut rows = connection
        .query(
            format!(
                "SELECT b.id, b.source_id, b.stream_id, b.start_ms, b.end_ms,
                        b.event_id, b.label, b.note, b.created_by, b.created_at_ms,
                        (SELECT COUNT(*) FROM recording_files AS r
                         WHERE r.finalized = 1 AND r.protected = 1 AND {overlap}) AS protected_files
                 {from_sql}
                 ORDER BY b.created_at_ms DESC, b.id LIMIT ?{limit_idx}"
            ),
            turso::params_from_iter(params),
        )
        .await?;
    let mut bookmarks = Vec::with_capacity(page_size as usize);
    let mut last = None;
    let mut more = false;
    while let Some(row) = rows.next().await? {
        if bookmarks.len() == page_size as usize {
            more = true;
            break;
        }
        let item = RetentionBookmark {
            id: row.get(0)?,
            source_id: row.get(1)?,
            stream_id: row.get(2)?,
            start_ms: row.get(3)?,
            end_ms: row.get(4)?,
            event_id: row.get(5)?,
            label: row.get(6)?,
            note: row.get(7)?,
            created_by: row.get(8)?,
            created_at_ms: row.get(9)?,
            protected_files: to_u64(row.get(10)?, "bookmark protected files")?,
        };
        last = Some(Cursor {
            fingerprint: fingerprint.to_owned(),
            revision,
            created_at_ms: item.created_at_ms,
            id: item.id.clone(),
        });
        bookmarks.push(item);
    }
    let next_page_token = if more {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(
            &last.expect("continued page has a final bookmark"),
        )?)
    } else {
        String::new()
    };
    Ok((bookmarks, next_page_token))
}

fn list_conditions(query: &RetentionBookmarkQuery) -> (String, Vec<turso::Value>) {
    let mut sql = String::from("FROM retention_bookmarks AS b WHERE 1 = 1");
    let mut params = Vec::new();
    if !query.all_sources && query.source_ids.is_empty() {
        sql.push_str(" AND 0 = 1");
        return (sql, params);
    }
    if !query.source_ids.is_empty() {
        let placeholders = (0..query.source_ids.len())
            .map(|idx| format!("?{}", params.len() + idx + 1))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(" AND b.source_id IN ({placeholders})"));
        for source_id in &query.source_ids {
            params.push(turso::Value::Text(source_id.clone()));
        }
    }
    if let (Some(start_ms), Some(end_ms)) = (query.start_ms, query.end_ms) {
        let start_idx = params.len() + 1;
        let end_idx = start_idx + 1;
        if start_ms == end_ms {
            sql.push_str(&format!(
                " AND ((b.start_ms < b.end_ms AND b.start_ms <= ?{start_idx} AND b.end_ms > ?{start_idx})
                       OR (b.start_ms = b.end_ms AND b.start_ms = ?{start_idx}))"
            ));
            params.push(turso::Value::Integer(start_ms));
        } else {
            sql.push_str(&format!(
                " AND ((b.start_ms < b.end_ms AND b.start_ms < ?{end_idx} AND b.end_ms > ?{start_idx})
                       OR (b.start_ms = b.end_ms AND b.start_ms >= ?{start_idx} AND b.start_ms < ?{end_idx}))"
            ));
            params.push(turso::Value::Integer(start_ms));
            params.push(turso::Value::Integer(end_ms));
        }
    } else if let Some(start_ms) = query.start_ms {
        let start_idx = params.len() + 1;
        sql.push_str(&format!(" AND b.end_ms >= ?{start_idx}"));
        params.push(turso::Value::Integer(start_ms));
    } else if let Some(end_ms) = query.end_ms {
        let end_idx = params.len() + 1;
        sql.push_str(&format!(" AND b.start_ms <= ?{end_idx}"));
        params.push(turso::Value::Integer(end_ms));
    }
    (sql, params)
}

async fn finish_tx<T>(
    connection: &turso::Connection,
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    match result {
        Ok(value) => {
            connection.execute_batch("COMMIT").await?;
            Ok(value)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::catalog::{CatalogRecording, RecordingCatalog};
    use crate::storage::long_term::LongTermStore;
    use crate::storage::retention::settings::{Lifetimes, Settings};

    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn insert_finalized(
        handle: &RecordingCatalogHandle,
        root: &std::path::Path,
        id: &str,
        source_id: &str,
        logical_stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> std::path::PathBuf {
        let dir = root.join(source_id).join(logical_stream_id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.mp4"));
        std::fs::write(&path, b"mp4-segment").unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: id.to_owned(),
                stream_id: format!("{source_id}/{logical_stream_id}"),
                source_id: Some(source_id.to_owned()),
                logical_stream_id: Some(logical_stream_id.to_owned()),
                started_at_ms: start_ms,
                ended_at_ms: Some(end_ms),
                path: path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 4,
                finalized: true,
            })
            .unwrap();
        path
    }

    #[test]
    fn retention_bookmark_persists_across_reopen_and_protects_from_cleanup_until_unpinned() {
        let root = test_dir("retention-bookmark-lifecycle");
        let db_path = root.join("catalog.db");
        let store = LongTermStore::new(root.clone());

        let pin_id = {
            let catalog = RecordingCatalog::open(&db_path).unwrap();
            let handle = catalog.handle();
            insert_finalized(
                &handle,
                &root,
                "rec-pinned-1",
                "cam-a",
                "main",
                1_000,
                10_000,
            );
            insert_finalized(
                &handle,
                &root,
                "rec-pinned-2",
                "cam-a",
                "sub",
                8_000,
                20_000,
            );
            insert_finalized(
                &handle,
                &root,
                "rec-unpinned",
                "cam-a",
                "main",
                25_000,
                35_000,
            );

            let created = handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    source_id: "cam-a".to_owned(),
                    stream_id: None,
                    start_ms: 5_000,
                    end_ms: 15_000,
                    event_id: Some("evt-1".to_owned()),
                    label: "Person at gate".to_owned(),
                    note: "Keep evidence".to_owned(),
                    created_by: "user-1".to_owned(),
                })
                .unwrap();
            assert_eq!(created.protected_files, 2);
            assert_eq!(handle.stats().unwrap().protected_files, 2);

            // Cleanup skips both pinned recordings and claims only the unpinned one.
            let candidate = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
            assert_eq!(candidate.recording_id, "rec-unpinned");
            std::fs::remove_file(&candidate.path).unwrap();
            handle
                .complete_cleanup(
                    &candidate.recording_id,
                    crate::storage::catalog::CatalogDeletionReason::ArchiveLimit,
                )
                .unwrap();
            assert!(
                handle
                    .claim_archive_cleanup(&store, None)
                    .unwrap()
                    .is_none()
            );

            let id = created.id;
            drop(handle);
            catalog.shutdown();
            id
        };

        // Reopen catalog and verify bookmark, protected_files, and cleanup exclusion persist.
        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let handle = reopened.handle();
        assert_eq!(handle.stats().unwrap().protected_files, 2);
        let page = handle
            .list_retention_bookmarks(RetentionBookmarkQuery {
                source_ids: vec!["cam-a".to_owned()],
                all_sources: false,
                start_ms: None,
                end_ms: None,
                page_size: 16,
                page_token: String::new(),
            })
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.bookmarks[0].id, pin_id);
        assert_eq!(page.bookmarks[0].protected_files, 2);
        assert_eq!(page.catalog_protected_files, 2);
        assert!(
            handle
                .claim_archive_cleanup(&store, None)
                .unwrap()
                .is_none()
        );

        // Unpinning restores protected_files to 0 and makes both segments eligible for cleanup.
        let deleted = handle
            .delete_retention_bookmark(&pin_id, "user-1", false, None)
            .unwrap();
        assert!(deleted.deleted);
        assert_eq!(deleted.catalog_protected_files, 0);
        assert_eq!(handle.stats().unwrap().protected_files, 0);

        let first = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
        std::fs::remove_file(&first.path).unwrap();
        handle
            .complete_cleanup(
                &first.recording_id,
                crate::storage::catalog::CatalogDeletionReason::ArchiveLimit,
            )
            .unwrap();
        let second = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
        std::fs::remove_file(&second.path).unwrap();
        handle
            .complete_cleanup(
                &second.recording_id,
                crate::storage::catalog::CatalogDeletionReason::ArchiveLimit,
            )
            .unwrap();
        assert!(
            handle
                .claim_archive_cleanup(&store, None)
                .unwrap()
                .is_none()
        );

        drop(handle);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn overlapping_pins_preserve_protection_until_final_pin_removed_and_protect_on_finalize() {
        let root = test_dir("retention-bookmark-overlap");
        let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
        let handle = catalog.handle();

        let active_path = root.join("cam-a").join("main").join("rec-active.mp4");
        std::fs::create_dir_all(active_path.parent().unwrap()).unwrap();
        std::fs::write(&active_path, b"active-mp4").unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-active".to_owned(),
                stream_id: "cam-a/main".to_owned(),
                source_id: Some("cam-a".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 10_000,
                ended_at_ms: Some(20_000),
                path: active_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 4,
                finalized: false,
            })
            .unwrap();

        let pin_a = handle
            .create_retention_bookmark(CreateRetentionBookmarkInput {
                source_id: "cam-a".to_owned(),
                stream_id: Some("main".to_owned()),
                start_ms: 12_000,
                end_ms: 12_000,
                event_id: None,
                label: "Point pin".to_owned(),
                note: String::new(),
                created_by: "user-1".to_owned(),
            })
            .unwrap();
        assert_eq!(pin_a.protected_files, 0);

        // Finalizing an overlapping recording automatically protects it.
        handle
            .update_recording_path("rec-active", &active_path, true)
            .unwrap();
        assert_eq!(handle.stats().unwrap().protected_files, 1);

        let pin_b = handle
            .create_retention_bookmark(CreateRetentionBookmarkInput {
                source_id: "cam-a".to_owned(),
                stream_id: None,
                start_ms: 11_000,
                end_ms: 18_000,
                event_id: None,
                label: "Span pin".to_owned(),
                note: String::new(),
                created_by: "user-2".to_owned(),
            })
            .unwrap();
        assert_eq!(pin_b.protected_files, 1);

        // Deleting pin A leaves recording protected by pin B.
        let after_a = handle
            .delete_retention_bookmark(&pin_a.id, "user-1", false, None)
            .unwrap();
        assert_eq!(after_a.catalog_protected_files, 1);

        // Non-creator non-admin cannot delete pin B.
        assert!(
            handle
                .delete_retention_bookmark(&pin_b.id, "user-1", false, None)
                .is_err()
        );

        // Deleting pin B clears protection.
        let after_b = handle
            .delete_retention_bookmark(&pin_b.id, "user-2", false, None)
            .unwrap();
        assert_eq!(after_b.catalog_protected_files, 0);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_expiry_skips_pinned_recordings_until_unpinned() {
        let root = test_dir("retention-bookmark-expiry");
        let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
        let handle = catalog.handle();
        insert_finalized(&handle, &root, "rec-exp", "cam-a", "main", 1_000, 2_000);

        let settings = Settings {
            default: Some(Lifetimes {
                continuous_days: Some(0.001),
                ..Default::default()
            }),
            cameras: Default::default(),
        };
        assert!(handle.request_retention_settings(Some(&settings)).unwrap());
        while handle.reconcile_retention_runtime(8).unwrap().pending {}

        let pin = handle
            .create_retention_bookmark(CreateRetentionBookmarkInput {
                source_id: "cam-a".to_owned(),
                stream_id: None,
                start_ms: 1_500,
                end_ms: 1_500,
                event_id: None,
                label: "Moment".to_owned(),
                note: String::new(),
                created_by: "admin".to_owned(),
            })
            .unwrap();
        assert_eq!(pin.protected_files, 1);
        assert!(handle.expired_retention_candidates(8).unwrap().is_empty());

        handle
            .delete_retention_bookmark(&pin.id, "admin", true, None)
            .unwrap();
        assert_eq!(handle.expired_retention_candidates(8).unwrap(), ["rec-exp"]);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_pin_on_cleanup_claimed_recording_does_not_persist_unprotected_pin() {
        let root = test_dir("retention-bookmark-fence");
        let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
        let handle = catalog.handle();
        let store = LongTermStore::new(root.clone());
        insert_finalized(&handle, &root, "rec-claimed", "cam-a", "main", 1_000, 2_000);

        let claimed = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
        assert_eq!(claimed.recording_id, "rec-claimed");

        let error = handle
            .create_retention_bookmark(CreateRetentionBookmarkInput {
                source_id: "cam-a".to_owned(),
                stream_id: None,
                start_ms: 1_000,
                end_ms: 2_000,
                event_id: None,
                label: "Should fail".to_owned(),
                note: String::new(),
                created_by: "admin".to_owned(),
            })
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<Failure>(),
            Some(Failure::Conflict(_))
        ));

        let listed = handle
            .list_retention_bookmarks(RetentionBookmarkQuery {
                source_ids: vec![],
                all_sources: true,
                start_ms: None,
                end_ms: None,
                page_size: 16,
                page_token: String::new(),
            })
            .unwrap();
        assert_eq!(listed.total, 0);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_bookmark_bounds_reject_invalid_inputs() {
        let root = test_dir("retention-bookmark-bounds");
        let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
        let handle = catalog.handle();

        let base = CreateRetentionBookmarkInput {
            source_id: "cam-a".to_owned(),
            stream_id: None,
            start_ms: 100,
            end_ms: 200,
            event_id: None,
            label: "Ok".to_owned(),
            note: "Note".to_owned(),
            created_by: "admin".to_owned(),
        };

        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    start_ms: 300,
                    end_ms: 200,
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    start_ms: -1,
                    end_ms: 200,
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    start_ms: 0,
                    end_ms: MAX_PIN_SPAN_MS + 1,
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    source_id: String::new(),
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    label: "x".repeat(MAX_LABEL_BYTES + 1),
                    ..base.clone()
                })
                .is_err()
        );
        assert!(
            handle
                .create_retention_bookmark(CreateRetentionBookmarkInput {
                    note: "x".repeat(MAX_NOTE_BYTES + 1),
                    ..base
                })
                .is_err()
        );

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
