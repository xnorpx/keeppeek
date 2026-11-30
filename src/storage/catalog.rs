use crate::{
    operational_events::{
        OperationalEvent, OperationalEventKey, OperationalEventKind, OperationalEvidence,
        OperationalSeverity,
    },
    storage::{
        metadata::{
            EventAttachment, EventSource, TimelineEvent, canonical_event_attachment, event_icon,
        },
        search::{
            EventAdvancedSearchQuery, EventEmbeddingInput, EventImageFilter, EventMetadataQuery,
            EventSearchHit, EventSearchPage, EventSearchSemanticSummary, EventSearchTerm,
            EventSemanticSearchQuery, EventTextSearchQuery, normalize_search_text,
        },
    },
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::JoinHandle,
    time::Duration,
};

mod advanced_search;
pub(crate) mod analytics;
pub(crate) mod archive;
pub mod archive_playback;
pub(crate) mod authority;
mod event_write;
pub mod locations;
pub mod maintenance;
mod native_close;
mod read_cache;
pub(crate) mod readers;
pub(crate) mod relocation;
pub mod retention;
pub mod workflow;

/// Bounded prepared-statement cache for single-connection catalog loops.
mod stmt_cache {
    const MAX_CACHED_STATEMENTS: usize = 64;

    pub struct StatementCache {
        // ponytail: 64-entry vector with static-str comparison avoids hashing and keeps memory bounded.
        entries: Vec<(&'static str, turso::Statement)>,
    }

    impl StatementCache {
        pub fn new() -> Self {
            Self {
                entries: Vec::with_capacity(16),
            }
        }

        pub fn evict(&mut self, sql: &'static str) {
            if let Some(pos) = self.entries.iter().position(|(key, _)| *key == sql) {
                self.entries.swap_remove(pos);
            }
        }

        pub async fn prepare(
            &mut self,
            connection: &turso::Connection,
            sql: &'static str,
        ) -> anyhow::Result<turso::Statement> {
            if let Some(pos) = self.entries.iter().position(|(key, _)| *key == sql) {
                return Ok(self.entries[pos].1.clone());
            }
            let stmt = connection.prepare(sql).await?;
            if self.entries.len() >= MAX_CACHED_STATEMENTS {
                self.entries.remove(0);
            }
            self.entries.push((sql, stmt.clone()));
            Ok(stmt)
        }

        pub async fn execute(
            &mut self,
            connection: &turso::Connection,
            sql: &'static str,
            params: impl turso::IntoParams,
        ) -> anyhow::Result<u64> {
            let mut stmt = self.prepare(connection, sql).await?;
            match stmt.execute(params).await {
                Ok(changed) => Ok(changed),
                Err(error) => {
                    if error.to_string().contains("schema") {
                        self.evict(sql);
                    }
                    Err(error.into())
                }
            }
        }

        pub async fn query(
            &mut self,
            connection: &turso::Connection,
            sql: &'static str,
            params: impl turso::IntoParams,
        ) -> anyhow::Result<CachedRows> {
            let mut stmt = self.prepare(connection, sql).await?;
            let stmt_for_rows = stmt.clone();
            match stmt.query(params).await {
                Ok(rows) => Ok(CachedRows {
                    rows,
                    stmt: stmt_for_rows,
                    finished: false,
                }),
                Err(error) => {
                    if error.to_string().contains("schema") {
                        self.evict(sql);
                    }
                    Err(error.into())
                }
            }
        }

        pub async fn query_optional_row(
            &mut self,
            connection: &turso::Connection,
            sql: &'static str,
            params: impl turso::IntoParams,
        ) -> anyhow::Result<Option<turso::Row>> {
            let mut stmt = self.prepare(connection, sql).await?;
            let mut rows = match stmt.query(params).await {
                Ok(rows) => rows,
                Err(error) => {
                    if error.to_string().contains("schema") {
                        self.evict(sql);
                    }
                    return Err(error.into());
                }
            };
            let first = rows.next().await?;
            if first.is_some() {
                // Drain remaining rows so Turso finalizes the VM state cleanly before next reuse.
                while rows.next().await?.is_some() {}
            }
            Ok(first)
        }
    }

    pub struct CachedRows {
        rows: turso::Rows,
        stmt: turso::Statement,
        finished: bool,
    }

    impl CachedRows {
        pub async fn next(&mut self) -> turso::Result<Option<turso::Row>> {
            let result = self.rows.next().await;
            if !matches!(result, Ok(Some(_))) {
                self.finished = true;
            }
            result
        }
    }

    impl Drop for CachedRows {
        fn drop(&mut self) {
            if !self.finished {
                let _ = self.stmt.reset();
            }
        }
    }
}

use read_cache::CatalogReadCache;
use stmt_cache::StatementCache;

const COMMAND_CAPACITY: usize = 256;
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const WRITER_CACHE_SIZE_KIB: std::num::NonZeroU32 = std::num::NonZeroU32::new(32_768).unwrap();
const READER_CACHE_SIZE_KIB: std::num::NonZeroU32 = std::num::NonZeroU32::new(16_384).unwrap();
const MAX_SEARCH_PAGE_TOKEN_BYTES: usize = 4_096;
const MAX_EVENT_ATTACHMENTS: usize = 32;
const MAX_ATTACHMENT_ID_BYTES: usize = 64;
const MAX_ATTACHMENT_TYPE_BYTES: usize = 64;
const MAX_CONTENT_TYPE_BYTES: usize = 128;
const MAX_ATTACHMENT_TEXT_CHARS: usize = 4_096;
const MAX_EVENT_TEXT_CHARS: usize = 4_096;
const MAX_EVENT_PAYLOAD_BYTES: usize = 16 * 1_024;
/// Bounds exact recent coverage detail while retaining per-stream totals.
const MAX_COVERAGE_RANGES_PER_STREAM: usize = 256;
/// Keeps exact coverage scans bounded while long-term totals remain aggregated.
const MAX_COVERAGE_WINDOW_MS: i64 = 31 * 86_400_000;
/// Bounds retained deletion evidence independently from the recording lifetime.
const MAX_DELETION_LEDGER_ROWS: i64 = 10_000;
const MAX_DELETIONS_PER_STREAM: usize = 256;
#[cfg(not(test))]
const MAX_SEMANTIC_CANDIDATES: i64 = 10_000;
#[cfg(test)]
const MAX_SEMANTIC_CANDIDATES: i64 = 10;
const RESOLVE_EVENT_KEYFRAME_SQL: &str = "SELECT l.event_id, l.stream_id, e.start_time_ms,
                        l.recording_id, l.fragment_sequence, f.start_ms,
                        r.path, k.byte_offset, k.byte_len
         FROM recording_event_keyframes AS l
         JOIN recording_events AS e ON e.id = l.event_id
         JOIN recording_keyframes AS k
             ON k.recording_id = l.recording_id
            AND k.fragment_sequence = l.fragment_sequence
         JOIN recording_fragments AS f
             ON f.recording_id = l.recording_id
            AND f.sequence = l.fragment_sequence
         JOIN recording_files AS r ON r.id = l.recording_id
                 WHERE l.event_id = ?1 AND l.stream_id = ?2
                     AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EventPublicationIdentity {
    pub(crate) publication_id: String,
    pub(crate) fingerprint: String,
}

const EVENT_SEARCH_COLUMNS: &str = "e.id, e.camera_id, e.stream, e.source, e.kind,
         e.start_time_ms, e.end_time_ms, e.confidence, e.bbox_json, e.zone,
         e.thumbnail_filename, e.revision, e.bbox_attachment_id, e.attachments_json,
         e.canonical_attachment_id, e.icon_key, e.rejected_icon_key,
         COALESCE(
             e.text,
             (SELECT t.display_value
              FROM recording_event_search_terms AS t
              WHERE t.event_id = e.id AND t.field = 'text'
              ORDER BY t.normalized_value
              LIMIT 1)
         ) AS text";

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EventSearchCursor {
    Metadata {
        fingerprint: String,
        event_snapshot_rowid: i64,
        search_revision: i64,
        last_start_time_ms: i64,
        last_event_id: String,
    },
    Text {
        fingerprint: String,
        event_snapshot_rowid: i64,
        search_revision: i64,
        last_start_time_ms: i64,
        last_event_id: String,
    },
    Semantic {
        fingerprint: String,
        event_snapshot_rowid: i64,
        embedding_snapshot_rowid: i64,
        search_revision: i64,
        last_distance_bits: u64,
        last_start_time_ms: i64,
        last_event_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogRecording {
    pub id: String,
    pub stream_id: String,
    pub source_id: Option<String>,
    pub logical_stream_id: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub path: String,
    pub init_offset: u64,
    pub init_len: u64,
    pub finalized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogFragment {
    pub recording_id: String,
    pub sequence: u64,
    pub start_ms: i64,
    pub duration_ms: u64,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub random_access: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogMediaFragment {
    pub recording_id: String,
    pub recording_started_at_ms: i64,
    pub path: String,
    pub init_offset: u64,
    pub init_len: u64,
    pub sequence: u64,
    pub start_ms: i64,
    pub duration_ms: u64,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub archive: Option<archive_playback::ArchiveRead>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTimelapseFragment {
    pub fragment: CatalogMediaFragment,
    pub finalized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTimelapseLookup {
    pub catalog_revision: u64,
    pub candidates: Vec<Option<CatalogTimelapseFragment>>,
    pub retained_ranges: Vec<(i64, i64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogKeyframe {
    pub recording_id: String,
    pub fragment_sequence: u64,
    pub byte_offset: u64,
    pub byte_len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEventKeyframeLink {
    pub event_id: String,
    pub stream_id: String,
    pub recording_id: String,
    pub fragment_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventKeyframeLocation {
    pub event_id: String,
    pub stream_id: String,
    pub event_time_ms: i64,
    pub recording_id: String,
    pub fragment_sequence: u64,
    pub fragment_start_ms: i64,
    pub path: String,
    pub byte_offset: u64,
    pub byte_len: u64,
    pub archive: Option<archive_playback::ArchiveRead>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogMediaObjectLocation {
    pub recording_id: String,
    pub fragment_sequence: u64,
    pub path: String,
    pub initialization_offset: u64,
    pub initialization_len: u64,
    pub fragment_offset: u64,
    pub fragment_len: u64,
    pub keyframe_offset: u64,
    pub keyframe_len: u64,
    pub archive: Option<archive_playback::ArchiveRead>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogScrubKeyframe {
    pub fragment_start_ms: i64,
    pub finalized: bool,
    pub location: CatalogMediaObjectLocation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogCleanupCandidate {
    pub recording_id: String,
    pub stream_id: String,
    pub path: PathBuf,
    pub file_bytes: u64,
    pub pending: bool,
    pub retention_expiry: bool,
}

#[derive(Default)]
struct CleanupFilter {
    store: Option<super::long_term::LongTermStore>,
    recording_id: Option<String>,
    deadline: Option<std::time::Instant>,
}

#[derive(Debug, Clone)]
pub(crate) struct EventPreviewRequest {
    pub event_id: String,
    pub source_id: String,
    pub stream_id: String,
    pub recording_stream_id: String,
    pub event_time_ms: i64,
    pub start_time_ms: i64,
    pub end_time_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct EventPreviewResolution {
    pub event_id: String,
    pub keyframes: Vec<EventKeyframeLocation>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogStats {
    pub recording_files: u64,
    pub finalized_files: u64,
    pub active_files: u64,
    pub protected_files: u64,
    pub recording_bytes: u64,
    pub fragments: u64,
    pub fragment_bytes: u64,
    pub events: u64,
    pub open_events: u64,
    pub event_thumbnails: u64,
    pub oldest_recording_at_ms: Option<i64>,
    pub newest_recording_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct CatalogEventThumbnailBackupEntry {
    pub event_id: String,
    pub file_name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogCoverageSnapshot {
    pub revision: u64,
    pub updated_at_ms: i64,
    pub streams: Vec<CatalogStreamCoverage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogDeletionReason {
    ArchiveLimit,
    RetentionExpiry,
    DiskPressure,
    Reconciliation,
    Migration,
    Unknown,
}

impl CatalogDeletionReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ArchiveLimit => "archive_limit",
            Self::RetentionExpiry => "retention_expiry",
            Self::DiskPressure => "disk_pressure",
            Self::Reconciliation => "reconciliation",
            Self::Migration => "migration",
            Self::Unknown => "unknown",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "archive_limit" => Some(Self::ArchiveLimit),
            "retention_expiry" => Some(Self::RetentionExpiry),
            "disk_pressure" => Some(Self::DiskPressure),
            "reconciliation" => Some(Self::Reconciliation),
            "migration" => Some(Self::Migration),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogDeletionRange {
    pub start_ms: i64,
    pub end_ms: i64,
    pub deleted_at_ms: i64,
    pub reason: CatalogDeletionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CatalogCoverageBucket {
    pub start_ms: i64,
    pub end_ms: i64,
    pub coverage_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogStreamCoverage {
    pub stream_id: String,
    pub source_id: Option<String>,
    pub logical_stream_id: Option<String>,
    pub finalized_files: u64,
    pub active_files: u64,
    pub recording_bytes: u64,
    pub playable_fragments: u64,
    pub fragment_bytes: u64,
    pub oldest_recording_at_ms: Option<i64>,
    pub newest_recording_at_ms: Option<i64>,
    pub retained_coverage_ms: u64,
    pub selected_coverage_ms: u64,
    pub selected_fragment_bytes: u64,
    pub selected_first_start_ms: Option<i64>,
    pub selected_last_end_ms: Option<i64>,
    pub largest_gap_ms: u64,
    pub last_finalized_at_ms: Option<i64>,
    pub last_catalog_commit_at_ms: Option<i64>,
    pub ranges: Vec<(i64, i64)>,
    pub range_count: u64,
    pub bucket_ms: u64,
    pub buckets: Vec<CatalogCoverageBucket>,
    pub deletions: Vec<CatalogDeletionRange>,
}

#[derive(Clone)]
pub struct RecordingCatalogHandle {
    legacy_cleanup: Arc<Mutex<()>>,
    readers: Arc<readers::Registry>,
    read_cache: Arc<CatalogReadCache>,
    tx: SyncSender<Command>,
    search_tx: SyncSender<SearchCommand>,
    retention: std::sync::Weak<retention::Connection>,
    retention_shutdown: Arc<AtomicBool>,
    semantic_available: Arc<AtomicBool>,
}

pub struct RecordingCatalog {
    handle: RecordingCatalogHandle,
    thread: Option<JoinHandle<()>>,
    maintenance_shutdown: Arc<AtomicBool>,
    retention_connection: Option<Arc<retention::Connection>>,
    maintenance: Option<JoinHandle<()>>,
    search_thread: Option<JoinHandle<()>>,
}

struct LegacyRecording {
    id: String,
    path: PathBuf,
    finalized: bool,
    cleanup_pending: bool,
    needs_keyframe_backfill: bool,
    needs_finalization_refresh: bool,
    needs_file_metadata_refresh: bool,
}

#[cfg(test)]
#[path = "catalog/startup_refresh_tests.rs"]
mod startup_refresh_tests;

enum Command {
    Archive {
        request: archive::Request,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<archive::Reply>>,
    },
    MetadataInfo {
        reply: SyncSender<anyhow::Result<authority::MetadataInfo>>,
    },
    ReadLease {
        request: readers::Request,
        reply: SyncSender<anyhow::Result<readers::Reply>>,
    },
    VolumeLocation {
        request: locations::Request,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<locations::Reply>>,
    },
    RecoverDeletions {
        archive: super::long_term::inspection::Archive,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<maintenance::jobs::recovery::Summary>>,
    },
    ReindexRecording {
        expected: maintenance::reconciliation::Row,
        revision: u64,
        index: super::long_term::inspection::container::Index,
        evidence: maintenance::reconciliation::reindex::Evidence,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<()>>,
    },
    ReconcileMissing {
        expected: maintenance::reconciliation::Row,
        revision: u64,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<()>>,
    },
    DeletionWork {
        actor: String,
        id: String,
        action: maintenance::jobs::execution::Action,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<maintenance::jobs::execution::Report>>,
    },
    ClaimRecordings {
        actor: String,
        id: String,
        named: bool,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<Vec<maintenance::jobs::claims::Claim>>>,
    },
    DeletionIntent {
        request: maintenance::jobs::Request,
        reply: SyncSender<anyhow::Result<maintenance::jobs::Job>>,
    },
    UpsertRecording {
        recording: CatalogRecording,
        reply: SyncSender<anyhow::Result<()>>,
    },
    InsertFragment {
        fragment: CatalogFragment,
        reply: SyncSender<anyhow::Result<()>>,
    },
    InsertFragmentWithKeyframe {
        fragment: CatalogFragment,
        keyframe: CatalogKeyframe,
        reply: SyncSender<anyhow::Result<()>>,
    },
    InsertFragmentsWithKeyframes {
        items: Vec<(CatalogFragment, CatalogKeyframe)>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    Relocation {
        request: relocation::Request,
        reply: SyncSender<anyhow::Result<Option<relocation::Move>>>,
    },
    FinalizedRelocation {
        source: String,
        destination: String,
        reply: SyncSender<anyhow::Result<Option<(String, String)>>>,
    },
    UpdateRecordingPath {
        recording_id: String,
        path: String,
        finalized: bool,
        reply: SyncSender<anyhow::Result<()>>,
    },
    FragmentsInRange {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<Vec<CatalogFragment>>>,
    },
    MediaFragmentsInRange {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<Vec<CatalogMediaFragment>>>,
    },
    InsertEvent {
        event: TimelineEvent,
        publication: Option<EventPublicationIdentity>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    CloseEvent {
        id: String,
        end_time_ms: i64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    CloseNativeEvents {
        endings: Vec<(String, i64)>,
        reply: SyncSender<anyhow::Result<Vec<Option<TimelineEvent>>>>,
    },
    AttachEventThumbnail {
        id: String,
        thumbnail_filename: String,
        byte_len: u64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    DetachEventThumbnail {
        id: String,
        reply: SyncSender<anyhow::Result<()>>,
    },
    DetachEventThumbnailFile {
        thumbnail_filename: String,
        reply: SyncSender<anyhow::Result<()>>,
    },
    EventThumbnailFilenames {
        reply: SyncSender<anyhow::Result<Vec<String>>>,
    },
    EventsInRange {
        camera_id: String,
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<Vec<TimelineEvent>>>,
    },
    EventById {
        id: String,
        reply: SyncSender<anyhow::Result<Option<TimelineEvent>>>,
    },
    Workflow {
        command: workflow::Command,
        reply: SyncSender<anyhow::Result<Vec<workflow::State>>>,
    },
    EventPublicationIdentity {
        id: String,
        reply: SyncSender<anyhow::Result<Option<EventPublicationIdentity>>>,
    },
    UpsertOperationalEvent {
        event: OperationalEvent,
        reply: SyncSender<anyhow::Result<()>>,
    },
    OperationalEventsInRange {
        camera_id: String,
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<Vec<OperationalEvent>>>,
    },
    LinkEventKeyframe {
        link: CatalogEventKeyframeLink,
        reply: SyncSender<anyhow::Result<()>>,
    },
    ResolveEventKeyframe {
        event_id: String,
        stream_id: String,
        reply: SyncSender<anyhow::Result<Option<EventKeyframeLocation>>>,
    },
    BackfillKeyframes {
        recording_id: String,
        keyframes: Vec<CatalogKeyframe>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    BackfillRecordingIdentity {
        recording_stream_id: String,
        source_id: String,
        logical_stream_id: String,
        reply: SyncSender<anyhow::Result<()>>,
    },
    DeleteRecording {
        recording_id: String,
        reply: SyncSender<anyhow::Result<()>>,
    },
    ClaimCleanupCandidate {
        filter: CleanupFilter,
        reply: SyncSender<anyhow::Result<Option<CatalogCleanupCandidate>>>,
    },
    PendingCleanupCandidate {
        reply: SyncSender<anyhow::Result<Option<CatalogCleanupCandidate>>>,
    },
    CompleteCleanup {
        recording_id: String,
        reason: CatalogDeletionReason,
        reply: SyncSender<anyhow::Result<()>>,
    },
    CancelCleanup {
        recording_id: String,
        reply: SyncSender<anyhow::Result<()>>,
    },
    SetRecordingProtected {
        recording_id: String,
        protected: bool,
        reply: SyncSender<anyhow::Result<()>>,
    },
    ReplaceEventSearchTerms {
        event_id: String,
        terms: Vec<EventSearchTerm>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    SetEventEmbedding {
        event_id: String,
        input: EventEmbeddingInput,
        reply: SyncSender<anyhow::Result<()>>,
    },
    DeleteEventEmbedding {
        event_id: String,
        model_id: String,
        model_version: Option<String>,
        reply: SyncSender<anyhow::Result<u64>>,
    },
    Analytics(analytics::WriteCommand),
    #[cfg(test)]
    Snapshot {
        destination: PathBuf,
        maximum_bytes: u64,
        reply: SyncSender<anyhow::Result<u64>>,
    },
    Shutdown,
}

enum SearchCommand {
    Maintenance(maintenance::ReadRequest),
    Analytics(analytics::ReadCommand),
    Stats {
        reply: SyncSender<anyhow::Result<CatalogStats>>,
    },
    Bookmarks {
        query: workflow::BookmarkQuery,
        reply: SyncSender<anyhow::Result<workflow::BookmarkPage>>,
    },
    Metadata {
        query: EventMetadataQuery,
        reply: SyncSender<anyhow::Result<EventSearchPage>>,
    },
    Text {
        query: EventTextSearchQuery,
        reply: SyncSender<anyhow::Result<EventSearchPage>>,
    },
    Semantic {
        query: EventSemanticSearchQuery,
        reply: SyncSender<anyhow::Result<EventSearchPage>>,
    },
    Advanced {
        query: Box<EventAdvancedSearchQuery>,
        reply: SyncSender<anyhow::Result<EventSearchPage>>,
    },
    Availability {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        bucket_ms: u64,
        reply: SyncSender<anyhow::Result<Vec<(i64, i64)>>>,
    },
    TimelineRanges {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<Vec<(i64, i64)>>>,
    },
    BucketedTimelineRanges {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        bucket_ms: u64,
        reply: SyncSender<anyhow::Result<Vec<(i64, i64)>>>,
    },
    OpenOperationalEvents {
        reply: SyncSender<anyhow::Result<Vec<OperationalEvent>>>,
    },
    Coverage {
        start_ms: i64,
        end_ms: i64,
        reply: SyncSender<anyhow::Result<CatalogCoverageSnapshot>>,
    },
    TimelapseLookup {
        stream_id: String,
        start_ms: i64,
        end_ms: i64,
        targets_ms: Vec<i64>,
        tolerance_ms: i64,
        reply: SyncSender<anyhow::Result<CatalogTimelapseLookup>>,
    },
    VolumeLocation {
        request: locations::Request,
        deadline: std::time::Instant,
        reply: SyncSender<anyhow::Result<Option<locations::Reply>>>,
    },
    Shutdown,
}

async fn configure_connection(
    connection: &turso::Connection,
    cache_size_kib: std::num::NonZeroU32,
) -> anyhow::Result<()> {
    connection
        .execute_batch(&format!(
            "PRAGMA cache_size = -{cache_size_kib};
             PRAGMA temp_store = MEMORY;"
        ))
        .await?;
    Ok(())
}

fn connect_configured(
    database: &turso::Database,
    cache_size_kib: std::num::NonZeroU32,
) -> anyhow::Result<turso::Connection> {
    let connection = database.connect()?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    pollster::block_on(configure_connection(&connection, cache_size_kib))?;
    Ok(connection)
}

impl RecordingCatalog {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_inner(path, None)
    }

    /// Opens a bound catalog without creating or adopting a replacement database.
    ///
    /// # Errors
    /// Rejects missing files, changed directory identity, and mismatched catalog authority.
    pub fn open_managed(
        path: &Path,
        expected: &authority::Authority,
        root_identity: &super::volumes::root::Identity,
    ) -> anyhow::Result<Self> {
        Self::open_inner(path, Some((expected, root_identity)))
    }

    fn open_inner(
        path: &Path,
        expected: Option<(&authority::Authority, &super::volumes::root::Identity)>,
    ) -> anyhow::Result<Self> {
        let (database, lease) = Self::bootstrap_database(path, expected)?;
        let lease = Arc::new(lease);
        let connection = connect_configured(&database, WRITER_CACHE_SIZE_KIB)?;
        let search_connection = connect_configured(&database, READER_CACHE_SIZE_KIB)?;
        let (legacy_recordings, semantic_ok) = pollster::block_on(prepare_catalog(&connection))?;
        // ponytail: Authority lease verifies durability with FULL; WAL runtime batches stay crash-safe under NORMAL without fsyncing every fragment tx.
        pollster::block_on(connection.execute("PRAGMA synchronous = NORMAL", ()))?;

        let (tx, rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (search_tx, search_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let readers = Arc::new(readers::Registry::new(&lease));
        let read_cache = Arc::new(CatalogReadCache::new());
        let maintenance_shutdown = Arc::new(AtomicBool::new(false));
        let semantic_available = Arc::new(AtomicBool::new(semantic_ok));
        let retention_connection = retention::connect(&database, Arc::clone(&lease))?;
        let handle = RecordingCatalogHandle {
            legacy_cleanup: Arc::default(),
            tx,
            search_tx,
            readers: Arc::clone(&readers),
            read_cache: Arc::clone(&read_cache),
            retention: Arc::downgrade(&retention_connection),
            retention_shutdown: maintenance_shutdown.clone(),
            semantic_available: Arc::clone(&semantic_available),
        };
        let writer_lease = lease.clone();
        let writer_semantic = Arc::clone(&semantic_available);
        let writer_cache = Arc::clone(&read_cache);
        let thread = std::thread::Builder::new()
            .name("recording-catalog".to_owned())
            .spawn(move || {
                run_catalog(
                    connection,
                    rx,
                    readers,
                    &writer_cache,
                    &writer_lease,
                    &writer_semantic,
                );
            })?;
        let search_semantic = Arc::clone(&semantic_available);
        let search_cache = Arc::clone(&read_cache);
        let search_thread = std::thread::Builder::new()
            .name("recording-catalog-search".to_owned())
            .spawn(move || {
                let _lease = lease;
                run_search_catalog(
                    search_connection,
                    search_rx,
                    &search_cache,
                    &search_semantic,
                );
            })?;
        let maintenance = (!legacy_recordings.is_empty())
            .then(|| {
                let handle = handle.clone();
                let shutdown = maintenance_shutdown.clone();
                std::thread::Builder::new()
                    .name("recording-catalog-backfill".to_owned())
                    .spawn(move || backfill_legacy_recordings(handle, legacy_recordings, shutdown))
            })
            .transpose()?;

        Ok(Self {
            handle,
            thread: Some(thread),
            maintenance_shutdown,
            retention_connection: Some(retention_connection),
            maintenance,
            search_thread: Some(search_thread),
        })
    }

    fn bootstrap_database(
        path: &Path,
        expected: Option<(&authority::Authority, &super::volumes::root::Identity)>,
    ) -> anyhow::Result<(turso::Database, authority::Lease)> {
        if expected.is_none()
            && let Some(parent) = path.parent()
        {
            std::fs::create_dir_all(parent)?;
        }
        let root = expected
            .map(|(_, identity)| {
                let root = super::volumes::root::Root::open(
                    path.parent()
                        .ok_or_else(|| anyhow::anyhow!("metadata parent is missing"))?,
                )?;
                anyhow::ensure!(root.identity() == identity, "managed metadata root changed");
                Ok::<_, anyhow::Error>(root)
            })
            .transpose()?;
        let mut lease = authority::Lease::acquire(path)?;
        if let Some(root) = &root {
            lease.require_root(root)?;
            lease.require_existing()?;
        }
        let database = lease.database()?;
        let connection = database.connect()?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        if let Some((expected, _)) = expected {
            anyhow::ensure!(
                lease.verify(&connection)? == *expected,
                "managed catalog authority does not match configuration"
            );
        } else {
            lease.initialize(&connection)?;
        }
        drop(connection);
        Ok((database, lease))
    }

    pub fn handle(&self) -> RecordingCatalogHandle {
        self.handle.clone()
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    pub fn wait_for_maintenance(&mut self) {
        if let Some(maintenance) = self.maintenance.take()
            && maintenance.join().is_err()
        {
            tracing::error!("recording catalog backfill thread panicked");
        }
    }

    fn shutdown_inner(&mut self) {
        self.maintenance_shutdown.store(true, Ordering::Release);
        self.handle.read_cache.mark_closed();
        self.retention_connection.take();
        self.wait_for_maintenance();
        let _ = self.handle.search_tx.send(SearchCommand::Shutdown);
        if let Some(search_thread) = self.search_thread.take()
            && search_thread.join().is_err()
        {
            tracing::error!("recording catalog search thread panicked");
        }
        let _ = self.handle.tx.send(Command::Shutdown);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("recording catalog thread panicked");
        }
    }
}

impl Drop for RecordingCatalog {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

#[cfg(test)]
pub(crate) fn rewrite_recording_paths(
    catalog_path: &Path,
    routes: &[(PathBuf, PathBuf)],
) -> anyhow::Result<()> {
    if routes.is_empty() || !catalog_path.exists() {
        return Ok(());
    }
    let mut lease = authority::Lease::acquire(catalog_path)?;
    let connection = lease.connect()?;
    lease.initialize(&connection)?;
    rewrite_recording_paths_connection(&connection, routes)
}

pub(crate) fn rewrite_recording_paths_connection(
    connection: &turso::Connection,
    routes: &[(PathBuf, PathBuf)],
) -> anyhow::Result<()> {
    pollster::block_on(async {
        initialize_schema(connection).await?;
        let mut rows = connection
            .query("SELECT id, path, finalized FROM recording_files", ())
            .await?;
        let mut rewrites = Vec::new();
        while let Some(row) = rows.next().await? {
            let recording_id = row.get::<String>(0)?;
            let current_path = PathBuf::from(row.get::<String>(1)?);
            let finalized = row.get::<i64>(2)? != 0;
            let destination = routes
                .iter()
                .filter_map(|(from, to)| {
                    current_path
                        .strip_prefix(from)
                        .ok()
                        .map(|relative| (from.components().count(), to.join(relative)))
                })
                .max_by_key(|(specificity, _)| *specificity)
                .map(|(_, destination)| destination);
            if let Some(destination) = destination
                && destination != current_path
            {
                rewrites.push((recording_id, destination, finalized));
            }
        }
        drop(rows);
        if rewrites.is_empty() {
            return Ok(());
        }
        connection.execute_batch("BEGIN IMMEDIATE").await?;
        let result = async {
            for (recording_id, destination, finalized) in rewrites {
                let destination = destination
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("migrated recording path is not valid UTF-8"))?;
                let metadata = if finalized {
                    std::fs::metadata(destination).ok()
                } else {
                    None
                };
                let file_bytes = metadata.as_ref().map_or(0, std::fs::Metadata::len);
                let file_identity = metadata
                    .as_ref()
                    .and_then(|metadata| recording_file_identity(Path::new(destination), metadata));
                connection
                    .execute(
                        "UPDATE recording_files
                         SET path = ?1, file_bytes = ?2, file_identity = ?3
                         WHERE id = ?4",
                        turso::params![
                            destination,
                            to_i64(file_bytes, "migrated recording file bytes")?,
                            file_identity,
                            recording_id
                        ],
                    )
                    .await?;
            }
            anyhow::Ok(())
        }
        .await;
        match result {
            Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                Err(error)
            }
        }
    })
}

impl RecordingCatalogHandle {
    #[cfg(test)]
    fn test_handle(tx: SyncSender<Command>, search_tx: SyncSender<SearchCommand>) -> Self {
        Self {
            legacy_cleanup: Arc::default(),
            readers: Arc::new(readers::Registry::default()),
            read_cache: Arc::new(CatalogReadCache::new()),
            tx,
            search_tx,
            retention: std::sync::Weak::new(),
            retention_shutdown: Arc::new(AtomicBool::new(false)),
            semantic_available: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Returns whether semantic embedding storage and ranking are available.
    pub fn semantic_search_available(&self) -> bool {
        self.semantic_available.load(Ordering::Acquire)
    }

    /// Controls semantic availability so external outages isolate semantic queries from ordinary search.
    pub fn set_semantic_search_available(&self, available: bool) {
        self.semantic_available.store(available, Ordering::Release);
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub fn upsert_recording(&self, recording: CatalogRecording) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::UpsertRecording { recording, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn insert_fragment(&self, fragment: CatalogFragment) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertFragment { fragment, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub fn insert_fragment_with_keyframe(
        &self,
        fragment: CatalogFragment,
        keyframe: CatalogKeyframe,
    ) -> anyhow::Result<()> {
        let same_recording = fragment.recording_id == keyframe.recording_id;
        let same_sequence = fragment.sequence == keyframe.fragment_sequence;
        if !(same_recording && same_sequence) {
            anyhow::bail!("keyframe must belong to the inserted fragment");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertFragmentWithKeyframe {
                fragment,
                keyframe,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    /// Inserts a bounded batch of fragments and keyframes for one recording in a single transaction.
    #[tracing::instrument(level = "trace", skip_all)]
    pub fn insert_fragments_with_keyframes(
        &self,
        items: Vec<(CatalogFragment, CatalogKeyframe)>,
    ) -> anyhow::Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        anyhow::ensure!(
            items.len() <= 4_096,
            "fragment keyframe batch exceeds bounded limit"
        );
        let recording_id = items[0].0.recording_id.as_str();
        for (fragment, keyframe) in &items {
            anyhow::ensure!(
                fragment.recording_id == recording_id
                    && keyframe.recording_id == recording_id
                    && fragment.sequence == keyframe.fragment_sequence,
                "batched keyframes must belong to their inserted recording fragments"
            );
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertFragmentsWithKeyframes { items, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    /// Finds the finalized legacy object before or after publishing its new path.
    pub(crate) fn finalized_relocation(
        &self,
        source: &Path,
        destination: &Path,
    ) -> anyhow::Result<Option<(String, String)>> {
        let path = |value: &Path| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("recording path is not valid UTF-8"))
        };
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::FinalizedRelocation {
                source: path(source)?,
                destination: path(destination)?,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(BUSY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub fn update_recording_path(
        &self,
        recording_id: &str,
        path: &Path,
        finalized: bool,
    ) -> anyhow::Result<()> {
        let path = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("recording path is not valid UTF-8"))?;
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::UpdateRecordingPath {
                recording_id: recording_id.to_owned(),
                path: path.to_owned(),
                finalized,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn fragments_in_range(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<CatalogFragment>> {
        if start_ms >= end_ms {
            anyhow::bail!("fragment query start must be before end");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::FragmentsInRange {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn media_fragments_in_range(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<CatalogMediaFragment>> {
        if start_ms >= end_ms {
            anyhow::bail!("media fragment query start must be before end");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::MediaFragmentsInRange {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn timelapse_lookup(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
        targets_ms: &[i64],
        tolerance_ms: i64,
    ) -> anyhow::Result<CatalogTimelapseLookup> {
        anyhow::ensure!(
            start_ms < end_ms,
            "timelapse lookup start must be before end"
        );
        anyhow::ensure!(
            tolerance_ms >= 0,
            "timelapse tolerance must not be negative"
        );
        anyhow::ensure!(
            targets_ms.len() <= crate::storage::timelapse::MAX_SAMPLES as usize,
            "timelapse target count exceeds maximum"
        );
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::TimelapseLookup {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                targets_ms: targets_ms.to_vec(),
                tolerance_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn timeline_ranges_in_range(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<(i64, i64)>> {
        if start_ms >= end_ms {
            anyhow::bail!("timeline range query start must be before end");
        }
        if let Some(cached) = self.read_cache.timeline_ranges(stream_id, start_ms, end_ms) {
            return Ok(cached);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::TimelineRanges {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn bucketed_timeline_ranges_in_range(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
        bucket_ms: u64,
    ) -> anyhow::Result<Vec<(i64, i64)>> {
        if start_ms >= end_ms || bucket_ms == 0 {
            anyhow::bail!("availability range and bucket must be positive");
        }
        let bucket_i64 = to_i64(bucket_ms, "availability bucket")?;
        if bucket_i64 >= DAY_MS {
            return self.availability_ranges_in_range(stream_id, start_ms, end_ms, bucket_ms);
        }
        if let Some(cached) = self.read_cache.timeline_ranges(stream_id, start_ms, end_ms) {
            return Ok(read_cache::bucketize_ranges(
                &cached, start_ms, end_ms, bucket_i64,
            ));
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::BucketedTimelineRanges {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                bucket_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn availability_ranges_in_range(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
        bucket_ms: u64,
    ) -> anyhow::Result<Vec<(i64, i64)>> {
        if start_ms >= end_ms || bucket_ms == 0 {
            anyhow::bail!("availability range and bucket must be positive");
        }
        if bucket_ms == DAY_MS as u64
            && let Some(cached) = self
                .read_cache
                .day_availability_ranges(stream_id, start_ms, end_ms)
        {
            return Ok(cached);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Availability {
                stream_id: stream_id.to_owned(),
                start_ms,
                end_ms,
                bucket_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn coverage(
        &self,
        window: std::ops::Range<i64>,
    ) -> anyhow::Result<CatalogCoverageSnapshot> {
        if window.start >= window.end {
            anyhow::bail!("coverage query start must be before end");
        }
        if window.end.saturating_sub(window.start) > MAX_COVERAGE_WINDOW_MS {
            anyhow::bail!("coverage query cannot exceed 31 days");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Coverage {
                start_ms: window.start,
                end_ms: window.end,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn insert_event(&self, event: TimelineEvent) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertEvent {
                event,
                publication: None,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn insert_published_event(
        &self,
        event: TimelineEvent,
        publication: EventPublicationIdentity,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertEvent {
                event,
                publication: Some(publication),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn close_event(&self, id: &str, end_time_ms: i64) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::CloseEvent {
                id: id.to_owned(),
                end_time_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn close_native_event(
        &self,
        id: &str,
        end_time_ms: i64,
    ) -> anyhow::Result<Option<TimelineEvent>> {
        Ok(self
            .close_native_events(&[(id.to_owned(), end_time_ms)])?
            .pop()
            .expect("one native ending must return one result"))
    }

    pub(crate) fn close_native_events(
        &self,
        endings: &[(String, i64)],
    ) -> anyhow::Result<Vec<Option<TimelineEvent>>> {
        anyhow::ensure!(
            endings.len() <= NATIVE_EVENT_CLOSE_BATCH_MAX,
            "native ending batch exceeds limit"
        );
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::CloseNativeEvents {
                endings: endings.to_vec(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn attach_event_thumbnail(
        &self,
        id: &str,
        thumbnail_filename: &str,
        byte_len: u64,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::AttachEventThumbnail {
                id: id.to_owned(),
                thumbnail_filename: thumbnail_filename.to_owned(),
                byte_len,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn detach_event_thumbnail(&self, id: &str) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::DetachEventThumbnail {
                id: id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn detach_event_thumbnail_file(
        &self,
        thumbnail_filename: &str,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::DetachEventThumbnailFile {
                thumbnail_filename: thumbnail_filename.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn event_thumbnail_filenames(&self) -> anyhow::Result<Vec<String>> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::EventThumbnailFilenames { reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn events_in_range(
        &self,
        camera_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<TimelineEvent>> {
        if start_ms >= end_ms {
            anyhow::bail!("event query start must be before end");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::EventsInRange {
                camera_id: camera_id.to_owned(),
                start_ms,
                end_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn event_by_id(&self, id: &str) -> anyhow::Result<Option<TimelineEvent>> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::EventById {
                id: id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn event_publication_identity(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<EventPublicationIdentity>> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::EventPublicationIdentity {
                id: id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn upsert_operational_event(&self, event: OperationalEvent) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::UpsertOperationalEvent { event, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn operational_events_in_range(
        &self,
        camera_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> anyhow::Result<Vec<OperationalEvent>> {
        if start_ms >= end_ms {
            anyhow::bail!("operational event query start must be before end");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::OperationalEventsInRange {
                camera_id: camera_id.to_owned(),
                start_ms,
                end_ms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn open_operational_events(&self) -> anyhow::Result<Vec<OperationalEvent>> {
        if let Some(cached) = self.read_cache.cached_open_operational_events() {
            return Ok(cached);
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::OpenOperationalEvents { reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn link_event_keyframe(&self, link: CatalogEventKeyframeLink) -> anyhow::Result<()> {
        if link.event_id.is_empty() || link.stream_id.is_empty() {
            anyhow::bail!("event and stream identifiers must not be empty");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::LinkEventKeyframe { link, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn resolve_event_keyframe(
        &self,
        event_id: &str,
        stream_id: &str,
    ) -> anyhow::Result<Option<EventKeyframeLocation>> {
        if event_id.is_empty() || stream_id.is_empty() {
            anyhow::bail!("event and stream identifiers must not be empty");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::ResolveEventKeyframe {
                event_id: event_id.to_owned(),
                stream_id: stream_id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    fn backfill_keyframes(
        &self,
        recording_id: &str,
        keyframes: Vec<CatalogKeyframe>,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::BackfillKeyframes {
                recording_id: recording_id.to_owned(),
                keyframes,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn backfill_recording_identity(
        &self,
        recording_stream_id: &str,
        source_id: &str,
        logical_stream_id: &str,
    ) -> anyhow::Result<()> {
        if recording_stream_id.is_empty() || source_id.is_empty() || logical_stream_id.is_empty() {
            anyhow::bail!("recording identity fields must not be empty");
        }
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::BackfillRecordingIdentity {
                recording_stream_id: recording_stream_id.to_owned(),
                source_id: source_id.to_owned(),
                logical_stream_id: logical_stream_id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    fn delete_recording(&self, recording_id: &str) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::DeleteRecording {
                recording_id: recording_id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    #[cfg(test)]
    pub(crate) fn claim_cleanup_candidate(
        &self,
    ) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
        self.claim_automatic_cleanup(CleanupFilter::default())
    }

    pub(crate) fn claim_archive_cleanup(
        &self,
        store: &super::long_term::LongTermStore,
        expired_recording: Option<&str>,
    ) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
        self.claim_automatic_cleanup(CleanupFilter {
            store: Some(store.clone()),
            recording_id: expired_recording.map(str::to_owned),
            deadline: None,
        })
    }

    pub(crate) fn try_legacy_cleanup_owner(&self) -> anyhow::Result<Option<MutexGuard<'_, ()>>> {
        match self.legacy_cleanup.try_lock() {
            Ok(owner) => Ok(Some(owner)),
            Err(std::sync::TryLockError::WouldBlock) => Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                Err(anyhow::anyhow!("legacy cleanup owner is poisoned"))
            }
        }
    }

    fn claim_automatic_cleanup(
        &self,
        mut filter: CleanupFilter,
    ) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
        let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
        filter.deadline = Some(deadline);
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::ClaimCleanupCandidate { filter, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn pending_cleanup_candidate(
        &self,
    ) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::PendingCleanupCandidate { reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(BUSY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn complete_cleanup(
        &self,
        recording_id: &str,
        reason: CatalogDeletionReason,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::CompleteCleanup {
                recording_id: recording_id.to_owned(),
                reason,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(BUSY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn cancel_cleanup(&self, recording_id: &str) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::CancelCleanup {
                recording_id: recording_id.to_owned(),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    /// Includes or excludes a finalized recording from automatic storage cleanup.
    pub fn set_recording_protected(
        &self,
        recording_id: &str,
        protected: bool,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::SetRecordingProtected {
                recording_id: recording_id.to_owned(),
                protected,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn replace_event_search_terms(
        &self,
        event_id: &str,
        terms: Vec<EventSearchTerm>,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::ReplaceEventSearchTerms {
                event_id: event_id.to_owned(),
                terms,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn set_event_embedding(
        &self,
        event_id: &str,
        input: EventEmbeddingInput,
    ) -> anyhow::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::SetEventEmbedding {
                event_id: event_id.to_owned(),
                input,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn delete_event_embedding(
        &self,
        event_id: &str,
        model_id: &str,
        model_version: Option<&str>,
    ) -> anyhow::Result<u64> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::DeleteEventEmbedding {
                event_id: event_id.to_owned(),
                model_id: model_id.to_owned(),
                model_version: model_version.map(ToOwned::to_owned),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn search_event_metadata(
        &self,
        query: EventMetadataQuery,
    ) -> anyhow::Result<EventSearchPage> {
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Metadata { query, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn search_event_text(
        &self,
        query: EventTextSearchQuery,
    ) -> anyhow::Result<EventSearchPage> {
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Text { query, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn search_event_semantic(
        &self,
        query: EventSemanticSearchQuery,
    ) -> anyhow::Result<EventSearchPage> {
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Semantic { query, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn search_event_advanced(
        &self,
        query: EventAdvancedSearchQuery,
    ) -> anyhow::Result<EventSearchPage> {
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::Advanced {
                query: Box::new(query),
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub(crate) fn metadata_info(&self) -> anyhow::Result<authority::MetadataInfo> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::MetadataInfo { reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable or busy"))?;
        response
            .recv_timeout(BUSY_TIMEOUT)
            .map_err(|_| anyhow::anyhow!("recording catalog metadata query timed out"))?
    }

    pub fn stats(&self) -> anyhow::Result<CatalogStats> {
        if let Some(cached) = self.read_cache.cached_stats() {
            return Ok(cached);
        }
        let (reply, response) = mpsc::sync_channel(1);
        // Route catalog stats through the dedicated read/search worker so
        // full-catalog aggregates never stall recording writes or volume-mover.
        self.search_tx
            .send(SearchCommand::Stats { reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    #[cfg(test)]
    pub(crate) fn snapshot_to(
        &self,
        destination: &Path,
        maximum_bytes: u64,
    ) -> anyhow::Result<u64> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Snapshot {
                destination: destination.to_owned(),
                maximum_bytes,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(crate::backup::database::DATABASE_SNAPSHOT_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("recording catalog snapshot timed out: {error}"))?
    }
}

fn run_passive_wal_checkpoint(connection: &turso::Connection, context: &str) {
    let result = pollster::block_on(async {
        let mut rows = connection
            .query("PRAGMA wal_checkpoint(PASSIVE)", ())
            .await?;
        while rows.next().await?.is_some() {}
        anyhow::Ok(())
    });
    if let Err(error) = result {
        tracing::debug!(%error, context, "recording catalog WAL checkpoint failed");
    }
}

fn maybe_checkpoint_wal(connection: &turso::Connection, last_checkpoint: &mut std::time::Instant) {
    // ponytail: Passive checkpoints bound WAL replay cost on restart without blocking active readers.
    const WAL_CHECKPOINT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
    if last_checkpoint.elapsed() < WAL_CHECKPOINT_INTERVAL {
        return;
    }
    *last_checkpoint = std::time::Instant::now();
    run_passive_wal_checkpoint(connection, "periodic");
}

fn run_catalog(
    connection: turso::Connection,
    rx: Receiver<Command>,
    readers: Arc<readers::Registry>,
    read_cache: &CatalogReadCache,
    lease: &authority::Lease,
    semantic_available: &AtomicBool,
) {
    let intent_epoch = maintenance::jobs::Epoch::new();
    let mut last_checkpoint = std::time::Instant::now();
    let mut stmt_cache = StatementCache::new();
    while let Ok(command) = rx.recv() {
        match command {
            Command::Archive {
                request,
                deadline,
                reply,
            } => {
                let mutating = !request.is_read_only();
                let result =
                    pollster::block_on(archive::execute(&connection, &readers, request, deadline));
                if result.is_ok() && mutating {
                    read_cache.invalidate_all();
                }
                let fatal = result
                    .as_ref()
                    .is_err_and(|error| error.is::<locations::FatalTransaction>());
                let _ = reply.send(result);
                if fatal {
                    tracing::error!(
                        "archive catalog transaction state is unknown; stopping writer"
                    );
                    read_cache.invalidate_all();
                    break;
                }
            }
            Command::MetadataInfo { reply } => {
                let result = lease.verify(&connection).and_then(|authority| {
                    Ok(authority::MetadataInfo {
                        authority,
                        snapshot_bytes: crate::backup::database::snapshot_size_limit(&connection)?,
                    })
                });
                let _ = reply.send(result);
            }
            Command::ReadLease { request, reply } => {
                let _ = reply.send(pollster::block_on(readers::execute(
                    &connection,
                    &readers,
                    request,
                )));
            }
            Command::VolumeLocation {
                request,
                deadline,
                reply,
            } => {
                let invalidate_all = matches!(
                    &request,
                    locations::Request::AdvanceMove(_)
                        | locations::Request::CompleteArchive { .. }
                        | locations::Request::RecordingRetention(_)
                        | locations::Request::RecordingRecovery(_)
                );
                let finalized_recording = matches!(&request, locations::Request::Finalize(_));
                let result = pollster::block_on(async {
                    if let locations::Request::RecordingRecovery(
                        locations::recording_recovery::Action::Begin(pending, _),
                    ) = &request
                    {
                        readers::ensure_recording_idle(
                            &connection,
                            &readers,
                            &pending.recording,
                            &pending.path,
                        )
                        .await?;
                    }
                    locations::execute_cached(&connection, &mut stmt_cache, request, deadline).await
                });
                if let Ok(ref loc_reply) = result {
                    if invalidate_all {
                        read_cache.invalidate_all();
                    } else if finalized_recording {
                        if let locations::Reply::Location(Some(loc)) = loc_reply
                            && loc.object.kind == locations::Kind::Recording
                        {
                            pollster::block_on(refresh_finalized_recording_cache(
                                &connection,
                                &mut stmt_cache,
                                read_cache,
                                &loc.object.id,
                            ));
                        } else {
                            read_cache.invalidate_all();
                        }
                    }
                }
                let fatal = result
                    .as_ref()
                    .is_err_and(|error| error.is::<locations::FatalTransaction>());
                let _ = reply.send(result);
                if fatal {
                    tracing::error!(
                        "volume catalog transaction state is unknown; stopping catalog writer"
                    );
                    read_cache.invalidate_all();
                    break;
                }
            }
            Command::RecoverDeletions {
                archive,
                deadline,
                reply,
            } => {
                let result = pollster::block_on(maintenance::jobs::recovery::recover(
                    &connection,
                    &intent_epoch,
                    &archive,
                    deadline,
                ));
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::ReindexRecording {
                expected,
                revision,
                index,
                evidence,
                deadline,
                reply,
            } => {
                let result = readers::ensure_idle(&readers).and_then(|()| {
                    pollster::block_on(maintenance::reconciliation::reindex::apply(
                        &connection,
                        &expected,
                        revision,
                        index,
                        evidence,
                        deadline,
                    ))
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::ReconcileMissing {
                expected,
                revision,
                deadline,
                reply,
            } => {
                let result = readers::ensure_idle(&readers).and_then(|()| {
                    pollster::block_on(maintenance::reconciliation::remove_missing(
                        &connection,
                        &expected,
                        revision,
                        deadline,
                    ))
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::DeletionWork {
                actor,
                id,
                action,
                deadline,
                reply,
            } => {
                let result = pollster::block_on(maintenance::jobs::execution::execute(
                    &connection,
                    &intent_epoch,
                    &actor,
                    &id,
                    action,
                    deadline,
                ));
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::ClaimRecordings {
                actor,
                id,
                named,
                deadline,
                reply,
            } => {
                let result = pollster::block_on(async {
                    readers::ensure_job_idle(&connection, &readers, &actor, &id).await?;
                    maintenance::jobs::claims::reserve(&connection, &actor, &id, named, deadline)
                        .await
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::DeletionIntent { request, reply } => {
                let result = pollster::block_on(maintenance::jobs::execute(
                    &connection,
                    &intent_epoch,
                    request,
                ));
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::UpsertRecording { recording, reply } => {
                let snapshot = recording.clone();
                let result = pollster::block_on(async {
                    readers::ensure_path_change_idle(
                        &connection,
                        &readers,
                        &recording.id,
                        &recording.path,
                    )
                    .await?;
                    upsert_recording(&connection, &mut stmt_cache, recording).await
                });
                if result.is_ok() {
                    read_cache.on_upsert_recording(&snapshot);
                }
                let _ = reply.send(result);
            }
            Command::InsertFragment { fragment, reply } => {
                let span = (
                    fragment.start_ms,
                    fragment
                        .start_ms
                        .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX)),
                    fragment.byte_len,
                );
                let fence = read_cache.begin_fragment_stats_write();
                let result = pollster::block_on(insert_fragment_and_record(
                    &connection,
                    &mut stmt_cache,
                    fragment,
                ));
                match result {
                    Ok((stream_id, finalized)) => {
                        read_cache.record_fragments(
                            fence,
                            stream_id.as_deref(),
                            &[span],
                            finalized,
                        );
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        read_cache.abort_fragment_stats_write();
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::InsertFragmentWithKeyframe {
                fragment,
                keyframe,
                reply,
            } => {
                let span = (
                    fragment.start_ms,
                    fragment
                        .start_ms
                        .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX)),
                    fragment.byte_len,
                );
                let fence = read_cache.begin_fragment_stats_write();
                let result = pollster::block_on(insert_fragment_with_keyframe(
                    &connection,
                    &mut stmt_cache,
                    fragment,
                    keyframe,
                ));
                match result {
                    Ok((stream_id, finalized)) => {
                        read_cache.record_fragments(
                            fence,
                            stream_id.as_deref(),
                            &[span],
                            finalized,
                        );
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        read_cache.abort_fragment_stats_write();
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::InsertFragmentsWithKeyframes { items, reply } => {
                let spans: Vec<(i64, i64, u64)> = items
                    .iter()
                    .map(|(fragment, _)| {
                        (
                            fragment.start_ms,
                            fragment.start_ms.saturating_add(
                                i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX),
                            ),
                            fragment.byte_len,
                        )
                    })
                    .collect();
                let fence = read_cache.begin_fragment_stats_write();
                let result = pollster::block_on(insert_fragments_with_keyframes(
                    &connection,
                    &mut stmt_cache,
                    items,
                ));
                match result {
                    Ok((stream_id, finalized)) => {
                        read_cache.record_fragments(fence, stream_id.as_deref(), &spans, finalized);
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        read_cache.abort_fragment_stats_write();
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Command::Relocation { request, reply } => {
                let result =
                    pollster::block_on(relocation::dispatch(&connection, &readers, request));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::FinalizedRelocation {
                source,
                destination,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(async {
                    // Both lookups use the UNIQUE recording_files.path index. Two rows mean
                    // that the destination belongs to another object and must be left alone.
                    let mut rows = connection
                        .query(
                            "SELECT id, stream_id, finalized, cleanup_pending
                        FROM recording_files WHERE path IN (?1, ?2)",
                            [source, destination],
                        )
                        .await?;
                    let Some(row) = rows.next().await? else {
                        return Ok(None);
                    };
                    anyhow::ensure!(
                        rows.next().await?.is_none(),
                        "relocation paths belong to different recordings"
                    );
                    if row.get::<i64>(2)? == 0 || row.get::<i64>(3)? != 0 {
                        return Ok(None);
                    }
                    Ok(Some((row.get(0)?, row.get(1)?)))
                }));
            }
            Command::UpdateRecordingPath {
                recording_id,
                path,
                finalized,
                reply,
            } => {
                let result = pollster::block_on(async {
                    readers::ensure_path_change_idle(&connection, &readers, &recording_id, &path)
                        .await?;
                    update_recording_path(&connection, &recording_id, &path, finalized).await
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::FragmentsInRange {
                stream_id,
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(fragments_in_range(
                    &connection,
                    &stream_id,
                    start_ms,
                    end_ms,
                )));
            }
            Command::MediaFragmentsInRange {
                stream_id,
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(media_fragments_in_range(
                    &connection,
                    &stream_id,
                    start_ms,
                    end_ms,
                )));
            }
            Command::InsertEvent {
                event,
                publication,
                reply,
            } => {
                let result = pollster::block_on(insert_event(&connection, event, publication));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::CloseEvent {
                id,
                end_time_ms,
                reply,
            } => {
                let result = pollster::block_on(close_event(&connection, &id, end_time_ms));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::CloseNativeEvents { endings, reply } => {
                let result = pollster::block_on(close_native_events(&connection, &endings));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::AttachEventThumbnail {
                id,
                thumbnail_filename,
                byte_len,
                reply,
            } => {
                let result = pollster::block_on(attach_event_thumbnail(
                    &connection,
                    &id,
                    &thumbnail_filename,
                    byte_len,
                ));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::DetachEventThumbnail { id, reply } => {
                let result = pollster::block_on(detach_event_thumbnail(&connection, &id));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::DetachEventThumbnailFile {
                thumbnail_filename,
                reply,
            } => {
                let result = pollster::block_on(detach_event_thumbnail_file(
                    &connection,
                    &thumbnail_filename,
                ));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::EventThumbnailFilenames { reply } => {
                let _ = reply.send(pollster::block_on(event_thumbnail_filenames(&connection)));
            }
            Command::EventsInRange {
                camera_id,
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(events_in_range(
                    &connection,
                    &camera_id,
                    start_ms,
                    end_ms,
                )));
            }
            Command::EventById { id, reply } => {
                let _ = reply.send(pollster::block_on(event_by_id(&connection, &id)));
            }
            Command::Workflow { command, reply } => {
                let _ = reply.send(pollster::block_on(workflow::execute(&connection, command)));
            }
            Command::EventPublicationIdentity { id, reply } => {
                let _ = reply.send(pollster::block_on(event_publication_identity(
                    &connection,
                    &id,
                )));
            }
            Command::UpsertOperationalEvent { event, reply } => {
                let result = pollster::block_on(upsert_operational_event(&connection, event));
                if result.is_ok() {
                    read_cache.invalidate_open_operational_events();
                }
                let _ = reply.send(result);
            }
            Command::OperationalEventsInRange {
                camera_id,
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(operational_events_in_range(
                    &connection,
                    &camera_id,
                    start_ms,
                    end_ms,
                )));
            }
            Command::LinkEventKeyframe { link, reply } => {
                let _ = reply.send(pollster::block_on(link_event_keyframe(&connection, link)));
            }
            Command::ResolveEventKeyframe {
                event_id,
                stream_id,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(resolve_event_keyframe(
                    &connection,
                    &event_id,
                    &stream_id,
                )));
            }
            Command::BackfillKeyframes {
                recording_id,
                keyframes,
                reply,
            } => {
                let result = pollster::block_on(insert_backfilled_keyframes(
                    &connection,
                    &recording_id,
                    keyframes,
                ));
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::BackfillRecordingIdentity {
                recording_stream_id,
                source_id,
                logical_stream_id,
                reply,
            } => {
                let result = pollster::block_on(backfill_recording_identity(
                    &connection,
                    &recording_stream_id,
                    &source_id,
                    &logical_stream_id,
                ));
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::DeleteRecording {
                recording_id,
                reply,
            } => {
                let result = pollster::block_on(async {
                    readers::ensure_recording_idle(&connection, &readers, &recording_id, "")
                        .await?;
                    delete_recording(&connection, &recording_id).await
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::ClaimCleanupCandidate { filter, reply } => {
                let claim = claim_cleanup_candidate(&connection, &readers, &filter);
                let _ = reply.send(pollster::block_on(claim));
            }
            Command::PendingCleanupCandidate { reply } => {
                let _ = reply.send(pollster::block_on(pending_cleanup_candidate(&connection)));
            }
            Command::CompleteCleanup {
                recording_id,
                reason,
                reply,
            } => {
                let result = pollster::block_on(async {
                    readers::ensure_recording_idle(&connection, &readers, &recording_id, "")
                        .await?;
                    complete_cleanup(&connection, &recording_id, reason).await
                });
                if result.is_ok() {
                    read_cache.invalidate_all();
                }
                let _ = reply.send(result);
            }
            Command::CancelCleanup {
                recording_id,
                reply,
            } => {
                let result = pollster::block_on(cancel_cleanup(&connection, &recording_id));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::SetRecordingProtected {
                recording_id,
                protected,
                reply,
            } => {
                let result = pollster::block_on(set_recording_protected(
                    &connection,
                    &recording_id,
                    protected,
                ));
                if result.is_ok() {
                    read_cache.invalidate_stats();
                }
                let _ = reply.send(result);
            }
            Command::ReplaceEventSearchTerms {
                event_id,
                terms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(replace_event_search_terms(
                    &connection,
                    &event_id,
                    terms,
                )));
            }
            Command::SetEventEmbedding {
                event_id,
                input,
                reply,
            } => {
                let outcome = if semantic_available.load(Ordering::Acquire) {
                    pollster::block_on(set_event_embedding_record(&connection, &event_id, input))
                } else {
                    Err(anyhow::anyhow!(
                        "semantic event search is currently unavailable"
                    ))
                };
                let _ = reply.send(outcome);
            }
            Command::DeleteEventEmbedding {
                event_id,
                model_id,
                model_version,
                reply,
            } => {
                let outcome = if semantic_available.load(Ordering::Acquire) {
                    pollster::block_on(delete_event_embedding(
                        &connection,
                        &event_id,
                        &model_id,
                        model_version.as_deref(),
                    ))
                } else {
                    Err(anyhow::anyhow!(
                        "semantic event search is currently unavailable"
                    ))
                };
                let _ = reply.send(outcome);
            }
            Command::Analytics(command) => {
                pollster::block_on(analytics::execute_write(&connection, command));
            }
            #[cfg(test)]
            Command::Snapshot {
                destination,
                maximum_bytes,
                reply,
            } => {
                let _ = reply.send(crate::backup::database::snapshot_turso_database(
                    &connection,
                    &destination,
                    maximum_bytes,
                ));
            }
            Command::Shutdown => break,
        }
        maybe_checkpoint_wal(&connection, &mut last_checkpoint);
    }
}

fn run_search_catalog(
    connection: turso::Connection,
    rx: Receiver<SearchCommand>,
    read_cache: &CatalogReadCache,
    semantic_available: &AtomicBool,
) {
    pollster::block_on(warm_read_cache(&connection, read_cache));
    let mut stmt_cache = StatementCache::new();
    while let Ok(command) = rx.recv() {
        match command {
            SearchCommand::Maintenance(request) => maintenance::read(&connection, request),
            SearchCommand::VolumeLocation {
                request,
                deadline,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(locations::execute_read_only_cached(
                    &connection,
                    &mut stmt_cache,
                    request,
                    deadline,
                )));
            }
            SearchCommand::Analytics(command) => {
                pollster::block_on(analytics::execute_read(&connection, command));
            }
            SearchCommand::Bookmarks { query, reply } => {
                let _ = reply.send(pollster::block_on(workflow::list_bookmarks(
                    &connection,
                    &query,
                )));
            }
            SearchCommand::Metadata { query, reply } => {
                let _ = reply.send(pollster::block_on(search_event_metadata(
                    &connection,
                    query,
                )));
            }
            SearchCommand::Text { query, reply } => {
                let _ = reply.send(pollster::block_on(search_event_text(&connection, query)));
            }
            SearchCommand::Semantic { query, reply } => {
                let outcome = if semantic_available.load(Ordering::Acquire) {
                    pollster::block_on(search_event_semantic(&connection, query))
                } else {
                    Err(anyhow::anyhow!(
                        "semantic event search is currently unavailable"
                    ))
                };
                let _ = reply.send(outcome);
            }
            SearchCommand::Advanced { query, reply } => {
                let available = semantic_available.load(Ordering::Acquire);
                let _ = reply.send(pollster::block_on(advanced_search::execute(
                    &connection,
                    *query,
                    available,
                )));
            }
            SearchCommand::Availability {
                stream_id,
                start_ms,
                end_ms,
                bucket_ms,
                reply,
            } => {
                let result = if bucket_ms == DAY_MS as u64 {
                    pollster::block_on(day_availability_with_cache(
                        &connection,
                        read_cache,
                        &stream_id,
                        start_ms,
                        end_ms,
                    ))
                } else {
                    pollster::block_on(availability_ranges_in_range(
                        &connection,
                        &stream_id,
                        start_ms,
                        end_ms,
                        bucket_ms,
                    ))
                };
                let _ = reply.send(result);
            }
            SearchCommand::TimelineRanges {
                stream_id,
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(timeline_ranges_with_cache(
                    &connection,
                    read_cache,
                    &stream_id,
                    start_ms,
                    end_ms,
                )));
            }
            SearchCommand::BucketedTimelineRanges {
                stream_id,
                start_ms,
                end_ms,
                bucket_ms,
                reply,
            } => {
                let bucket_i64 = match to_i64(bucket_ms, "availability bucket") {
                    Ok(bucket) => bucket,
                    Err(error) => {
                        let _ = reply.send(Err(error));
                        continue;
                    }
                };
                let result = pollster::block_on(timeline_ranges_with_cache(
                    &connection,
                    read_cache,
                    &stream_id,
                    start_ms,
                    end_ms,
                ))
                .map(|ranges| read_cache::bucketize_ranges(&ranges, start_ms, end_ms, bucket_i64));
                let _ = reply.send(result);
            }
            SearchCommand::OpenOperationalEvents { reply } => {
                let generation = read_cache.operational_events_generation();
                let result = pollster::block_on(open_operational_events(&connection));
                if let Ok(ref events) = result {
                    read_cache.store_open_operational_events(generation, events.clone());
                }
                let _ = reply.send(result);
            }
            SearchCommand::Coverage {
                start_ms,
                end_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(catalog_coverage(
                    &connection,
                    start_ms..end_ms,
                )));
            }
            SearchCommand::TimelapseLookup {
                stream_id,
                start_ms,
                end_ms,
                targets_ms,
                tolerance_ms,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(timelapse_lookup_candidates(
                    &connection,
                    &stream_id,
                    start_ms,
                    end_ms,
                    &targets_ms,
                    tolerance_ms,
                )));
            }
            SearchCommand::Stats { reply } => {
                let generation = read_cache.stats_generation();
                let result = pollster::block_on(catalog_stats(&connection));
                if let Ok(ref stats) = result {
                    read_cache.store_stats(generation, stats.clone());
                }
                let _ = reply.send(result);
            }
            SearchCommand::Shutdown => break,
        }
    }
}

async fn legacy_recordings_without_keyframes(
    connection: &turso::Connection,
) -> anyhow::Result<Vec<LegacyRecording>> {
    let mut rows = connection
        .query(
                        "SELECT r.id, r.path, r.finalized, r.cleanup_pending,
                                        EXISTS (
                                                SELECT 1
                                                FROM recording_fragments AS f
                                                LEFT JOIN recording_keyframes AS k
                                                    ON k.recording_id = f.recording_id
                                                 AND k.fragment_sequence = f.sequence
                                                WHERE f.recording_id = r.id AND k.recording_id IS NULL
                                        ),
                                        r.finalized_at_ms IS NULL OR r.ended_at_ms IS NULL,
                                        r.finalized_at_ms IS NULL
                                            OR r.ended_at_ms IS NULL
                                            OR r.file_bytes IS NULL
                                            OR r.file_bytes <= 0
                                            OR r.file_identity IS NULL
             FROM recording_files AS r
             WHERE NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND NOT EXISTS (SELECT 1 FROM legacy_recording_relocations m WHERE m.id=r.id)
               AND NOT EXISTS (SELECT 1 FROM archive_replicas a WHERE a.kind='recording' AND a.recording_id=r.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0))
               AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations
                   WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled')
             ORDER BY r.started_at_ms, r.id",
            (),
        )
        .await?;
    let mut recordings = Vec::new();
    while let Some(row) = rows.next().await? {
        recordings.push(LegacyRecording {
            id: row.get(0)?,
            path: PathBuf::from(row.get::<String>(1)?),
            finalized: row.get::<i64>(2)? != 0,
            cleanup_pending: row.get::<i64>(3)? != 0,
            needs_keyframe_backfill: row.get::<i64>(4)? != 0,
            needs_finalization_refresh: row.get::<i64>(5)? != 0,
            needs_file_metadata_refresh: row.get::<i64>(6)? != 0,
        });
    }
    Ok(recordings)
}

fn backfill_legacy_recordings(
    catalog: RecordingCatalogHandle,
    recordings: Vec<LegacyRecording>,
    shutdown: Arc<AtomicBool>,
) {
    for mut recording in recordings {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if recording.cleanup_pending {
            continue;
        }
        if !recording.path.is_file() {
            let recovered = (!recording.finalized)
                .then(|| finalized_sibling(&recording.path))
                .flatten()
                .filter(|path| path.is_file());
            if let Some(path) = recovered {
                if let Err(error) = catalog.update_recording_path(&recording.id, &path, true) {
                    tracing::warn!(recording_id = recording.id, %error, "unable to recover finalized recording catalog path");
                    continue;
                }
                recording.path = path;
                recording.finalized = true;
                recording.needs_finalization_refresh = false;
            } else if recording.path.parent().is_some_and(Path::is_dir) {
                if let Err(error) = catalog.delete_recording(&recording.id) {
                    tracing::warn!(recording_id = recording.id, %error, "unable to remove stale recording catalog row");
                }
                continue;
            } else {
                tracing::warn!(
                    recording_id = recording.id,
                    path = %recording.path.display(),
                    "recording storage parent is unavailable; preserving catalog metadata",
                );
                continue;
            }
        }
        if !recording.finalized {
            continue;
        }
        if let Err(error) = backfill_finalization(&catalog, &recording) {
            tracing::warn!(recording_id = recording.id, %error, "unable to backfill recording finalization");
            continue;
        }
        if !recording.needs_keyframe_backfill {
            continue;
        }
        backfill_recording_keyframes(&catalog, &recording);
    }
}

fn backfill_recording_keyframes(catalog: &RecordingCatalogHandle, recording: &LegacyRecording) {
    let keyframes = match read_legacy_keyframes(&recording.path, &recording.id) {
        Ok(keyframes) => keyframes,
        Err(error) => {
            tracing::warn!(
                recording_id = recording.id,
                path = %recording.path.display(),
                %error,
                "unable to backfill legacy recording keyframes",
            );
            return;
        }
    };
    if let Err(error) = catalog.backfill_keyframes(&recording.id, keyframes) {
        tracing::warn!(
            recording_id = recording.id,
            path = %recording.path.display(),
            %error,
            "unable to commit legacy recording keyframes",
        );
    }
}

fn backfill_finalization(
    catalog: &RecordingCatalogHandle,
    recording: &LegacyRecording,
) -> anyhow::Result<()> {
    // File size and identity were refreshed before the maintenance thread started.
    if recording.needs_finalization_refresh {
        catalog.update_recording_path(&recording.id, &recording.path, true)?;
    }
    Ok(())
}

async fn backfill_recording_file_sizes(
    connection: &turso::Connection,
    recordings: &[LegacyRecording],
) -> anyhow::Result<()> {
    let mut pending = recordings
        .iter()
        .filter(|recording| recording.finalized && recording.needs_file_metadata_refresh)
        .peekable();
    if pending.peek().is_none() {
        return Ok(());
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        for recording in pending {
            let Ok(metadata) = std::fs::metadata(&recording.path) else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let identity = recording_file_identity(&recording.path, &metadata);
            connection
                .execute(
                    "UPDATE recording_files
                     SET file_bytes = ?1, file_identity = ?2
                     WHERE id = ?3
                       AND (file_bytes != ?1 OR file_identity IS NOT ?2)",
                    turso::params![
                        to_i64(metadata.len(), "recording file bytes")?,
                        identity,
                        recording.id.clone()
                    ],
                )
                .await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

fn finalized_sibling(active_path: &Path) -> Option<PathBuf> {
    let filename = active_path.file_name()?.to_str()?;
    filename
        .strip_suffix(".active")
        .map(|filename| active_path.with_file_name(filename))
}

fn read_legacy_keyframes(path: &Path, recording_id: &str) -> anyhow::Result<Vec<CatalogKeyframe>> {
    let reader = mp4::read_mp4(File::open(path)?)?;
    let (&track_id, _) = reader
        .tracks()
        .iter()
        .find(|(_, track)| {
            matches!(
                track.media_type(),
                Ok(mp4::MediaType::H264 | mp4::MediaType::H265)
            )
        })
        .ok_or_else(|| anyhow::anyhow!("recording has no supported video track"))?;
    Ok(reader
        .fragment_first_sample_locations(track_id)?
        .into_iter()
        .filter(|sample| sample.is_sync)
        .map(|sample| CatalogKeyframe {
            recording_id: recording_id.to_owned(),
            fragment_sequence: u64::from(sample.sequence_number),
            byte_offset: sample.location.offset,
            byte_len: u64::from(sample.location.size),
        })
        .collect())
}

async fn insert_backfilled_keyframes(
    connection: &turso::Connection,
    recording_id: &str,
    keyframes: Vec<CatalogKeyframe>,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut inserted = false;
        for keyframe in keyframes {
            if keyframe.recording_id != recording_id {
                anyhow::bail!("backfilled keyframe belongs to a different recording");
            }
            inserted |= connection
                .execute(
                    "INSERT OR IGNORE INTO recording_keyframes (
                         recording_id, fragment_sequence, byte_offset, byte_len
                     ) VALUES (?1, ?2, ?3, ?4)",
                    turso::params![
                        recording_id,
                        to_i64(keyframe.fragment_sequence, "keyframe fragment sequence")?,
                        to_i64(keyframe.byte_offset, "keyframe byte offset")?,
                        to_i64(keyframe.byte_len, "keyframe byte length")?,
                    ],
                )
                .await?
                > 0;
            reconcile_events_for_fragment(connection, recording_id, keyframe.fragment_sequence)
                .await?;
        }
        if inserted {
            rebuild_recording_coverage(connection, recording_id).await?;
            bump_catalog_revision(connection).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

const BUMP_CATALOG_REVISION_SQL: &str = "UPDATE recording_catalog_state
     SET revision = revision + 1,
         updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE id = 1";

async fn bump_catalog_revision(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute(BUMP_CATALOG_REVISION_SQL, ()).await?;
    Ok(())
}

async fn bump_catalog_revision_cached(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
) -> anyhow::Result<()> {
    stmt_cache
        .execute(connection, BUMP_CATALOG_REVISION_SQL, ())
        .await?;
    Ok(())
}

async fn backfill_recording_identity(
    connection: &turso::Connection,
    recording_stream_id: &str,
    source_id: &str,
    logical_stream_id: &str,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let changed = connection
            .execute(
                "UPDATE recording_files
                 SET source_id = COALESCE(source_id, ?2),
                     logical_stream_id = COALESCE(logical_stream_id, ?3)
                 WHERE stream_id = ?1
                                     AND (source_id IS NULL OR source_id = ?2)
                                     AND (logical_stream_id IS NULL OR logical_stream_id = ?3)
                   AND (source_id IS NULL OR logical_stream_id IS NULL)",
                turso::params![recording_stream_id, source_id, logical_stream_id],
            )
            .await?;
        if changed == 0 {
            return anyhow::Ok(());
        }
        let mut rows = connection
            .query(
                "SELECT r.id, k.fragment_sequence
                 FROM recording_files AS r
                 JOIN recording_keyframes AS k ON k.recording_id = r.id
                 JOIN recording_fragments AS f
                   ON f.recording_id = k.recording_id
                  AND f.sequence = k.fragment_sequence
                 WHERE r.stream_id = ?1
                   AND r.source_id = ?2
                   AND r.logical_stream_id = ?3
                 ORDER BY f.start_ms, r.started_at_ms, r.id, f.sequence",
                turso::params![recording_stream_id, source_id, logical_stream_id],
            )
            .await?;
        let mut fragments = Vec::new();
        while let Some(row) = rows.next().await? {
            fragments.push((
                row.get::<String>(0)?,
                to_u64(row.get(1)?, "identity backfill fragment sequence")?,
            ));
        }
        drop(rows);
        for (recording_id, fragment_sequence) in fragments {
            reconcile_events_for_fragment(connection, &recording_id, fragment_sequence).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn delete_recording(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut rows = connection
            .query(
                "SELECT protected FROM recording_files WHERE id=?1",
                [recording_id],
            )
            .await?;
        let protected = rows
            .next()
            .await?
            .map(|row| row.get::<i64>(0))
            .transpose()?
            .unwrap_or(0);
        drop(rows);
        anyhow::ensure!(
            protected == 0,
            "protected recording prevents startup reconciliation"
        );
        // Missing media does not release an existing retention obligation.
        retention::ensure_cleanup_allowed(connection, recording_id).await?;
        archive_playback::ensure_index_deletable(connection, recording_id).await?;
        record_deletion(
            connection,
            recording_id,
            CatalogDeletionReason::Reconciliation,
        )
        .await?;
        connection
            .execute(
                "DELETE FROM recording_files WHERE id = ?1",
                turso::params![recording_id],
            )
            .await?;
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn claim_cleanup_candidate(
    connection: &turso::Connection,
    readers: &readers::Registry,
    filter: &CleanupFilter,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    anyhow::ensure!(
        filter
            .deadline
            .is_none_or(|deadline| std::time::Instant::now() < deadline),
        "automatic cleanup request exceeded its time budget"
    );
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = select_cleanup_candidate(connection, readers, filter).await;
    let result = result.and_then(|candidate| {
        anyhow::ensure!(
            filter
                .deadline
                .is_none_or(|deadline| std::time::Instant::now() < deadline),
            "automatic cleanup request exceeded its time budget"
        );
        Ok(candidate)
    });
    match result {
        Ok(candidate) => {
            connection.execute_batch("COMMIT").await?;
            Ok(candidate)
        }
        Err(error) => {
            connection.execute_batch("ROLLBACK").await?;
            Err(error)
        }
    }
}

async fn select_cleanup_candidate(
    connection: &turso::Connection,
    readers: &readers::Registry,
    filter: &CleanupFilter,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    if let Some(candidate) = pending_cleanup_candidate(connection).await? {
        if (filter.recording_id.is_some() && !candidate.retention_expiry)
            || filter.store.as_ref().is_some_and(|store| {
                !store.contains_cleanup_path(&candidate.path, &candidate.stream_id)
            })
        {
            return Ok(None);
        }
        retention::ensure_cleanup_allowed(connection, &candidate.recording_id).await?;
        readers::ensure_recording_idle(
            connection,
            readers,
            &candidate.recording_id,
            &candidate.path.to_string_lossy(),
        )
        .await?;
        return Ok(Some(candidate));
    }
    retention::runtime::ensure_admission_ready(connection).await?;
    let candidate = find_cleanup_candidate(connection, filter).await?;
    if let Some(candidate) = &candidate {
        retention::ensure_cleanup_allowed(connection, &candidate.recording_id).await?;
        readers::ensure_recording_idle(
            connection,
            readers,
            &candidate.recording_id,
            &candidate.path.to_string_lossy(),
        )
        .await?;
        connection.execute("UPDATE recording_files SET cleanup_pending=1,cleanup_retention_expiry=?2 WHERE id=?1",
            turso::params![candidate.recording_id.as_str(),i64::from(candidate.retention_expiry)]).await?;
    }
    Ok(candidate)
}

async fn find_cleanup_candidate(
    connection: &turso::Connection,
    filter: &CleanupFilter,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    let prefix = |root: &Path| {
        let root = root.to_string_lossy();
        if cfg!(windows) {
            format!("{}/", root.replace('\\', "/").trim_end_matches('/'))
        } else {
            format!("{}/", root.trim_end_matches('/'))
        }
    };
    let root = filter.store.as_ref().map(|store| prefix(store.root()));
    let source = filter
        .store
        .as_ref()
        .and_then(|store| store.pending_source())
        .map(prefix);
    let (column, collation) = if cfg!(windows) {
        ("replace(path,char(92),'/')", "NOCASE")
    } else {
        ("path", "BINARY")
    };
    // Keep this exceptional nested-root match identical to long_term::legacy_stream.
    let legacy_tail = concat!(
        "[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]/",
        "[0-9][0-9]/[0-9][0-9][0-9][0-9][0-9][0-9][0-9].mp4"
    );
    let mut rows = connection
            .query(
                format!("SELECT id, path, file_bytes, cleanup_pending, stream_id
                 FROM recording_files
                 WHERE finalized = 1 AND protected = 0 AND retention_pending=0
                   AND NOT EXISTS(SELECT 1 FROM legacy_recording_relocations m WHERE m.id=recording_files.id)
                   AND (?2 IS NULL OR substr({column},1,length(?2))=?2 COLLATE {collation})
                   AND (?4 IS NULL OR substr({column},1,length(?4))!=?4 COLLATE {collation}
                       OR (substr({column},1,length(?2 || stream_id || '/'))=(?2 || stream_id || '/') COLLATE {collation}
                           AND substr({column},length(?2 || stream_id || '/')+1) GLOB ?5))
                   AND (?3 IS NULL OR (EXISTS(SELECT 1 FROM recording_retention_policies p WHERE p.camera_id=recording_files.source_id OR p.camera_id='')
                       AND retention_generation=(SELECT generation FROM recording_retention_runtime WHERE singleton=1)
                       AND EXISTS(SELECT 1 FROM recording_retention_decisions d WHERE d.recording_id=recording_files.id)))
                   AND NOT EXISTS (SELECT 1 FROM recording_retention_camera_work w WHERE w.camera_id=recording_files.source_id)
                   AND NOT EXISTS (SELECT 1 FROM recording_retention_decisions d
                                   WHERE d.recording_id=recording_files.id AND d.deadline_ms>?1)
                   -- ponytail: Split id vs path checks so Turso seeks object_id and destination_path indexes instead of scanning every active allocation.
                   AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.kind='recording' AND a.object_id=recording_files.id AND a.state!='cancelled')
                   AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.destination_path=replace(recording_files.path,char(92),'/') COLLATE NOCASE AND a.kind='recording' AND a.state NOT IN ('cancelled'))
                   AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims
                                   WHERE recording_id = recording_files.id AND active = 1)
                   AND NOT EXISTS (SELECT 1 FROM archive_replicas a
                                   WHERE a.kind='recording' AND a.recording_id=recording_files.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0))
                 {} ORDER BY cleanup_pending DESC, started_at_ms, id
                 LIMIT 1",if filter.recording_id.is_some(){"AND id=?3"} else {"AND ?3 IS NULL"}),
                turso::params![retention::now_ms()?,root.as_deref(),filter.recording_id.as_deref(),source.as_deref(),legacy_tail],
            )
            .await?;
    let candidate = rows
        .next()
        .await?
        .map(|row| {
            anyhow::Ok(CatalogCleanupCandidate {
                recording_id: row.get(0)?,
                stream_id: row.get(4)?,
                path: PathBuf::from(row.get::<String>(1)?),
                file_bytes: to_u64(row.get(2)?, "cleanup candidate file bytes")?,
                pending: row.get::<i64>(3)? != 0,
                retention_expiry: filter.recording_id.is_some(),
            })
        })
        .transpose()?;
    drop(rows);
    anyhow::Ok(candidate)
}

async fn pending_cleanup_candidate(
    connection: &turso::Connection,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    let mut rows = connection
        .query(
            "SELECT id, path, file_bytes, cleanup_retention_expiry, stream_id
             FROM recording_files
             WHERE finalized = 1 AND protected = 0 AND cleanup_pending = 1
               AND NOT EXISTS (SELECT 1 FROM archive_replicas a
                               WHERE a.kind='recording' AND a.recording_id=recording_files.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0))
               AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.kind='recording' AND a.object_id=recording_files.id AND a.state!='cancelled')
               AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.destination_path=replace(recording_files.path,char(92),'/') COLLATE NOCASE AND a.kind='recording' AND a.state NOT IN ('cancelled'))
             ORDER BY started_at_ms, id
             LIMIT 1",
            (),
        )
        .await?;
    rows.next()
        .await?
        .map(|row| {
            anyhow::Ok(CatalogCleanupCandidate {
                recording_id: row.get(0)?,
                stream_id: row.get(4)?,
                path: PathBuf::from(row.get::<String>(1)?),
                file_bytes: to_u64(row.get(2)?, "pending cleanup file bytes")?,
                pending: true,
                retention_expiry: row.get::<i64>(3)? != 0,
            })
        })
        .transpose()
}

async fn complete_cleanup(
    connection: &turso::Connection,
    recording_id: &str,
    reason: CatalogDeletionReason,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut rows = connection
            .query(
                "SELECT cleanup_retention_expiry FROM recording_files WHERE id = ?1 AND cleanup_pending = 1",
                turso::params![recording_id],
            )
            .await?;
        let pending = rows.next().await?.map(|row|row.get::<i64>(0)).transpose()?;
        drop(rows);
        if let Some(expiry)=pending {
            archive_playback::ensure_index_deletable(connection, recording_id).await?;
            let reason=if expiry!=0 {CatalogDeletionReason::RetentionExpiry} else {reason};
            record_deletion(connection, recording_id, reason).await?;
            connection
                .execute(
                    "DELETE FROM recording_files WHERE id = ?1 AND cleanup_pending = 1",
                    turso::params![recording_id],
                )
                .await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn record_deletion(
    connection: &turso::Connection,
    recording_id: &str,
    reason: CatalogDeletionReason,
) -> anyhow::Result<()> {
    connection
        .execute(
            "INSERT INTO recording_deletions (
                 stream_id, source_id, logical_stream_id, start_ms, end_ms,
                 deleted_at_ms, reason
             )
                         SELECT s.stream_id, s.source_id, s.logical_stream_id,
                                        c.start_ms, c.end_ms,
                    CAST(unixepoch('subsec') * 1000 AS INTEGER), ?2
                         FROM recording_coverage_files AS s
                         JOIN recording_coverage_ranges AS c ON c.recording_id = s.recording_id
                         WHERE s.recording_id = ?1",
            turso::params![recording_id, reason.as_str()],
        )
        .await?;
    connection
        .execute(
            "DELETE FROM recording_deletions
             WHERE id NOT IN (
                 SELECT id FROM recording_deletions
                 ORDER BY deleted_at_ms DESC, id DESC
                 LIMIT ?1
             )",
            turso::params![MAX_DELETION_LEDGER_ROWS],
        )
        .await?;
    Ok(())
}

async fn cancel_cleanup(connection: &turso::Connection, recording_id: &str) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_files SET cleanup_pending = 0,cleanup_retention_expiry=0 WHERE id = ?1",
            turso::params![recording_id],
        )
        .await?;
    Ok(())
}

async fn set_recording_protected(
    connection: &turso::Connection,
    recording_id: &str,
    protected: bool,
) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_files
             SET protected = ?1, cleanup_pending = CASE WHEN ?1 = 1 THEN 0 ELSE cleanup_pending END
             WHERE id = ?2",
            (i64::from(protected), recording_id),
        )
        .await?;
    Ok(())
}

async fn initialize_core_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    connection
        .execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS catalog_schema_migrations (
                 version INTEGER PRIMARY KEY,
                 applied_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS recording_event_search_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 revision INTEGER NOT NULL
             );
             INSERT OR IGNORE INTO recording_event_search_state (id, revision) VALUES (1, 0);
             CREATE TABLE IF NOT EXISTS recording_catalog_state (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 revision INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );
             INSERT OR IGNORE INTO recording_catalog_state (id, revision, updated_at_ms)
                 VALUES (1, 0, CAST(unixepoch('subsec') * 1000 AS INTEGER));
             CREATE TABLE IF NOT EXISTS recording_files (
                 id TEXT PRIMARY KEY,
                 stream_id TEXT NOT NULL,
                 source_id TEXT,
                 logical_stream_id TEXT,
                 started_at_ms INTEGER NOT NULL,
                 ended_at_ms INTEGER,
                 path TEXT NOT NULL UNIQUE,
                 init_offset INTEGER NOT NULL,
                 init_len INTEGER NOT NULL,
                 finalized INTEGER NOT NULL,
                 finalized_at_ms INTEGER,
                 file_identity TEXT,
                 file_bytes INTEGER NOT NULL DEFAULT 0,
                 protected INTEGER NOT NULL DEFAULT 0,
                 cleanup_pending INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS recording_files_stream_time
                 ON recording_files(stream_id, started_at_ms);
             CREATE TABLE IF NOT EXISTS recording_fragments (
                 recording_id TEXT NOT NULL REFERENCES recording_files(id) ON DELETE CASCADE,
                 sequence INTEGER NOT NULL,
                 start_ms INTEGER NOT NULL,
                 duration_ms INTEGER NOT NULL,
                 byte_offset INTEGER NOT NULL,
                 byte_len INTEGER NOT NULL,
                 random_access INTEGER NOT NULL,
                 PRIMARY KEY(recording_id, sequence)
             );
             DROP INDEX IF EXISTS recording_fragments_time;
             CREATE INDEX IF NOT EXISTS recording_fragments_recording_time
                 ON recording_fragments(recording_id, start_ms);
             CREATE TRIGGER IF NOT EXISTS recording_catalog_files_insert
             AFTER INSERT ON recording_files
             BEGIN
                 UPDATE recording_catalog_state
                 SET revision = revision + 1,
                     updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_catalog_files_update
             AFTER UPDATE ON recording_files
             BEGIN
                 UPDATE recording_catalog_state
                 SET revision = revision + 1,
                     updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_catalog_files_delete
             AFTER DELETE ON recording_files
             BEGIN
                 UPDATE recording_catalog_state
                 SET revision = revision + 1,
                     updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                 WHERE id = 1;
             END;
             DROP TRIGGER IF EXISTS recording_catalog_fragments_insert;
             CREATE TABLE IF NOT EXISTS recording_keyframes (
                 recording_id TEXT NOT NULL,
                 fragment_sequence INTEGER NOT NULL,
                 byte_offset INTEGER NOT NULL,
                 byte_len INTEGER NOT NULL,
                 PRIMARY KEY(recording_id, fragment_sequence),
                 FOREIGN KEY(recording_id, fragment_sequence)
                     REFERENCES recording_fragments(recording_id, sequence) ON DELETE CASCADE
             );
             DROP TRIGGER IF EXISTS recording_catalog_keyframes_insert;
             CREATE TABLE IF NOT EXISTS recording_deletions (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 stream_id TEXT NOT NULL,
                 source_id TEXT,
                 logical_stream_id TEXT,
                 start_ms INTEGER NOT NULL,
                 end_ms INTEGER NOT NULL,
                 deleted_at_ms INTEGER NOT NULL,
                 reason TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS recording_deletions_stream_time
                 ON recording_deletions(stream_id, start_ms, end_ms);
             CREATE TRIGGER IF NOT EXISTS recording_catalog_deletions_insert
             AFTER INSERT ON recording_deletions
             BEGIN
                 UPDATE recording_catalog_state
                 SET revision = revision + 1,
                     updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_catalog_deletions_delete
             AFTER DELETE ON recording_deletions
             BEGIN
                 UPDATE recording_catalog_state
                 SET revision = revision + 1,
                     updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
                 WHERE id = 1;
             END;
             CREATE TABLE IF NOT EXISTS recording_coverage_files (
                 recording_id TEXT PRIMARY KEY
                     REFERENCES recording_files(id) ON DELETE CASCADE,
                 stream_id TEXT NOT NULL,
                 source_id TEXT,
                 logical_stream_id TEXT,
                 fragment_count INTEGER NOT NULL,
                 fragment_bytes INTEGER NOT NULL,
                 coverage_ms INTEGER NOT NULL,
                 committed_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS recording_coverage_files_stream
                 ON recording_coverage_files(stream_id);
             CREATE TABLE IF NOT EXISTS recording_coverage_ranges (
                 recording_id TEXT NOT NULL
                     REFERENCES recording_files(id) ON DELETE CASCADE,
                 start_ms INTEGER NOT NULL,
                 end_ms INTEGER NOT NULL,
                 PRIMARY KEY(recording_id, start_ms, end_ms)
             );
             CREATE INDEX IF NOT EXISTS recording_coverage_ranges_time
                 ON recording_coverage_ranges(start_ms, end_ms);
             CREATE TABLE IF NOT EXISTS recording_events (
                 id TEXT PRIMARY KEY,
                 revision INTEGER NOT NULL DEFAULT 1,
                 publication_id TEXT,
                 publication_fingerprint TEXT,
                 camera_id TEXT NOT NULL,
                 stream TEXT,
                 source TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 start_time_ms INTEGER NOT NULL,
                 end_time_ms INTEGER,
                 confidence REAL,
                 bbox_json TEXT,
                 bbox_attachment_id TEXT,
                 zone TEXT,
                 text TEXT,
                 payload_json TEXT,
                 attachments_json TEXT NOT NULL DEFAULT '[]',
                 canonical_attachment_id TEXT,
                 icon_key TEXT NOT NULL DEFAULT 'event',
                 rejected_icon_key TEXT,
                 thumbnail_filename TEXT,
                 search_revision INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS recording_events_camera_time
                 ON recording_events(camera_id, start_time_ms, end_time_ms);
             CREATE INDEX IF NOT EXISTS recording_events_time
                 ON recording_events(start_time_ms, id);
             CREATE TABLE IF NOT EXISTS operational_events (
                 id TEXT PRIMARY KEY,
                 camera_id TEXT NOT NULL,
                 stream_id TEXT,
                 kind TEXT NOT NULL,
                 severity TEXT NOT NULL,
                 revision INTEGER NOT NULL,
                 start_time_ms INTEGER NOT NULL,
                 end_time_ms INTEGER,
                 duration_ms INTEGER,
                 cause TEXT NOT NULL,
                 explanation TEXT NOT NULL,
                 affected_streams_json TEXT NOT NULL,
                 recording_interrupted INTEGER NOT NULL,
                 evidence_source TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS operational_events_camera_time
                 ON operational_events(camera_id, start_time_ms, end_time_ms);
             CREATE INDEX IF NOT EXISTS operational_events_open
                 ON operational_events(end_time_ms, camera_id, kind, stream_id);
             CREATE TABLE IF NOT EXISTS recording_event_keyframes (
                 event_id TEXT NOT NULL REFERENCES recording_events(id) ON DELETE CASCADE,
                 stream_id TEXT NOT NULL,
                 recording_id TEXT NOT NULL,
                 fragment_sequence INTEGER NOT NULL,
                 PRIMARY KEY(event_id, stream_id),
                 FOREIGN KEY(recording_id, fragment_sequence)
                     REFERENCES recording_keyframes(recording_id, fragment_sequence)
                     ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS recording_event_search_terms (
                 event_id TEXT NOT NULL REFERENCES recording_events(id) ON DELETE CASCADE,
                 field TEXT NOT NULL,
                 normalized_value TEXT NOT NULL,
                 display_value TEXT NOT NULL,
                 PRIMARY KEY(event_id, field, normalized_value)
             );
             CREATE INDEX IF NOT EXISTS recording_event_search_terms_lookup
                 ON recording_event_search_terms(normalized_value, field, event_id);
             CREATE TRIGGER IF NOT EXISTS recording_events_search_event_type
             AFTER INSERT ON recording_events
             BEGIN
                 INSERT OR IGNORE INTO recording_event_search_terms (
                     event_id, field, normalized_value, display_value
                 ) VALUES (NEW.id, 'event_type', lower(trim(NEW.kind)), NEW.kind);
             END;
             CREATE TABLE IF NOT EXISTS recording_event_embeddings (
                 event_id TEXT NOT NULL REFERENCES recording_events(id) ON DELETE CASCADE,
                 model_id TEXT NOT NULL,
                 model_version TEXT NOT NULL DEFAULT '',
                 producer_id TEXT NOT NULL DEFAULT '',
                 created_at_ms INTEGER,
                 dimensions INTEGER NOT NULL,
                 embedding BLOB NOT NULL,
                 event_revision INTEGER,
                 PRIMARY KEY(event_id, model_id, model_version)
             );
             CREATE INDEX IF NOT EXISTS recording_event_embeddings_model
                 ON recording_event_embeddings(model_id, dimensions, event_id);",
        )
        .await?;
    ensure_column(connection, "recording_files", "source_id", "TEXT").await?;
    ensure_column(connection, "recording_files", "logical_stream_id", "TEXT").await?;
    ensure_column(connection, "recording_files", "finalized_at_ms", "INTEGER").await?;
    ensure_column(connection, "recording_files", "file_identity", "TEXT").await?;
    ensure_column(
        connection,
        "recording_coverage_files",
        "committed_at_ms",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_column(
        connection,
        "recording_files",
        "file_bytes",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_column(
        connection,
        "recording_files",
        "protected",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_column(
        connection,
        "recording_files",
        "cleanup_pending",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_column(
        connection,
        "recording_events",
        "revision",
        "INTEGER NOT NULL DEFAULT 1",
    )
    .await?;
    ensure_column(connection, "recording_events", "publication_id", "TEXT").await?;
    ensure_column(
        connection,
        "recording_event_embeddings",
        "event_revision",
        "INTEGER",
    )
    .await?;
    connection
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS recording_event_embeddings_invalidate_revision
             AFTER UPDATE OF revision ON recording_events
             WHEN NEW.revision <> OLD.revision
             BEGIN
                 DELETE FROM recording_event_embeddings WHERE event_id = OLD.id;
             END;",
        )
        .await?;
    ensure_column(
        connection,
        "recording_events",
        "publication_fingerprint",
        "TEXT",
    )
    .await?;
    ensure_column(connection, "recording_events", "bbox_attachment_id", "TEXT").await?;
    ensure_column(
        connection,
        "recording_events",
        "attachments_json",
        "TEXT NOT NULL DEFAULT '[]'",
    )
    .await?;
    ensure_column(
        connection,
        "recording_events",
        "canonical_attachment_id",
        "TEXT",
    )
    .await?;
    let icon_key_added = ensure_column(
        connection,
        "recording_events",
        "icon_key",
        "TEXT NOT NULL DEFAULT 'event'",
    )
    .await?;
    ensure_column(connection, "recording_events", "rejected_icon_key", "TEXT").await?;
    ensure_column(connection, "recording_events", "text", "TEXT").await?;
    ensure_column(connection, "recording_events", "payload_json", "TEXT").await?;
    ensure_column(
        connection,
        "recording_events",
        "search_revision",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS recording_files_source_stream_time
                 ON recording_files(source_id, logical_stream_id, started_at_ms);
             CREATE INDEX IF NOT EXISTS recording_files_cleanup
                 ON recording_files(finalized, protected, cleanup_pending, started_at_ms);",
        )
        .await?;
    backfill_event_presentation(connection, icon_key_added).await?;
    apply_event_search_backfill(connection).await?;
    backfill_recording_coverage(connection).await?;
    initialize_operational_schema(connection).await?;
    archive::initialize(connection).await?;
    relocation::initialize(connection).await?;
    analytics::initialize(connection).await?;
    Ok(())
}

pub(super) async fn initialize_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    initialize_core_schema(connection).await?;
    migrate_embedding_provenance(connection).await?;
    Ok(())
}

async fn migrate_embedding_provenance(connection: &turso::Connection) -> anyhow::Result<()> {
    if !table_has_column(connection, "recording_event_embeddings", "model_version").await? {
        rebuild_embedding_provenance_table(connection).await?;
    }
    ensure_column(
        connection,
        "recording_event_embeddings",
        "producer_id",
        "TEXT NOT NULL DEFAULT ''",
    )
    .await?;
    ensure_column(
        connection,
        "recording_event_embeddings",
        "created_at_ms",
        "INTEGER",
    )
    .await?;
    ensure_column(
        connection,
        "recording_event_embeddings",
        "event_revision",
        "INTEGER",
    )
    .await?;
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS recording_event_embeddings_model
                 ON recording_event_embeddings(model_id, dimensions, event_id);
             CREATE INDEX IF NOT EXISTS recording_event_embeddings_space
                 ON recording_event_embeddings(model_id, model_version, dimensions, event_id);
             CREATE INDEX IF NOT EXISTS recording_event_embeddings_event_space
                 ON recording_event_embeddings(event_id, model_id, model_version, dimensions);
             CREATE INDEX IF NOT EXISTS recording_event_embeddings_event_provenance
                 ON recording_event_embeddings(event_id, producer_id, model_id);",
        )
        .await?;
    Ok(())
}

async fn rebuild_embedding_provenance_table(connection: &turso::Connection) -> anyhow::Result<()> {
    let has_event_revision =
        table_has_column(connection, "recording_event_embeddings", "event_revision").await?;
    let revision_select = if has_event_revision {
        "event_revision"
    } else {
        "NULL"
    };
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        connection
            .execute_batch(
                "CREATE TABLE recording_event_embeddings_migrated (
                     event_id TEXT NOT NULL REFERENCES recording_events(id) ON DELETE CASCADE,
                     model_id TEXT NOT NULL,
                     model_version TEXT NOT NULL DEFAULT '',
                     producer_id TEXT NOT NULL DEFAULT '',
                     created_at_ms INTEGER,
                     dimensions INTEGER NOT NULL,
                     embedding BLOB NOT NULL,
                     event_revision INTEGER,
                     PRIMARY KEY(event_id, model_id, model_version)
                 );",
            )
            .await?;
        connection
            .execute(
                format!(
                    "INSERT INTO recording_event_embeddings_migrated (
                         event_id, model_id, model_version, producer_id, created_at_ms,
                         dimensions, embedding, event_revision
                     )
                     SELECT event_id, model_id, '', '', NULL, dimensions, embedding, {revision_select}
                     FROM recording_event_embeddings"
                ),
                (),
            )
            .await?;
        connection
            .execute_batch(
                "DROP TRIGGER IF EXISTS recording_event_embeddings_invalidate_revision;
                 DROP TABLE recording_event_embeddings;
                 ALTER TABLE recording_event_embeddings_migrated
                     RENAME TO recording_event_embeddings;
                 CREATE TRIGGER IF NOT EXISTS recording_event_embeddings_invalidate_revision
                 AFTER UPDATE OF revision ON recording_events
                 WHEN NEW.revision <> OLD.revision
                 BEGIN
                     DELETE FROM recording_event_embeddings WHERE event_id = OLD.id;
                 END;",
            )
            .await?;
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn table_has_column(
    connection: &turso::Connection,
    table: &str,
    column: &str,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = rows.next().await? {
        if row.get::<String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn prepare_catalog(
    connection: &turso::Connection,
) -> anyhow::Result<(Vec<LegacyRecording>, bool)> {
    initialize_core_schema(connection).await?;
    // A failed embedding migration disables semantic queries while ordinary recording and search continue.
    let semantic_available = match migrate_embedding_provenance(connection).await {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(
                error = %error,
                "embedding provenance migration failed; semantic search is unavailable"
            );
            false
        }
    };
    let legacy = prepare_legacy_backfill(connection).await?;
    Ok((legacy, semantic_available))
}

async fn prepare_legacy_backfill(
    connection: &turso::Connection,
) -> anyhow::Result<Vec<LegacyRecording>> {
    let recordings = legacy_recordings_without_keyframes(connection).await?;
    backfill_recording_file_sizes(connection, &recordings).await?;
    Ok(recordings)
}

async fn initialize_operational_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    workflow::initialize(connection).await?;
    maintenance::jobs::initialize(connection).await?;
    locations::initialize(connection).await?;
    retention::initialize(connection).await?;
    Ok(())
}

async fn ensure_column(
    connection: &turso::Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = rows.next().await? {
        if row.get::<String>(1)? == column {
            return Ok(false);
        }
    }
    drop(rows);
    connection
        .execute(
            format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
            (),
        )
        .await?;
    Ok(true)
}

async fn backfill_event_presentation(
    connection: &turso::Connection,
    icon_key_added: bool,
) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_events
             SET attachments_json = printf(
                     '[{\"id\":\"thumbnail\",\"attachment_type\":\"thumbnail\",\"content_type\":\"image/jpeg\",\"byte_len\":null,\"ordinal\":0,\"timestamp_ms\":%lld,\"text\":null}]',
                     start_time_ms
                 ),
                 canonical_attachment_id = 'thumbnail',
                 bbox_attachment_id = CASE
                     WHEN bbox_json IS NOT NULL THEN 'thumbnail'
                     ELSE NULL
                 END
             WHERE thumbnail_filename IS NOT NULL
               AND canonical_attachment_id IS NULL
               AND attachments_json = '[]'",
            (),
        )
        .await?;
    if icon_key_added {
        connection
            .execute(
                "UPDATE recording_events
                 SET icon_key = CASE lower(trim(kind))
                     WHEN 'person' THEN 'person'
                     WHEN 'human' THEN 'person'
                     WHEN 'face' THEN 'person'
                     WHEN 'vehicle' THEN 'vehicle'
                     WHEN 'car' THEN 'vehicle'
                     WHEN 'truck' THEN 'vehicle'
                     WHEN 'animal' THEN 'animal'
                     WHEN 'pet' THEN 'animal'
                     WHEN 'package' THEN 'package'
                     WHEN 'motion' THEN 'motion'
                     WHEN 'doorbell' THEN 'doorbell'
                     WHEN 'sound' THEN 'sound'
                     WHEN 'audio' THEN 'sound'
                     WHEN 'story' THEN 'story'
                     ELSE CASE
                         WHEN lower(kind) LIKE '%outage%'
                           OR lower(kind) LIKE '%unavailable%' THEN 'alert'
                         ELSE 'event'
                     END
                 END",
                (),
            )
            .await?;
    }
    Ok(())
}

async fn apply_event_search_backfill(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let applied = connection
            .query(
                "SELECT 1 FROM catalog_schema_migrations WHERE version = 2",
                (),
            )
            .await?
            .next()
            .await?
            .is_some();
        if !applied {
            connection
                .execute(
                    "INSERT OR IGNORE INTO recording_event_search_terms (
                         event_id, field, normalized_value, display_value
                     )
                     SELECT id, 'event_type', lower(trim(kind)), kind
                     FROM recording_events",
                    (),
                )
                .await?;
            connection
                .execute(
                    "INSERT INTO catalog_schema_migrations (version, applied_at_ms)
                     VALUES (2, unixepoch('subsec') * 1000)",
                    (),
                )
                .await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

pub(super) async fn backfill_recording_coverage(
    connection: &turso::Connection,
) -> anyhow::Result<()> {
    let mut rows = connection
        .query(
            "SELECT id FROM recording_files AS r
             WHERE r.finalized = 1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_coverage_files AS c
                   WHERE c.recording_id = r.id
               )
             ORDER BY r.started_at_ms, r.id",
            (),
        )
        .await?;
    let mut recording_ids = Vec::new();
    while let Some(row) = rows.next().await? {
        recording_ids.push(row.get::<String>(0)?);
    }
    drop(rows);
    if recording_ids.is_empty() {
        return Ok(());
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        for recording_id in recording_ids {
            rebuild_recording_coverage(connection, &recording_id).await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn rebuild_recording_coverage(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<()> {
    let mut stmt_cache = StatementCache::new();
    rebuild_recording_coverage_cached(connection, &mut stmt_cache, recording_id).await
}

pub(super) async fn rebuild_recording_coverage_cached(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    recording_id: &str,
) -> anyhow::Result<()> {
    let committed_at_ms = current_unix_time_ms();
    stmt_cache
        .execute(
            connection,
            "DELETE FROM recording_coverage_ranges WHERE recording_id = ?1",
            turso::params![recording_id],
        )
        .await?;
    stmt_cache
        .execute(
            connection,
            "DELETE FROM recording_coverage_files WHERE recording_id = ?1",
            turso::params![recording_id],
        )
        .await?;
    let Some(recording) = stmt_cache
        .query_optional_row(
            connection,
            "SELECT stream_id, source_id, logical_stream_id
             FROM recording_files
             WHERE id = ?1 AND finalized = 1",
            turso::params![recording_id],
        )
        .await?
    else {
        return Ok(());
    };
    let stream_id = recording.get::<String>(0)?;
    let source_id = recording.get::<Option<String>>(1)?;
    let logical_stream_id = recording.get::<Option<String>>(2)?;

    let mut fragment_rows = stmt_cache
        .query(
            connection,
            "SELECT f.start_ms, f.start_ms + f.duration_ms, f.byte_len
             FROM recording_fragments AS f
             JOIN recording_keyframes AS k
               ON k.recording_id = f.recording_id AND k.fragment_sequence = f.sequence
             WHERE f.recording_id = ?1 AND f.random_access = 1 AND f.duration_ms > 0
             ORDER BY f.start_ms, f.sequence",
            turso::params![recording_id],
        )
        .await?;
    let mut accumulator = CoverageAccumulator::unbounded();
    let mut fragment_count = 0u64;
    let mut fragment_bytes = 0u64;
    while let Some(row) = fragment_rows.next().await? {
        accumulator.push((row.get(0)?, row.get(1)?));
        fragment_count = fragment_count.saturating_add(1);
        fragment_bytes =
            fragment_bytes.saturating_add(to_u64(row.get(2)?, "coverage fragment bytes")?);
    }
    drop(fragment_rows);
    let summary = accumulator.finish();
    stmt_cache
        .execute(
            connection,
            "INSERT INTO recording_coverage_files (
                 recording_id, stream_id, source_id, logical_stream_id,
                 fragment_count, fragment_bytes, coverage_ms, committed_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            turso::params![
                recording_id,
                stream_id,
                source_id,
                logical_stream_id,
                to_i64(fragment_count, "coverage fragment count")?,
                to_i64(fragment_bytes, "coverage fragment bytes")?,
                to_i64(summary.duration_ms, "recording coverage duration")?,
                committed_at_ms,
            ],
        )
        .await?;
    for (start_ms, end_ms) in summary.ranges {
        stmt_cache
            .execute(
                connection,
                "INSERT INTO recording_coverage_ranges (recording_id, start_ms, end_ms)
                 VALUES (?1, ?2, ?3)",
                turso::params![recording_id, start_ms, end_ms],
            )
            .await?;
    }
    Ok(())
}

async fn upsert_recording(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    recording: CatalogRecording,
) -> anyhow::Result<()> {
    stmt_cache
        .execute(
            connection,
            "INSERT INTO recording_files (
                 id, stream_id, source_id, logical_stream_id, started_at_ms,
                 ended_at_ms, path, init_offset, init_len, finalized
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                 stream_id = excluded.stream_id,
                 source_id = excluded.source_id,
                 logical_stream_id = excluded.logical_stream_id,
                 started_at_ms = excluded.started_at_ms,
                 ended_at_ms = excluded.ended_at_ms,
                 path = excluded.path,
                 init_offset = excluded.init_offset,
                 init_len = excluded.init_len,
                 finalized = excluded.finalized",
            turso::params![
                recording.id,
                recording.stream_id,
                recording.source_id,
                recording.logical_stream_id,
                recording.started_at_ms,
                recording.ended_at_ms,
                recording.path,
                to_i64(recording.init_offset, "recording init offset")?,
                to_i64(recording.init_len, "recording init length")?,
                i64::from(recording.finalized),
            ],
        )
        .await?;
    Ok(())
}

const INSERT_FRAGMENT_SQL: &str = "INSERT INTO recording_fragments (
     recording_id, sequence, start_ms, duration_ms,
     byte_offset, byte_len, random_access
 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

async fn insert_fragment(
    connection: &turso::Connection,
    fragment: CatalogFragment,
) -> anyhow::Result<()> {
    connection
        .execute(
            INSERT_FRAGMENT_SQL,
            turso::params![
                fragment.recording_id,
                to_i64(fragment.sequence, "fragment sequence")?,
                fragment.start_ms,
                to_i64(fragment.duration_ms, "fragment duration")?,
                to_i64(fragment.byte_offset, "fragment byte offset")?,
                to_i64(fragment.byte_len, "fragment byte length")?,
                i64::from(fragment.random_access),
            ],
        )
        .await?;
    Ok(())
}

async fn insert_fragment_cached(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    fragment: CatalogFragment,
) -> anyhow::Result<()> {
    stmt_cache
        .execute(
            connection,
            INSERT_FRAGMENT_SQL,
            turso::params![
                fragment.recording_id,
                to_i64(fragment.sequence, "fragment sequence")?,
                fragment.start_ms,
                to_i64(fragment.duration_ms, "fragment duration")?,
                to_i64(fragment.byte_offset, "fragment byte offset")?,
                to_i64(fragment.byte_len, "fragment byte length")?,
                i64::from(fragment.random_access),
            ],
        )
        .await?;
    Ok(())
}

async fn insert_fragment_and_record(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    fragment: CatalogFragment,
) -> anyhow::Result<(Option<String>, bool)> {
    let recording_id = fragment.recording_id.clone();
    insert_fragment_cached(connection, stmt_cache, fragment).await?;
    let row = stmt_cache
        .query_optional_row(
            connection,
            "SELECT stream_id, finalized FROM recording_files WHERE id = ?1",
            [recording_id.as_str()],
        )
        .await?;
    let meta = match row {
        Some(row) => (Some(row.get::<String>(0)?), row.get::<i64>(1)? != 0),
        None => (None, false),
    };
    Ok(meta)
}

async fn refresh_finalized_recording_cache(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    read_cache: &CatalogReadCache,
    recording_id: &str,
) {
    let Ok(row) = stmt_cache
        .query_optional_row(
            connection,
            "SELECT stream_id, started_at_ms, ended_at_ms FROM recording_files WHERE id = ?1",
            [recording_id],
        )
        .await
    else {
        read_cache.invalidate_all();
        return;
    };
    match row {
        Some(row) => {
            if let (Ok(stream_id), Ok(started_at_ms), Ok(ended_at_ms)) = (
                row.get::<String>(0),
                row.get::<i64>(1),
                row.get::<Option<i64>>(2),
            ) {
                read_cache.on_finalize_recording(
                    &stream_id,
                    recording_id,
                    started_at_ms,
                    ended_at_ms,
                );
                return;
            }
            read_cache.invalidate_all();
        }
        None => read_cache.invalidate_all(),
    }
}

async fn insert_fragment_with_keyframe(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    fragment: CatalogFragment,
    keyframe: CatalogKeyframe,
) -> anyhow::Result<(Option<String>, bool)> {
    insert_fragments_with_keyframes(connection, stmt_cache, vec![(fragment, keyframe)]).await
}

async fn insert_fragments_with_keyframes(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    items: Vec<(CatalogFragment, CatalogKeyframe)>,
) -> anyhow::Result<(Option<String>, bool)> {
    let Some((first, _)) = items.first() else {
        return Ok((None, false));
    };
    let recording_id = first.recording_id.clone();
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = insert_batch_items(connection, stmt_cache, &recording_id, items).await;
    match result {
        Ok(meta) => {
            connection.execute_batch("COMMIT").await?;
            Ok(meta)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn insert_batch_items(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    recording_id: &str,
    items: Vec<(CatalogFragment, CatalogKeyframe)>,
) -> anyhow::Result<(Option<String>, bool)> {
    for (fragment, keyframe) in &items {
        anyhow::ensure!(
            fragment.recording_id == recording_id && keyframe.recording_id == recording_id,
            "fragment batch contains mismatched recording id"
        );
    }
    let row = stmt_cache
        .query_optional_row(
            connection,
            "SELECT stream_id, source_id, logical_stream_id, finalized FROM recording_files WHERE id = ?1",
            turso::params![recording_id],
        )
        .await?;
    let (stream_id, event_identity, finalized) = match row {
        Some(row) => {
            let stream_id = row.get::<String>(0)?;
            let source_id = row.get::<Option<String>>(1)?;
            let logical_stream_id = row.get::<Option<String>>(2)?;
            let finalized = row.get::<i64>(3)? != 0;
            (Some(stream_id), source_id.zip(logical_stream_id), finalized)
        }
        None => (None, None, false),
    };
    let mut windows = Vec::with_capacity(items.len());
    for (fragment, keyframe) in items {
        let sequence = fragment.sequence;
        let start_ms = fragment.start_ms;
        let duration_ms = to_i64(fragment.duration_ms, "fragment duration")?;
        insert_fragment_cached(connection, stmt_cache, fragment).await?;
        stmt_cache
            .execute(
                connection,
                "INSERT INTO recording_keyframes (
                     recording_id, fragment_sequence, byte_offset, byte_len
                 ) VALUES (?1, ?2, ?3, ?4)",
                turso::params![
                    keyframe.recording_id.clone(),
                    to_i64(keyframe.fragment_sequence, "keyframe fragment sequence")?,
                    to_i64(keyframe.byte_offset, "keyframe byte offset")?,
                    to_i64(keyframe.byte_len, "keyframe byte length")?,
                ],
            )
            .await?;
        if event_identity.is_some() && duration_ms > 0 {
            windows.push((sequence, start_ms, start_ms.saturating_add(duration_ms)));
        }
    }
    if let Some((source_id, stream_id)) = &event_identity
        && !windows.is_empty()
    {
        reconcile_events_batch(
            connection,
            stmt_cache,
            source_id,
            stream_id,
            recording_id,
            &windows,
        )
        .await?;
    }
    if finalized {
        rebuild_recording_coverage_cached(connection, stmt_cache, recording_id).await?;
        bump_catalog_revision_cached(connection, stmt_cache).await?;
    }
    Ok((stream_id, finalized))
}

async fn reconcile_events_batch(
    connection: &turso::Connection,
    stmt_cache: &mut StatementCache,
    source_id: &str,
    stream_id: &str,
    recording_id: &str,
    windows: &[(u64, i64, i64)],
) -> anyhow::Result<()> {
    let Some(min_start) = windows.iter().map(|(_, start, _)| *start).min() else {
        return Ok(());
    };
    let max_end = windows
        .iter()
        .map(|(_, _, end)| *end)
        .max()
        .unwrap_or(min_start);
    let mut events = stmt_cache
        .query(
            connection,
            "SELECT id, start_time_ms
             FROM recording_events
             WHERE camera_id = ?1
               AND (stream IS NULL OR stream = ?2)
               AND start_time_ms >= ?3
               AND start_time_ms < ?4",
            turso::params![source_id, stream_id, min_start, max_end],
        )
        .await?;
    let mut matches = Vec::new();
    while let Some(event) = events.next().await? {
        let event_start_ms = event.get::<i64>(1)?;
        // Search reversed windows so overlapping fragments preserve last-write wins.
        if let Some((sequence, _, _)) = windows
            .iter()
            .rev()
            .find(|(_, start, end)| event_start_ms >= *start && event_start_ms < *end)
        {
            matches.push((
                event.get::<String>(0)?,
                to_i64(*sequence, "fragment sequence")?,
            ));
        }
    }
    drop(events);
    for (event_id, fragment_sequence) in matches {
        stmt_cache
            .execute(
                connection,
                "INSERT INTO recording_event_keyframes (
                     event_id, stream_id, recording_id, fragment_sequence
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(event_id, stream_id) DO UPDATE SET
                     recording_id = excluded.recording_id,
                     fragment_sequence = excluded.fragment_sequence",
                turso::params![event_id, stream_id, recording_id, fragment_sequence],
            )
            .await?;
    }
    Ok(())
}

async fn update_recording_path(
    connection: &turso::Connection,
    recording_id: &str,
    path: &str,
    finalized: bool,
) -> anyhow::Result<()> {
    let metadata = if finalized {
        std::fs::metadata(path).ok()
    } else {
        None
    };
    let file_bytes = metadata.as_ref().map_or(0, std::fs::Metadata::len);
    let file_identity = metadata
        .as_ref()
        .and_then(|metadata| recording_file_identity(Path::new(path), metadata));
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let changed = connection
            .execute(
            "UPDATE recording_files
             SET path = ?1,
                 finalized = ?2,
                 finalized_at_ms = CASE
                     WHEN ?2 = 1 THEN COALESCE(
                         finalized_at_ms,
                         CAST(unixepoch('subsec') * 1000 AS INTEGER)
                     )
                     ELSE NULL
                 END,
                 ended_at_ms = CASE
                     WHEN ?2 = 1 THEN COALESCE(
                         (SELECT MAX(start_ms + duration_ms)
                          FROM recording_fragments
                          WHERE recording_id = ?5),
                         ended_at_ms
                     )
                     ELSE ended_at_ms
                 END,
                 file_bytes = ?3,
                 file_identity = ?4
                         WHERE id = ?5
                             AND (
                                     path != ?1 OR finalized != ?2 OR file_bytes != ?3
                                     OR file_identity IS NOT ?4
                                     OR (?2 = 1 AND (finalized_at_ms IS NULL OR ended_at_ms IS NULL))
                             )",
            turso::params![
                path,
                i64::from(finalized),
                to_i64(file_bytes, "recording file bytes")?,
                file_identity,
                recording_id,
            ],
        )
        .await?;
        if finalized {
            if changed > 0 {
                rebuild_recording_coverage(connection, recording_id).await?;
            }
        } else {
            connection
                .execute(
                    "DELETE FROM recording_coverage_ranges WHERE recording_id = ?1",
                    turso::params![recording_id],
                )
                .await?;
            connection
                .execute(
                    "DELETE FROM recording_coverage_files WHERE recording_id = ?1",
                    turso::params![recording_id],
                )
                .await?;
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn fragments_in_range(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<CatalogFragment>> {
    let mut rows = connection
        .query(
            "SELECT f.recording_id, f.sequence, f.start_ms, f.duration_ms,
                    f.byte_offset, f.byte_len, f.random_access
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             WHERE r.stream_id = ?1
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND f.start_ms < ?3
               AND f.start_ms + f.duration_ms > ?2
             ORDER BY f.start_ms, f.sequence",
            turso::params![stream_id, start_ms, end_ms],
        )
        .await?;
    let mut fragments = Vec::new();
    while let Some(row) = rows.next().await? {
        fragments.push(CatalogFragment {
            recording_id: row.get(0)?,
            sequence: to_u64(row.get(1)?, "fragment sequence")?,
            start_ms: row.get(2)?,
            duration_ms: to_u64(row.get(3)?, "fragment duration")?,
            byte_offset: to_u64(row.get(4)?, "fragment byte offset")?,
            byte_len: to_u64(row.get(5)?, "fragment byte length")?,
            random_access: row.get::<i64>(6)? != 0,
        });
    }
    Ok(fragments)
}

pub(super) async fn media_fragments_in_range(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<CatalogMediaFragment>> {
    media_fragments_in_range_with_limit(connection, stream_id, start_ms, end_ms, None).await
}

#[derive(Debug)]
pub(crate) struct FragmentWindowLimit;

impl std::fmt::Display for FragmentWindowLimit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("recording fragment window exceeds bounded correction limit")
    }
}

impl std::error::Error for FragmentWindowLimit {}

const MAX_FRAME_STEP_OVERLAPPING_FRAGMENTS: usize = 32;
const FRAGMENT_MEDIA_COLUMNS: &str =
    "SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                    f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id";

fn catalog_media_fragment_from_row(row: &turso::Row) -> anyhow::Result<CatalogMediaFragment> {
    Ok(CatalogMediaFragment {
        recording_id: row.get(0)?,
        recording_started_at_ms: row.get(1)?,
        path: row.get(2)?,
        init_offset: to_u64(row.get(3)?, "initialization offset")?,
        init_len: to_u64(row.get(4)?, "initialization length")?,
        sequence: to_u64(row.get(5)?, "fragment sequence")?,
        start_ms: row.get(6)?,
        duration_ms: to_u64(row.get(7)?, "fragment duration")?,
        byte_offset: to_u64(row.get(8)?, "fragment byte offset")?,
        byte_len: to_u64(row.get(9)?, "fragment byte length")?,
        archive: None,
    })
}

async fn populate_fragment_archives(
    connection: &turso::Connection,
    fragments: &mut [CatalogMediaFragment],
) -> anyhow::Result<()> {
    let mut archives: BTreeMap<String, Option<archive_playback::ArchiveRead>> = BTreeMap::new();
    for fragment in fragments {
        let archive = if let Some(cached) = archives.get(&fragment.recording_id) {
            cached.clone()
        } else {
            let archive = archive_playback::read(connection, &fragment.recording_id).await?;
            archives.insert(fragment.recording_id.clone(), archive.clone());
            archive
        };
        fragment.archive = archive;
    }
    Ok(())
}

async fn query_media_fragments(
    connection: &turso::Connection,
    sql: &str,
    params: impl turso::IntoParams,
) -> anyhow::Result<Vec<CatalogMediaFragment>> {
    let mut rows = connection.query(sql, params).await?;
    let mut fragments = Vec::new();
    while let Some(row) = rows.next().await? {
        fragments.push(catalog_media_fragment_from_row(&row)?);
    }
    Ok(fragments)
}

/// Fetches the bounded fragment neighborhood around `anchor_ms` for exact frame stepping
/// so dense GOPs across the full span do not trip the range-level 32-fragment ceiling.
pub(super) async fn frame_step_fragments_in_window(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    anchor_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<CatalogMediaFragment>> {
    let covering_limit = i64::try_from(MAX_FRAME_STEP_OVERLAPPING_FRAGMENTS + 1)?;
    let covering_sql = format!(
        "{FRAGMENT_MEDIA_COLUMNS}
         WHERE r.stream_id = ?1
           AND r.started_at_ms <= ?2
           AND COALESCE(r.ended_at_ms, ?3) > ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2
           AND f.start_ms + f.duration_ms > ?2
         ORDER BY f.start_ms, f.sequence LIMIT ?4"
    );
    let covering = query_media_fragments(
        connection,
        &covering_sql,
        (stream_id, anchor_ms, end_ms, covering_limit),
    )
    .await?;
    if covering.len() > MAX_FRAME_STEP_OVERLAPPING_FRAGMENTS {
        return Err(FragmentWindowLimit.into());
    }

    let previous_sql = format!(
        "{FRAGMENT_MEDIA_COLUMNS}
         WHERE r.stream_id = ?1
           AND r.started_at_ms <= ?2
           AND COALESCE(r.ended_at_ms, ?3) > ?4
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2
           AND f.start_ms + f.duration_ms <= ?2
           AND f.start_ms + f.duration_ms > ?4
         ORDER BY f.start_ms + f.duration_ms DESC, f.start_ms DESC, f.sequence DESC LIMIT 1"
    );
    let mut fragments = query_media_fragments(
        connection,
        &previous_sql,
        (stream_id, anchor_ms, end_ms, start_ms),
    )
    .await?;
    fragments.extend(covering);

    let next_sql = format!(
        "{FRAGMENT_MEDIA_COLUMNS}
         WHERE r.stream_id = ?1
           AND r.started_at_ms < ?3
           AND COALESCE(r.ended_at_ms, ?3) > ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms > ?2
           AND f.start_ms < ?3
         ORDER BY f.start_ms ASC, f.sequence ASC LIMIT 1"
    );
    fragments.extend(
        query_media_fragments(connection, &next_sql, (stream_id, anchor_ms, end_ms)).await?,
    );
    populate_fragment_archives(connection, &mut fragments).await?;
    Ok(fragments)
}

pub(super) async fn media_fragments_in_range_with_limit(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
    maximum: Option<u32>,
) -> anyhow::Result<Vec<CatalogMediaFragment>> {
    anyhow::ensure!(
        maximum.is_none_or(|maximum| (1..=32).contains(&maximum)),
        "invalid bounded fragment limit"
    );
    let row_limit = maximum.map_or(-1, |maximum| i64::from(maximum) + 1);
    let sql = format!(
        "{FRAGMENT_MEDIA_COLUMNS}
         WHERE r.stream_id = ?1
           AND r.started_at_ms < ?3
           AND COALESCE(r.ended_at_ms, ?3) > ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms < ?3
           AND f.start_ms + f.duration_ms > ?2
         ORDER BY f.start_ms, f.sequence LIMIT ?4"
    );
    let mut rows = connection
        .query(&sql, (stream_id, start_ms, end_ms, row_limit))
        .await?;
    let mut fragments = Vec::new();
    while let Some(row) = rows.next().await? {
        fragments.push(catalog_media_fragment_from_row(&row)?);
        if maximum.is_some_and(|maximum| fragments.len() > maximum as usize) {
            return Err(FragmentWindowLimit.into());
        }
    }
    drop(rows);
    populate_fragment_archives(connection, &mut fragments).await?;
    Ok(fragments)
}

#[derive(Clone)]
struct TimelapseRecordingRow {
    id: String,
    started_at_ms: i64,
    ended_at_ms: Option<i64>,
    path: String,
    init_offset: u64,
    init_len: u64,
    finalized: bool,
}

async fn load_timelapse_recordings(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    search_end_ms: i64,
) -> anyhow::Result<Vec<TimelapseRecordingRow>> {
    let mut rows = connection
        .query(
            "SELECT r.id, r.started_at_ms, r.ended_at_ms, r.path, r.init_offset, r.init_len,
                    r.finalized
             FROM recording_files AS r
             WHERE r.stream_id = ?1
               AND r.started_at_ms <= ?3
               AND COALESCE(r.ended_at_ms, ?3) >= ?2
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY r.started_at_ms, r.id",
            (stream_id, start_ms, search_end_ms),
        )
        .await?;
    let mut recordings = Vec::new();
    while let Some(row) = rows.next().await? {
        recordings.push(TimelapseRecordingRow {
            id: row.get(0)?,
            started_at_ms: row.get(1)?,
            ended_at_ms: row.get(2)?,
            path: row.get(3)?,
            init_offset: to_u64(row.get(4)?, "initialization offset")?,
            init_len: to_u64(row.get(5)?, "initialization length")?,
            finalized: row.get::<i64>(6)? != 0,
        });
    }
    Ok(recordings)
}

async fn load_timelapse_retained_ranges(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    let mut rows = connection
        .query(
            "SELECT start_ms, end_ms
             FROM recording_deletions
             WHERE stream_id = ?1 AND start_ms < ?3 AND end_ms > ?2
             ORDER BY start_ms
             LIMIT 4096",
            (stream_id, start_ms, end_ms),
        )
        .await?;
    let mut ranges = Vec::new();
    while let Some(row) = rows.next().await? {
        let start: i64 = row.get(0)?;
        let end: i64 = row.get(1)?;
        if end > start {
            ranges.push((start, end));
        }
    }
    Ok(ranges)
}

async fn find_fragment_for_recording(
    connection: &turso::Connection,
    recording: &TimelapseRecordingRow,
    target_ms: i64,
    window_end_ms: i64,
    archives: &mut BTreeMap<String, Option<archive_playback::ArchiveRead>>,
) -> anyhow::Result<Option<CatalogTimelapseFragment>> {
    // Use two bounded index seeks instead of scanning all earlier fragments in the recording.
    let mut chosen = seek_fragment_row(
        connection,
        "SELECT f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_fragments AS f
         WHERE f.recording_id = ?1 AND f.start_ms <= ?2
         ORDER BY f.start_ms DESC, f.sequence DESC
         LIMIT 1",
        (recording.id.as_str(), target_ms),
    )
    .await?
    .filter(|row| {
        row.start_ms
            .saturating_add(i64::try_from(row.duration_ms).unwrap_or(i64::MAX))
            > target_ms
    });
    if chosen.is_none() {
        chosen = seek_fragment_row(
            connection,
            "SELECT f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
             FROM recording_fragments AS f
             WHERE f.recording_id = ?1 AND f.start_ms > ?2 AND f.start_ms <= ?3
             ORDER BY f.start_ms ASC, f.sequence ASC
             LIMIT 1",
            (recording.id.as_str(), target_ms, window_end_ms),
        )
        .await?;
    }
    let Some(row) = chosen else {
        return Ok(None);
    };
    let archive = if let Some(cached) = archives.get(&recording.id) {
        cached.clone()
    } else {
        let archive = archive_playback::read(connection, &recording.id).await?;
        archives.insert(recording.id.clone(), archive.clone());
        archive
    };
    Ok(Some(CatalogTimelapseFragment {
        fragment: CatalogMediaFragment {
            recording_id: recording.id.clone(),
            recording_started_at_ms: recording.started_at_ms,
            path: recording.path.clone(),
            init_offset: recording.init_offset,
            init_len: recording.init_len,
            sequence: row.sequence,
            start_ms: row.start_ms,
            duration_ms: row.duration_ms,
            byte_offset: row.byte_offset,
            byte_len: row.byte_len,
            archive,
        },
        finalized: recording.finalized,
    }))
}

struct SeekFragmentRow {
    sequence: u64,
    start_ms: i64,
    duration_ms: u64,
    byte_offset: u64,
    byte_len: u64,
}

async fn seek_fragment_row(
    connection: &turso::Connection,
    sql: &str,
    params: impl turso::IntoParams,
) -> anyhow::Result<Option<SeekFragmentRow>> {
    let mut rows = connection.query(sql, params).await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some(SeekFragmentRow {
        sequence: to_u64(row.get(0)?, "fragment sequence")?,
        start_ms: row.get(1)?,
        duration_ms: to_u64(row.get(2)?, "fragment duration")?,
        byte_offset: to_u64(row.get(3)?, "fragment byte offset")?,
        byte_len: to_u64(row.get(4)?, "fragment byte length")?,
    }))
}

async fn find_candidate_for_target(
    connection: &turso::Connection,
    recordings: &[TimelapseRecordingRow],
    target_ms: i64,
    window_end_ms: i64,
    archives: &mut BTreeMap<String, Option<archive_playback::ArchiveRead>>,
) -> anyhow::Result<Option<CatalogTimelapseFragment>> {
    let first_after = recordings.partition_point(|rec| rec.started_at_ms <= window_end_ms);
    let mut start_idx = first_after;
    while start_idx > 0 {
        let rec = &recordings[start_idx - 1];
        if rec.ended_at_ms.is_some_and(|ended| ended <= target_ms) {
            break;
        }
        start_idx -= 1;
    }
    let mut chosen: Option<CatalogTimelapseFragment> = None;
    for rec in &recordings[start_idx..first_after] {
        if rec.ended_at_ms.is_some_and(|ended| ended <= target_ms) {
            continue;
        }
        if let Some(found) =
            find_fragment_for_recording(connection, rec, target_ms, window_end_ms, archives).await?
        {
            let replace = chosen.as_ref().is_none_or(|current| {
                (found.fragment.start_ms, found.fragment.sequence)
                    < (current.fragment.start_ms, current.fragment.sequence)
            });
            if replace {
                chosen = Some(found);
            }
        }
    }
    Ok(chosen)
}

async fn timelapse_lookup_candidates(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
    targets_ms: &[i64],
    tolerance_ms: i64,
) -> anyhow::Result<CatalogTimelapseLookup> {
    let mut rev_rows = connection
        .query(
            "SELECT revision FROM recording_catalog_state WHERE id = 1",
            (),
        )
        .await?;
    let catalog_revision = match rev_rows.next().await? {
        Some(row) => to_u64(row.get(0)?, "catalog revision")?,
        None => 0,
    };
    drop(rev_rows);
    let search_end_ms = end_ms.saturating_add(tolerance_ms);
    let recordings =
        load_timelapse_recordings(connection, stream_id, start_ms, search_end_ms).await?;
    let retained_ranges =
        load_timelapse_retained_ranges(connection, stream_id, start_ms, end_ms).await?;
    let mut archives = BTreeMap::new();
    let mut candidates = Vec::with_capacity(targets_ms.len());
    let mut last_found: Option<CatalogTimelapseFragment> = None;
    for &target_ms in targets_ms {
        let window_end_ms = target_ms.saturating_add(tolerance_ms);
        if let Some(prev) = last_found.as_ref() {
            let prev_end = prev
                .fragment
                .start_ms
                .saturating_add(i64::try_from(prev.fragment.duration_ms).unwrap_or(i64::MAX));
            if prev.fragment.start_ms <= target_ms && prev_end > target_ms {
                candidates.push(Some(prev.clone()));
                continue;
            }
        }
        let chosen = find_candidate_for_target(
            connection,
            &recordings,
            target_ms,
            window_end_ms,
            &mut archives,
        )
        .await?;
        if chosen.is_some() {
            last_found.clone_from(&chosen);
        }
        candidates.push(chosen);
    }
    Ok(CatalogTimelapseLookup {
        catalog_revision,
        candidates,
        retained_ranges,
    })
}

async fn availability_ranges_in_range(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
    bucket_ms: u64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    let bucket_ms = to_i64(bucket_ms, "availability bucket")?;
    let sql = if bucket_ms >= 86_400_000 {
        "SELECT bucket_start, MAX(bucket_end)
         FROM (
             SELECT MAX(?2, (r.started_at_ms / ?4) * ?4) AS bucket_start,
                    MIN(?3, ((COALESCE(r.ended_at_ms, ?3) + ?4 - 1) / ?4) * ?4)
                        AS bucket_end
             FROM recording_files AS r
             WHERE r.stream_id = ?1
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
         )
         GROUP BY bucket_start
         ORDER BY bucket_start"
    } else {
        "SELECT bucket_start, MAX(bucket_end)
         FROM (
             SELECT MAX(?2, (f.start_ms / ?4) * ?4) AS bucket_start,
                    MIN(?3, ((f.start_ms + f.duration_ms + ?4 - 1) / ?4) * ?4)
                        AS bucket_end
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             WHERE r.stream_id = ?1
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND f.start_ms < ?3
               AND f.start_ms + f.duration_ms > ?2
         )
         GROUP BY bucket_start
         ORDER BY bucket_start"
    };
    let mut rows = connection
        .query(sql, (stream_id, start_ms, end_ms, bucket_ms))
        .await?;
    let mut ranges = Vec::new();
    while let Some(row) = rows.next().await? {
        ranges.push((row.get(0)?, row.get(1)?));
    }
    Ok(ranges)
}

async fn warm_read_cache(connection: &turso::Connection, cache: &CatalogReadCache) {
    let timeline_epoch = cache.timeline_epoch();
    if let Ok(Some(streams)) = load_all_stream_timelines(connection).await {
        cache.store_warm_timelines(timeline_epoch, streams);
    }
    let stats_gen = cache.stats_generation();
    if let Ok(stats) = catalog_stats(connection).await {
        cache.store_stats(stats_gen, stats);
    }
    let op_gen = cache.operational_events_generation();
    if let Ok(events) = open_operational_events(connection).await {
        cache.store_open_operational_events(op_gen, events);
    }
}

async fn timeline_ranges_with_cache(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    if let Some(cached) = cache.timeline_ranges(stream_id, start_ms, end_ms) {
        return Ok(cached);
    }
    if cache.can_cache_stream(stream_id)
        && let Some(timeline) = load_and_store_stream_timeline(connection, cache, stream_id).await?
    {
        return Ok(read_cache::slice_ranges(&timeline.ranges, start_ms, end_ms));
    }
    query_ranged_timeline_fallback(connection, stream_id, start_ms, end_ms).await
}

async fn day_availability_with_cache(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    if let Some(cached) = cache.day_availability_ranges(stream_id, start_ms, end_ms) {
        return Ok(cached);
    }
    if cache.can_cache_stream(stream_id)
        && let Some(timeline) = load_and_store_stream_timeline(connection, cache, stream_id).await?
    {
        return Ok(read_cache::compute_day_buckets(
            &timeline.finalized_day_buckets,
            &timeline.open_file_spans,
            start_ms,
            end_ms,
        ));
    }
    availability_ranges_in_range(
        connection,
        stream_id,
        start_ms,
        end_ms,
        u64::try_from(DAY_MS).unwrap_or(86_400_000),
    )
    .await
}

async fn load_and_store_stream_timeline(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
) -> anyhow::Result<Option<read_cache::CachedStreamTimeline>> {
    let epoch_before = cache.timeline_epoch();
    let Some(timeline) = load_stream_timeline(connection, stream_id).await? else {
        return Ok(None);
    };
    cache.store_stream_timeline(epoch_before, stream_id.to_owned(), timeline.clone());
    Ok(Some(timeline))
}

async fn load_all_stream_timelines(
    connection: &turso::Connection,
) -> anyhow::Result<Option<std::collections::HashMap<String, read_cache::CachedStreamTimeline>>> {
    let mut streams = std::collections::HashMap::new();
    let mut oversized = std::collections::HashSet::new();
    if !load_all_coverage_ranges(connection, &mut streams, &mut oversized).await? {
        return Ok(None);
    }
    if !load_all_pending_fragments(connection, &mut streams, &mut oversized).await? {
        return Ok(None);
    }
    if !load_all_file_spans(connection, &mut streams, &mut oversized).await? {
        return Ok(None);
    }
    for entry in streams.values_mut() {
        entry.day_buckets_ready = true;
    }
    Ok(Some(streams))
}

async fn load_all_coverage_ranges(
    connection: &turso::Connection,
    streams: &mut std::collections::HashMap<String, read_cache::CachedStreamTimeline>,
    oversized: &mut std::collections::HashSet<String>,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT r.stream_id, c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_files AS r ON r.id = c.recording_id
             WHERE r.finalized = 1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY r.stream_id, c.start_ms, c.end_ms",
            (),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let stream_id: String = row.get(0)?;
        if !read_cache::record_warm_range(streams, oversized, stream_id, row.get(1)?, row.get(2)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn load_all_pending_fragments(
    connection: &turso::Connection,
    streams: &mut std::collections::HashMap<String, read_cache::CachedStreamTimeline>,
    oversized: &mut std::collections::HashSet<String>,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT r.stream_id, f.start_ms, f.start_ms + f.duration_ms
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
             WHERE (r.finalized = 0 OR cf.recording_id IS NULL OR cf.fragment_count = 0)
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY r.stream_id, f.start_ms, f.sequence",
            (),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let stream_id: String = row.get(0)?;
        if !read_cache::record_warm_range(streams, oversized, stream_id, row.get(1)?, row.get(2)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn load_all_file_spans(
    connection: &turso::Connection,
    streams: &mut std::collections::HashMap<String, read_cache::CachedStreamTimeline>,
    oversized: &mut std::collections::HashSet<String>,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT r.stream_id, r.id, r.finalized, r.started_at_ms, r.ended_at_ms
             FROM recording_files AS r
             WHERE NOT EXISTS (
                 SELECT 1 FROM recording_maintenance_claims
                 WHERE recording_id = r.id AND active = 1
             )",
            (),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let stream_id: String = row.get(0)?;
        if oversized.contains(&stream_id) {
            continue;
        }
        if !streams.contains_key(&stream_id) && streams.len() >= read_cache::READ_CACHE_MAX_STREAMS
        {
            return Ok(false);
        }
        let entry = streams.entry(stream_id.clone()).or_default();
        read_cache::record_file_span(
            entry,
            row.get(1)?,
            row.get::<i64>(2)? != 0,
            row.get(3)?,
            row.get(4)?,
        );
        if !read_cache::stream_within_bounds(entry) {
            streams.remove(&stream_id);
            oversized.insert(stream_id);
        }
    }
    Ok(true)
}

async fn load_stream_timeline(
    connection: &turso::Connection,
    stream_id: &str,
) -> anyhow::Result<Option<read_cache::CachedStreamTimeline>> {
    let mut entry = read_cache::CachedStreamTimeline::default();
    if !load_stream_coverage_ranges(connection, stream_id, &mut entry.ranges).await? {
        return Ok(None);
    }
    if !load_stream_pending_fragments(connection, stream_id, &mut entry.ranges).await? {
        return Ok(None);
    }
    if !load_stream_file_spans(connection, stream_id, &mut entry).await? {
        return Ok(None);
    }
    entry.day_buckets_ready = true;
    Ok(Some(entry))
}

async fn load_stream_coverage_ranges(
    connection: &turso::Connection,
    stream_id: &str,
    ranges: &mut Vec<(i64, i64)>,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_files AS r ON r.id = c.recording_id
             WHERE r.stream_id = ?1
               AND r.finalized = 1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY c.start_ms, c.end_ms",
            [stream_id],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        read_cache::insert_coalesced_range(ranges, row.get(0)?, row.get(1)?);
        if ranges.len() > read_cache::READ_CACHE_MAX_RANGES_PER_STREAM {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn load_stream_pending_fragments(
    connection: &turso::Connection,
    stream_id: &str,
    ranges: &mut Vec<(i64, i64)>,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT f.start_ms, f.start_ms + f.duration_ms
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
             WHERE r.stream_id = ?1
               AND (r.finalized = 0 OR cf.recording_id IS NULL OR cf.fragment_count = 0)
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY f.start_ms, f.sequence",
            [stream_id],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        read_cache::insert_coalesced_range(ranges, row.get(0)?, row.get(1)?);
        if ranges.len() > read_cache::READ_CACHE_MAX_RANGES_PER_STREAM {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn load_stream_file_spans(
    connection: &turso::Connection,
    stream_id: &str,
    entry: &mut read_cache::CachedStreamTimeline,
) -> anyhow::Result<bool> {
    let mut rows = connection
        .query(
            "SELECT r.id, r.finalized, r.started_at_ms, r.ended_at_ms
             FROM recording_files AS r
             WHERE r.stream_id = ?1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )",
            [stream_id],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        read_cache::record_file_span(
            entry,
            row.get(0)?,
            row.get::<i64>(1)? != 0,
            row.get(2)?,
            row.get(3)?,
        );
        if !read_cache::stream_within_bounds(entry) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn query_ranged_timeline_fallback(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    let mut ranges = Vec::new();
    let mut coverage_rows = connection
        .query(
            "SELECT c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_files AS r ON r.id = c.recording_id
             WHERE r.stream_id = ?1
               AND r.finalized = 1
               AND c.start_ms < ?3
               AND c.end_ms > ?2
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY c.start_ms, c.end_ms",
            (stream_id, start_ms, end_ms),
        )
        .await?;
    while let Some(row) = coverage_rows.next().await? {
        let clamped_start = row.get::<i64>(0)?.max(start_ms);
        let clamped_end = row.get::<i64>(1)?.min(end_ms);
        read_cache::insert_coalesced_range(&mut ranges, clamped_start, clamped_end);
    }
    drop(coverage_rows);

    let mut pending_rows = connection
        .query(
            "SELECT f.start_ms, f.start_ms + f.duration_ms
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
             WHERE r.stream_id = ?1
               AND (r.finalized = 0 OR cf.recording_id IS NULL OR cf.fragment_count = 0)
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND f.start_ms < ?3
               AND f.start_ms + f.duration_ms > ?2
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY f.start_ms, f.sequence",
            (stream_id, start_ms, end_ms),
        )
        .await?;
    while let Some(row) = pending_rows.next().await? {
        let clamped_start = row.get::<i64>(0)?.max(start_ms);
        let clamped_end = row.get::<i64>(1)?.min(end_ms);
        read_cache::insert_coalesced_range(&mut ranges, clamped_start, clamped_end);
    }
    Ok(ranges)
}

pub(super) async fn catalog_coverage(
    connection: &turso::Connection,
    window: std::ops::Range<i64>,
) -> anyhow::Result<CatalogCoverageSnapshot> {
    connection.execute_batch("BEGIN").await?;
    let result = catalog_coverage_in_transaction(connection, window).await;
    match result {
        Ok(snapshot) => {
            connection.execute_batch("COMMIT").await?;
            Ok(snapshot)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn catalog_coverage_in_transaction(
    connection: &turso::Connection,
    window: std::ops::Range<i64>,
) -> anyhow::Result<CatalogCoverageSnapshot> {
    let mut state_rows = connection
        .query(
            "SELECT revision, updated_at_ms FROM recording_catalog_state WHERE id = 1",
            (),
        )
        .await?;
    let state = state_rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("recording catalog state is unavailable"))?;
    let revision = to_u64(state.get(0)?, "recording catalog revision")?;
    let updated_at_ms = state.get(1)?;
    drop(state_rows);

    let mut streams = BTreeMap::<String, CatalogStreamCoverage>::new();
    let mut file_rows = connection
        .query(
            "WITH finalized AS (
                 SELECT id, COALESCE(file_identity, 'path:' || path) AS attribution_key,
                        file_bytes
                 FROM recording_files
                 WHERE finalized = 1
             ), ownership AS (
                 SELECT attribution_key, MAX(file_bytes) AS physical_bytes,
                        COUNT(*) AS owners, MIN(id) AS remainder_owner
                 FROM finalized
                 GROUP BY attribution_key
             ), allocated AS (
                 SELECT f.id,
                        o.physical_bytes / o.owners
                        + CASE WHEN f.id = o.remainder_owner
                            THEN o.physical_bytes % o.owners ELSE 0 END AS attributed_bytes
                 FROM finalized AS f
                 JOIN ownership AS o ON o.attribution_key = f.attribution_key
             )
             SELECT r.stream_id, MAX(r.source_id), MAX(r.logical_stream_id),
                    SUM(CASE WHEN r.finalized = 1 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN r.finalized = 0 THEN 1 ELSE 0 END),
                    COALESCE(SUM(a.attributed_bytes), 0),
                    MAX(CASE WHEN r.finalized = 1
                        THEN COALESCE(r.finalized_at_ms, r.ended_at_ms, r.started_at_ms) END)
             FROM recording_files AS r
             LEFT JOIN allocated AS a ON a.id = r.id
             GROUP BY r.stream_id
             ORDER BY r.stream_id",
            (),
        )
        .await?;
    while let Some(row) = file_rows.next().await? {
        let stream_id = row.get::<String>(0)?;
        streams.insert(
            stream_id.clone(),
            CatalogStreamCoverage {
                stream_id,
                source_id: row.get(1)?,
                logical_stream_id: row.get(2)?,
                finalized_files: to_u64(row.get(3)?, "finalized recording count")?,
                active_files: to_u64(row.get(4)?, "active recording count")?,
                recording_bytes: to_u64(row.get(5)?, "recording bytes")?,
                playable_fragments: 0,
                fragment_bytes: 0,
                oldest_recording_at_ms: None,
                newest_recording_at_ms: None,
                retained_coverage_ms: 0,
                selected_coverage_ms: 0,
                selected_fragment_bytes: 0,
                selected_first_start_ms: None,
                selected_last_end_ms: None,
                largest_gap_ms: 0,
                last_finalized_at_ms: row.get(6)?,
                last_catalog_commit_at_ms: None,
                ranges: Vec::new(),
                range_count: 0,
                bucket_ms: coverage_bucket_ms(&window),
                buckets: Vec::new(),
                deletions: Vec::new(),
            },
        );
    }
    drop(file_rows);

    let mut playable_rows = connection
        .query(
            "SELECT stream_id, COALESCE(SUM(fragment_count), 0),
                    COALESCE(SUM(fragment_bytes), 0), MAX(committed_at_ms)
                         FROM recording_coverage_files
                         GROUP BY stream_id",
            (),
        )
        .await?;
    while let Some(row) = playable_rows.next().await? {
        let stream_id = row.get::<String>(0)?;
        if let Some(stream) = streams.get_mut(&stream_id) {
            stream.playable_fragments = to_u64(row.get(1)?, "playable fragment count")?;
            stream.fragment_bytes = to_u64(row.get(2)?, "playable fragment bytes")?;
            stream.last_catalog_commit_at_ms = row.get(3)?;
        }
    }
    drop(playable_rows);
    let mut bound_rows = connection
        .query(
            "SELECT s.stream_id, c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_coverage_files AS s ON s.recording_id = c.recording_id
             ORDER BY s.stream_id, c.start_ms, c.end_ms",
            (),
        )
        .await?;
    let mut retained_accumulators = BTreeMap::<String, CoverageAccumulator>::new();
    while let Some(row) = bound_rows.next().await? {
        let stream_id = row.get::<String>(0)?;
        retained_accumulators
            .entry(stream_id)
            .or_default()
            .push((row.get(1)?, row.get(2)?));
    }
    drop(bound_rows);
    for (stream_id, accumulator) in retained_accumulators {
        if let Some(stream) = streams.get_mut(&stream_id) {
            let summary = accumulator.finish();
            stream.oldest_recording_at_ms = summary.first_start_ms;
            stream.newest_recording_at_ms = summary.last_end_ms;
            stream.retained_coverage_ms = summary.duration_ms;
        }
    }

    let selected_sql = "WITH finalized AS (
              SELECT id, COALESCE(file_identity, 'path:' || path) AS attribution_key,
                  file_bytes
              FROM recording_files
              WHERE finalized = 1
          ), ownership AS (
              SELECT attribution_key, MAX(file_bytes) AS physical_bytes,
                  COUNT(*) AS owners, MIN(id) AS remainder_owner
              FROM finalized
              GROUP BY attribution_key
          ), allocated AS (
              SELECT f.id,
                  o.physical_bytes / o.owners
                  + CASE WHEN f.id = o.remainder_owner
                   THEN o.physical_bytes % o.owners ELSE 0 END AS attributed_bytes
              FROM finalized AS f
              JOIN ownership AS o ON o.attribution_key = f.attribution_key
          )
          SELECT s.recording_id, s.stream_id, MAX(?1, c.start_ms), MIN(?2, c.end_ms),
              s.coverage_ms, a.attributed_bytes
         FROM recording_coverage_ranges AS c
         JOIN recording_coverage_files AS s ON s.recording_id = c.recording_id
          JOIN allocated AS a ON a.id = s.recording_id
         WHERE c.start_ms < ?2 AND c.end_ms > ?1
         ORDER BY s.stream_id, c.start_ms, c.end_ms";
    let mut selected_rows = connection
        .query(selected_sql, (window.start, window.end))
        .await?;
    let mut accumulators = BTreeMap::<String, CoverageAccumulator>::new();
    let mut selected_recordings = BTreeMap::<String, SelectedRecordingBytes>::new();
    let bucket_ms = i64::try_from(coverage_bucket_ms(&window)).unwrap_or(i64::MAX);
    let mut bucket_accumulators = BTreeMap::<(String, i64), CoverageAccumulator>::new();
    while let Some(row) = selected_rows.next().await? {
        let recording_id = row.get::<String>(0)?;
        let stream_id = row.get::<String>(1)?;
        if streams.contains_key(&stream_id) {
            let start_ms = row.get::<i64>(2)?;
            let end_ms = row.get::<i64>(3)?;
            let selected_ms = u64::try_from(end_ms.saturating_sub(start_ms)).unwrap_or(0);
            let coverage_ms = to_u64(row.get(4)?, "recording coverage duration")?;
            let file_bytes = to_u64(row.get(5)?, "recording file bytes")?;
            let selected =
                selected_recordings
                    .entry(recording_id)
                    .or_insert_with(|| SelectedRecordingBytes {
                        stream_id: stream_id.clone(),
                        coverage_ms,
                        file_bytes,
                        selected_ms: 0,
                    });
            selected.selected_ms = selected.selected_ms.saturating_add(selected_ms);
            accumulators
                .entry(stream_id.clone())
                .or_default()
                .push((start_ms, end_ms));
            add_bucket_coverage(
                &mut bucket_accumulators,
                &stream_id,
                start_ms,
                end_ms,
                bucket_ms,
            );
        }
    }
    drop(selected_rows);
    for selected in selected_recordings.into_values() {
        if let Some(stream) = streams.get_mut(&selected.stream_id) {
            let selected_bytes = u128::from(selected.file_bytes)
                .saturating_mul(u128::from(selected.selected_ms))
                .checked_div(u128::from(selected.coverage_ms))
                .unwrap_or(0)
                .try_into()
                .unwrap_or(u64::MAX);
            stream.selected_fragment_bytes = stream
                .selected_fragment_bytes
                .saturating_add(selected_bytes);
        }
    }
    for (stream_id, accumulator) in accumulators {
        if let Some(stream) = streams.get_mut(&stream_id) {
            let summary = accumulator.finish();
            stream.selected_coverage_ms = summary.duration_ms;
            stream.selected_first_start_ms = summary.first_start_ms;
            stream.selected_last_end_ms = summary.last_end_ms;
            stream.largest_gap_ms = summary.largest_gap_ms;
            stream.ranges = summary.ranges;
            stream.range_count = summary.range_count;
        }
    }
    for ((stream_id, bucket_start_ms), accumulator) in bucket_accumulators {
        if let Some(stream) = streams.get_mut(&stream_id) {
            let summary = accumulator.finish();
            stream.buckets.push(CatalogCoverageBucket {
                start_ms: bucket_start_ms.max(window.start),
                end_ms: bucket_start_ms.saturating_add(bucket_ms).min(window.end),
                coverage_ms: summary.duration_ms,
            });
        }
    }
    let mut deletion_rows = connection
        .query(
            "SELECT stream_id, source_id, logical_stream_id,
                    start_ms, end_ms, deleted_at_ms, reason
             FROM recording_deletions
             WHERE start_ms < ?2 AND end_ms > ?1
             ORDER BY stream_id, deleted_at_ms, id",
            (window.start, window.end),
        )
        .await?;
    while let Some(row) = deletion_rows.next().await? {
        let stream_id = row.get::<String>(0)?;
        let stream = streams
            .entry(stream_id.clone())
            .or_insert_with(|| CatalogStreamCoverage {
                stream_id,
                source_id: row.get(1).ok().flatten(),
                logical_stream_id: row.get(2).ok().flatten(),
                finalized_files: 0,
                active_files: 0,
                recording_bytes: 0,
                playable_fragments: 0,
                fragment_bytes: 0,
                oldest_recording_at_ms: None,
                newest_recording_at_ms: None,
                retained_coverage_ms: 0,
                selected_coverage_ms: 0,
                selected_fragment_bytes: 0,
                selected_first_start_ms: None,
                selected_last_end_ms: None,
                largest_gap_ms: 0,
                last_finalized_at_ms: None,
                last_catalog_commit_at_ms: None,
                ranges: Vec::new(),
                range_count: 0,
                bucket_ms: coverage_bucket_ms(&window),
                buckets: Vec::new(),
                deletions: Vec::new(),
            });
        let reason = row.get::<String>(6)?;
        let reason = CatalogDeletionReason::parse(&reason)
            .ok_or_else(|| anyhow::anyhow!("unknown recording deletion reason '{reason}'"))?;
        stream.deletions.push(CatalogDeletionRange {
            start_ms: row.get(3)?,
            end_ms: row.get(4)?,
            deleted_at_ms: row.get(5)?,
            reason,
        });
        if stream.deletions.len() > MAX_DELETIONS_PER_STREAM {
            stream.deletions.remove(0);
        }
    }

    Ok(CatalogCoverageSnapshot {
        revision,
        updated_at_ms,
        streams: streams.into_values().collect(),
    })
}

/// Covers integer timestamp rounding without concealing a real recording gap.
const COVERAGE_CONTINUITY_TOLERANCE_MS: i64 = 1;
const FIFTEEN_MINUTES_MS: i64 = 15 * 60 * 1_000;
const HOUR_MS: i64 = 60 * 60 * 1_000;
const SIX_HOURS_MS: i64 = 6 * HOUR_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

fn coverage_bucket_ms(window: &std::ops::Range<i64>) -> u64 {
    let duration_ms = window.end.saturating_sub(window.start);
    u64::try_from(if duration_ms <= DAY_MS {
        FIFTEEN_MINUTES_MS
    } else if duration_ms <= 7 * DAY_MS {
        HOUR_MS
    } else {
        SIX_HOURS_MS
    })
    .unwrap_or(u64::MAX)
}

fn add_bucket_coverage(
    buckets: &mut BTreeMap<(String, i64), CoverageAccumulator>,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
    bucket_ms: i64,
) {
    let mut cursor_ms = start_ms;
    while cursor_ms < end_ms {
        let bucket_start_ms = cursor_ms.div_euclid(bucket_ms).saturating_mul(bucket_ms);
        let chunk_end_ms = end_ms.min(bucket_start_ms.saturating_add(bucket_ms));
        buckets
            .entry((stream_id.to_owned(), bucket_start_ms))
            .or_default()
            .push((cursor_ms, chunk_end_ms));
        cursor_ms = chunk_end_ms;
    }
}

struct CoverageAccumulator {
    current: Option<(i64, i64)>,
    recent: VecDeque<(i64, i64)>,
    range_limit: usize,
    range_count: u64,
    duration_ms: u64,
    first_start_ms: Option<i64>,
    last_end_ms: Option<i64>,
    largest_gap_ms: u64,
}

impl Default for CoverageAccumulator {
    fn default() -> Self {
        Self::with_limit(MAX_COVERAGE_RANGES_PER_STREAM)
    }
}

struct CoverageRangeSummary {
    ranges: Vec<(i64, i64)>,
    range_count: u64,
    duration_ms: u64,
    first_start_ms: Option<i64>,
    last_end_ms: Option<i64>,
    largest_gap_ms: u64,
}

struct SelectedRecordingBytes {
    stream_id: String,
    coverage_ms: u64,
    file_bytes: u64,
    selected_ms: u64,
}

impl CoverageAccumulator {
    const fn with_limit(range_limit: usize) -> Self {
        Self {
            current: None,
            recent: VecDeque::new(),
            range_limit,
            range_count: 0,
            duration_ms: 0,
            first_start_ms: None,
            last_end_ms: None,
            largest_gap_ms: 0,
        }
    }

    const fn unbounded() -> Self {
        Self::with_limit(usize::MAX)
    }

    fn push(&mut self, (start_ms, end_ms): (i64, i64)) {
        if start_ms >= end_ms {
            return;
        }
        if let Some((_, current_end_ms)) = &mut self.current
            && start_ms <= current_end_ms.saturating_add(COVERAGE_CONTINUITY_TOLERANCE_MS)
        {
            *current_end_ms = (*current_end_ms).max(end_ms);
            return;
        }
        self.flush();
        self.current = Some((start_ms, end_ms));
    }

    fn flush(&mut self) {
        let Some(range) = self.current.take() else {
            return;
        };
        self.range_count = self.range_count.saturating_add(1);
        self.duration_ms = self
            .duration_ms
            .saturating_add(u64::try_from(range.1.saturating_sub(range.0)).unwrap_or(u64::MAX));
        self.first_start_ms.get_or_insert(range.0);
        if let Some(last_end_ms) = self.last_end_ms {
            self.largest_gap_ms = self
                .largest_gap_ms
                .max(u64::try_from(range.0.saturating_sub(last_end_ms)).unwrap_or(u64::MAX));
        }
        self.last_end_ms = Some(range.1);
        self.recent.push_back(range);
        if self.recent.len() > self.range_limit {
            self.recent.pop_front();
        }
    }

    fn finish(mut self) -> CoverageRangeSummary {
        self.flush();
        CoverageRangeSummary {
            ranges: self.recent.into(),
            range_count: self.range_count,
            duration_ms: self.duration_ms,
            first_start_ms: self.first_start_ms,
            last_end_ms: self.last_end_ms,
            largest_gap_ms: self.largest_gap_ms,
        }
    }
}

#[cfg(test)]
fn merge_coverage_ranges(
    mut ranges: Vec<(i64, i64)>,
    window: std::ops::Range<i64>,
) -> Vec<(i64, i64)> {
    ranges.sort_unstable();
    let mut accumulator = CoverageAccumulator::default();
    for (start_ms, end_ms) in ranges {
        let start_ms = start_ms.max(window.start);
        let end_ms = end_ms.min(window.end);
        accumulator.push((start_ms, end_ms));
    }
    accumulator.finish().ranges
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn coverage_dir(name: &str) -> PathBuf {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-output")
            .join(name);
        if path.exists() {
            std::fs::remove_dir_all(&path).unwrap();
        }
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn coverage_merge_preserves_real_gaps() {
        let ranges = vec![(900, 1_100), (1_101, 1_200), (1_202, 1_300), (1_250, 1_400)];

        assert_eq!(
            merge_coverage_ranges(ranges, 1_000..1_350),
            vec![(1_000, 1_200), (1_202, 1_350)]
        );
    }

    #[test]
    fn coverage_merge_discards_invalid_and_outside_ranges() {
        let ranges = vec![(500, 600), (1_000, 1_000), (1_100, 1_050), (1_200, 1_300)];

        assert_eq!(
            merge_coverage_ranges(ranges, 1_000..1_250),
            vec![(1_200, 1_250)]
        );
    }

    #[test]
    fn coverage_buckets_are_deterministic_for_day_week_and_month_ranges() {
        assert_eq!(coverage_bucket_ms(&(0..DAY_MS)), 15 * 60_000);
        assert_eq!(coverage_bucket_ms(&(0..7 * DAY_MS)), 60 * 60_000);
        assert_eq!(coverage_bucket_ms(&(0..30 * DAY_MS)), 6 * 60 * 60_000);
    }

    #[test]
    fn coverage_snapshot_is_playable_and_restart_stable() {
        let root = coverage_dir("turso-recording-coverage");
        let catalog_path = root.join("recordings.db");
        let final_path = root.join("final.mp4");
        let active_path = root.join("active.mp4");
        std::fs::write(&final_path, vec![0; 128]).unwrap();
        std::fs::write(&active_path, vec![0; 32]).unwrap();
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "final".to_owned(),
                stream_id: "front/main".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(1_300),
                path: final_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        for (sequence, start_ms, duration_ms, byte_len, random_access) in [
            (1, 1_000, 100, 10, true),
            (2, 1_101, 99, 11, true),
            (3, 1_200, 100, 12, false),
        ] {
            handle
                .insert_fragment_with_keyframe(
                    CatalogFragment {
                        recording_id: "final".to_owned(),
                        sequence,
                        start_ms,
                        duration_ms,
                        byte_offset: 8,
                        byte_len,
                        random_access,
                    },
                    CatalogKeyframe {
                        recording_id: "final".to_owned(),
                        fragment_sequence: sequence,
                        byte_offset: 8,
                        byte_len: 4,
                    },
                )
                .unwrap();
        }
        let before_finalize_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        handle
            .update_recording_path("final", &final_path, true)
            .unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: "active".to_owned(),
                stream_id: "front/main".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_200,
                ended_at_ms: None,
                path: active_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "active".to_owned(),
                    sequence: 1,
                    start_ms: 1_200,
                    duration_ms: 100,
                    byte_offset: 8,
                    byte_len: 13,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "active".to_owned(),
                    fragment_sequence: 1,
                    byte_offset: 8,
                    byte_len: 4,
                },
            )
            .unwrap();

        let snapshot = handle.coverage(1_050..1_250).unwrap();
        let after_finalize_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        assert!(snapshot.revision > 0);
        let finalized_at_ms = snapshot.streams[0].last_finalized_at_ms.unwrap();
        let catalog_commit_at_ms = snapshot.streams[0].last_catalog_commit_at_ms.unwrap();
        assert!((before_finalize_ms..=after_finalize_ms).contains(&finalized_at_ms));
        assert!((before_finalize_ms..=after_finalize_ms).contains(&catalog_commit_at_ms));
        assert_eq!(
            snapshot.streams,
            vec![CatalogStreamCoverage {
                stream_id: "front/main".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                finalized_files: 1,
                active_files: 1,
                recording_bytes: 128,
                playable_fragments: 2,
                fragment_bytes: 21,
                oldest_recording_at_ms: Some(1_000),
                newest_recording_at_ms: Some(1_200),
                retained_coverage_ms: 200,
                selected_coverage_ms: 150,
                selected_fragment_bytes: 96,
                selected_first_start_ms: Some(1_050),
                selected_last_end_ms: Some(1_200),
                largest_gap_ms: 0,
                last_finalized_at_ms: Some(finalized_at_ms),
                last_catalog_commit_at_ms: Some(catalog_commit_at_ms),
                ranges: vec![(1_050, 1_200)],
                range_count: 1,
                bucket_ms: 900_000,
                buckets: vec![CatalogCoverageBucket {
                    start_ms: 1_050,
                    end_ms: 1_250,
                    coverage_ms: 150,
                }],
                deletions: Vec::new(),
            }]
        );
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "active".to_owned(),
                    sequence: 2,
                    start_ms: 1_300,
                    duration_ms: 100,
                    byte_offset: 21,
                    byte_len: 13,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "active".to_owned(),
                    fragment_sequence: 2,
                    byte_offset: 21,
                    byte_len: 4,
                },
            )
            .unwrap();
        assert_eq!(handle.coverage(1_050..1_250).unwrap(), snapshot);
        drop(handle);
        catalog.shutdown();

        let mut reopened = RecordingCatalog::open(&catalog_path).unwrap();
        reopened.wait_for_maintenance();
        assert_eq!(reopened.handle().coverage(1_050..1_250).unwrap(), snapshot);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn coverage_snapshot_retains_cleanup_evidence_after_restart() {
        let root = coverage_dir("turso-recording-deletion-coverage");
        let catalog_path = root.join("recordings.db");
        let recording_path = root.join("expired.mp4");
        std::fs::write(&recording_path, vec![0; 64]).unwrap();
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "expired".to_owned(),
                stream_id: "front/main".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(2_000),
                path: recording_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "expired".to_owned(),
                    sequence: 1,
                    start_ms: 1_000,
                    duration_ms: 1_000,
                    byte_offset: 8,
                    byte_len: 40,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "expired".to_owned(),
                    fragment_sequence: 1,
                    byte_offset: 8,
                    byte_len: 4,
                },
            )
            .unwrap();
        handle
            .update_recording_path("expired", &recording_path, true)
            .unwrap();
        assert_eq!(
            handle.coverage(500..2_500).unwrap().streams[0].range_count,
            1
        );

        let candidate = handle.claim_cleanup_candidate().unwrap().unwrap();
        assert_eq!(candidate.recording_id, "expired");
        handle
            .complete_cleanup("expired", CatalogDeletionReason::ArchiveLimit)
            .unwrap();
        handle
            .complete_cleanup("expired", CatalogDeletionReason::ArchiveLimit)
            .unwrap();
        let deleted = handle.coverage(500..2_500).unwrap();
        assert_eq!(deleted.streams.len(), 1);
        assert_eq!(deleted.streams[0].range_count, 0);
        assert_eq!(deleted.streams[0].source_id.as_deref(), Some("front"));
        assert_eq!(
            deleted.streams[0].logical_stream_id.as_deref(),
            Some("main")
        );
        assert_eq!(deleted.streams[0].deletions.len(), 1);
        assert_eq!(
            (
                deleted.streams[0].deletions[0].start_ms,
                deleted.streams[0].deletions[0].end_ms,
                deleted.streams[0].deletions[0].reason,
            ),
            (1_000, 2_000, CatalogDeletionReason::ArchiveLimit)
        );
        assert!(deleted.streams[0].deletions[0].deleted_at_ms > 0);
        drop(handle);
        catalog.shutdown();

        let reopened = RecordingCatalog::open(&catalog_path).unwrap();
        assert_eq!(reopened.handle().coverage(500..2_500).unwrap(), deleted);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn coverage_does_not_double_count_hard_linked_recordings() {
        let root = coverage_dir("turso-recording-hard-links");
        let first_path = root.join("main.mp4");
        let second_path = root.join("sub.mp4");
        std::fs::write(&first_path, vec![0; 65]).unwrap();
        std::fs::hard_link(&first_path, &second_path).unwrap();
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        for (recording_id, stream_id, path) in [
            ("main", "front/main", &first_path),
            ("sub", "front/sub", &second_path),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: recording_id.to_owned(),
                    stream_id: stream_id.to_owned(),
                    source_id: Some("front".to_owned()),
                    logical_stream_id: stream_id.rsplit('/').next().map(str::to_owned),
                    started_at_ms: 1_000,
                    ended_at_ms: Some(2_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 8,
                    finalized: false,
                })
                .unwrap();
            handle
                .insert_fragment_with_keyframe(
                    CatalogFragment {
                        recording_id: recording_id.to_owned(),
                        sequence: 1,
                        start_ms: 1_000,
                        duration_ms: 1_000,
                        byte_offset: 8,
                        byte_len: 40,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: recording_id.to_owned(),
                        fragment_sequence: 1,
                        byte_offset: 8,
                        byte_len: 4,
                    },
                )
                .unwrap();
            handle
                .update_recording_path(recording_id, path, true)
                .unwrap();
        }

        let coverage = handle.coverage(1_000..2_000).unwrap();
        let attributed = coverage
            .streams
            .iter()
            .map(|stream| stream.recording_bytes)
            .collect::<Vec<_>>();
        assert_eq!(attributed, vec![33, 32]);
        assert_eq!(attributed.into_iter().sum::<u64>(), 65);
        assert_eq!(handle.stats().unwrap().recording_bytes, 65);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}

async fn insert_event(
    connection: &turso::Connection,
    event: TimelineEvent,
    publication: Option<EventPublicationIdentity>,
) -> anyhow::Result<()> {
    event_write::insert(connection, event, publication).await
}

async fn replace_intrinsic_event_terms(
    connection: &turso::Connection,
    event_id: &str,
    event_type: &str,
    text: Option<&str>,
) -> anyhow::Result<()> {
    connection
        .execute(
            "DELETE FROM recording_event_search_terms
             WHERE event_id = ?1 AND field IN ('event_type', 'event_text')",
            turso::params![event_id],
        )
        .await?;
    connection
        .execute(
            "INSERT INTO recording_event_search_terms (
                 event_id, field, normalized_value, display_value
             ) VALUES (?1, 'event_type', lower(trim(?2)), ?3)",
            turso::params![event_id, event_type, event_type],
        )
        .await?;
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        let normalized = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        connection
            .execute(
                "INSERT INTO recording_event_search_terms (
                     event_id, field, normalized_value, display_value
                 ) VALUES (?1, 'event_text', ?2, ?3)",
                turso::params![event_id, normalized, text],
            )
            .await?;
    }
    Ok(())
}

async fn reconcile_keyframes_for_event(
    connection: &turso::Connection,
    event_id: &str,
    source_id: &str,
    stream_id: Option<&str>,
    event_time_ms: i64,
) -> anyhow::Result<()> {
    let mut rows = connection
        .query(
            "SELECT r.logical_stream_id, f.recording_id, f.sequence
             FROM recording_files AS r
             JOIN recording_fragments AS f ON f.recording_id = r.id
             JOIN recording_keyframes AS k
               ON k.recording_id = f.recording_id
              AND k.fragment_sequence = f.sequence
             WHERE r.source_id = ?1
               AND r.logical_stream_id IS NOT NULL
               AND (?2 IS NULL OR r.logical_stream_id = ?3)
               AND f.start_ms <= ?4
               AND f.start_ms + f.duration_ms > ?4
             ORDER BY r.logical_stream_id, f.start_ms DESC, r.started_at_ms DESC, f.sequence DESC",
            turso::params![source_id, stream_id, stream_id, event_time_ms],
        )
        .await?;
    let mut linked_streams = std::collections::HashSet::new();
    while let Some(row) = rows.next().await? {
        let logical_stream_id = row.get::<String>(0)?;
        if !linked_streams.insert(logical_stream_id.clone()) {
            continue;
        }
        connection
            .execute(
                "INSERT INTO recording_event_keyframes (
                     event_id, stream_id, recording_id, fragment_sequence
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(event_id, stream_id) DO UPDATE SET
                     recording_id = excluded.recording_id,
                     fragment_sequence = excluded.fragment_sequence",
                turso::params![
                    event_id,
                    logical_stream_id,
                    row.get::<String>(1)?,
                    row.get::<i64>(2)?,
                ],
            )
            .await?;
    }
    Ok(())
}

async fn reconcile_events_for_fragment(
    connection: &turso::Connection,
    recording_id: &str,
    fragment_sequence: u64,
) -> anyhow::Result<()> {
    let mut fragment_rows = connection
        .query(
            "SELECT r.source_id, r.logical_stream_id, f.start_ms, f.duration_ms
             FROM recording_files AS r
             JOIN recording_fragments AS f ON f.recording_id = r.id
             WHERE r.id = ?1 AND f.sequence = ?2",
            turso::params![
                recording_id,
                to_i64(fragment_sequence, "fragment sequence")?,
            ],
        )
        .await?;
    let Some(fragment) = fragment_rows.next().await? else {
        return Ok(());
    };
    let (Some(source_id), Some(stream_id)) = (
        fragment.get::<Option<String>>(0)?,
        fragment.get::<Option<String>>(1)?,
    ) else {
        return Ok(());
    };
    let start_ms = fragment.get::<i64>(2)?;
    let duration_ms = fragment.get::<i64>(3)?;
    drop(fragment_rows);
    reconcile_events_for_window(
        connection,
        &source_id,
        &stream_id,
        recording_id,
        fragment_sequence,
        start_ms,
        duration_ms,
    )
    .await
}

async fn reconcile_events_for_window(
    connection: &turso::Connection,
    source_id: &str,
    stream_id: &str,
    recording_id: &str,
    fragment_sequence: u64,
    start_ms: i64,
    duration_ms: i64,
) -> anyhow::Result<()> {
    let mut events = connection
        .query(
            "SELECT id
             FROM recording_events
             WHERE camera_id = ?1
               AND (stream IS NULL OR stream = ?2)
               AND start_time_ms >= ?3
               AND start_time_ms < ?3 + ?4",
            turso::params![source_id, stream_id, start_ms, duration_ms],
        )
        .await?;
    while let Some(event) = events.next().await? {
        connection
            .execute(
                "INSERT INTO recording_event_keyframes (
                     event_id, stream_id, recording_id, fragment_sequence
                 ) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(event_id, stream_id) DO UPDATE SET
                     recording_id = excluded.recording_id,
                     fragment_sequence = excluded.fragment_sequence",
                turso::params![
                    event.get::<String>(0)?,
                    stream_id,
                    recording_id,
                    to_i64(fragment_sequence, "fragment sequence")?,
                ],
            )
            .await?;
    }
    Ok(())
}

pub(crate) const NATIVE_EVENT_CLOSE_BATCH_MAX: usize = 64;

async fn close_event(
    connection: &turso::Connection,
    id: &str,
    end_time_ms: i64,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = close_event_in_transaction(connection, id, end_time_ms).await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn close_event_in_transaction(
    connection: &turso::Connection,
    id: &str,
    end_time_ms: i64,
) -> anyhow::Result<()> {
    let changed = connection
        .execute(
            "UPDATE recording_events
         SET end_time_ms = ?2, revision = revision + 1
         WHERE id = ?1 AND start_time_ms <= ?2",
            turso::params![id, end_time_ms],
        )
        .await?;
    if changed == 0 {
        anyhow::bail!("event was not found or its end precedes its start");
    }
    analytics::delta::sync_event_by_id(connection, id).await?;
    record_event_search_mutation(connection, id).await
}

async fn close_native_events(
    connection: &turso::Connection,
    endings: &[(String, i64)],
) -> anyhow::Result<Vec<Option<TimelineEvent>>> {
    anyhow::ensure!(
        endings.len() <= NATIVE_EVENT_CLOSE_BATCH_MAX,
        "native ending batch exceeds limit"
    );
    if endings.is_empty() {
        return Ok(Vec::new());
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let committed = native_close::apply(connection, endings).await?;
        connection.execute_batch("COMMIT").await?;
        Ok::<_, anyhow::Error>(committed)
    }
    .await;
    if result.is_err() {
        let _ = connection.execute_batch("ROLLBACK").await;
    }
    result
}

async fn attach_event_thumbnail(
    connection: &turso::Connection,
    id: &str,
    thumbnail_filename: &str,
    byte_len: u64,
) -> anyhow::Result<()> {
    if thumbnail_filename.is_empty() {
        anyhow::bail!("event thumbnail filename must not be empty");
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut event = event_by_id(connection, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("event was not found"))?;
        let descriptor = EventAttachment {
            id: "thumbnail".to_owned(),
            attachment_type: "thumbnail".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: Some(byte_len),
            ordinal: 0,
            timestamp_ms: Some(event.start_time_ms),
            text: None,
        };
        if let Some(existing) = event
            .attachments
            .iter_mut()
            .find(|attachment| attachment.id == descriptor.id)
        {
            *existing = descriptor;
        } else {
            event.attachments.push(descriptor);
        }
        normalize_event_presentation(&mut event)?;
        if event.bbox.is_some() && event.bbox_attachment_id.is_none() {
            event.bbox_attachment_id = Some("thumbnail".to_owned());
        }
        let attachments_json = serde_json::to_string(&event.attachments)?;
        locations::images::detach(connection, id).await?;
        connection
            .execute(
                "UPDATE recording_events
                 SET thumbnail_filename = ?2,
                     attachments_json = ?3,
                     canonical_attachment_id = ?4,
                     bbox_attachment_id = ?5,
                     revision = revision + 1
                 WHERE id = ?1",
                turso::params![
                    id,
                    thumbnail_filename,
                    attachments_json,
                    event.canonical_attachment_id,
                    event.bbox_attachment_id,
                ],
            )
            .await?;
        analytics::delta::sync_event_by_id(connection, id).await?;
        record_event_search_mutation(connection, id).await
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn detach_event_thumbnail(connection: &turso::Connection, id: &str) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let changed = connection
            .execute(
                "UPDATE recording_events
                 SET thumbnail_filename = NULL,
                     revision = CASE WHEN thumbnail_filename IS NOT NULL THEN revision + 1 ELSE revision END
                 WHERE id = ?1",
                turso::params![id],
            )
            .await?;
        if changed == 0 {
            anyhow::bail!("event was not found");
        }
        locations::images::detach(connection, id).await?;
        analytics::delta::sync_event_by_id(connection, id).await?;
        record_event_search_mutation(connection, id).await
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn detach_event_thumbnail_file(
    connection: &turso::Connection,
    thumbnail_filename: &str,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut rows = connection
            .query(
                "SELECT id FROM recording_events WHERE thumbnail_filename = ?1 LIMIT 1",
                turso::params![thumbnail_filename],
            )
            .await?;
        let event_id = rows
            .next()
            .await?
            .map(|row| row.get::<String>(0))
            .transpose()?;
        drop(rows);
        if let Some(event_id) = event_id {
            let changed = connection
                .execute(
                    "UPDATE recording_events
                     SET thumbnail_filename = NULL,
                         revision = revision + 1
                     WHERE id = ?1 AND thumbnail_filename = ?2",
                    turso::params![event_id.clone(), thumbnail_filename],
                )
                .await?;
            if changed == 1 {
                locations::images::detach(connection, &event_id).await?;
                analytics::delta::sync_event_by_id(connection, &event_id).await?;
                record_event_search_mutation(connection, &event_id).await?;
            }
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn event_thumbnail_filenames(connection: &turso::Connection) -> anyhow::Result<Vec<String>> {
    let mut rows = connection
        .query(
            "SELECT id, source, thumbnail_filename, attachments_json
             FROM recording_events
             WHERE (thumbnail_filename IS NOT NULL OR (source = 'camera' AND attachments_json LIKE '%isapi-%'))
             AND NOT EXISTS (SELECT 1 FROM storage_event_images i WHERE i.event_id=recording_events.id AND i.active=1)
             ORDER BY thumbnail_filename",
            (),
        )
        .await?;
    let mut filenames = Vec::new();
    while let Some(row) = rows.next().await? {
        if let Some(filename) = row.get::<Option<String>>(2)? {
            filenames.push(filename);
        }
        if row.get::<String>(1)? == "camera" {
            let event_id = row.get::<String>(0)?;
            let attachments: Vec<EventAttachment> = serde_json::from_str(&row.get::<String>(3)?)?;
            for attachment in attachments {
                if attachment.id.starts_with("isapi-") {
                    filenames.push(format!("{event_id}--{}.jpg", attachment.id));
                }
            }
        }
    }
    filenames.sort_unstable();
    filenames.dedup();
    Ok(filenames)
}

fn normalize_event_presentation(event: &mut TimelineEvent) -> anyhow::Result<()> {
    if event
        .text
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_EVENT_TEXT_CHARS)
    {
        anyhow::bail!("event text exceeds {MAX_EVENT_TEXT_CHARS} characters");
    }
    if event.payload.as_ref().is_some_and(|payload| {
        serde_json::to_vec(payload).map_or(true, |json| json.len() > MAX_EVENT_PAYLOAD_BYTES)
    }) {
        anyhow::bail!("event payload exceeds {MAX_EVENT_PAYLOAD_BYTES} bytes");
    }
    if event.attachments.len() > MAX_EVENT_ATTACHMENTS {
        anyhow::bail!("event attachment count exceeds {MAX_EVENT_ATTACHMENTS}");
    }
    for attachment in &event.attachments {
        validate_bounded_ascii(
            &attachment.id,
            "event attachment ID",
            MAX_ATTACHMENT_ID_BYTES,
        )?;
        validate_bounded_ascii(
            &attachment.attachment_type,
            "event attachment type",
            MAX_ATTACHMENT_TYPE_BYTES,
        )?;
        validate_bounded_ascii(
            &attachment.content_type,
            "event attachment content type",
            MAX_CONTENT_TYPE_BYTES,
        )?;
        if attachment
            .text
            .as_ref()
            .is_some_and(|text| text.chars().count() > MAX_ATTACHMENT_TEXT_CHARS)
        {
            anyhow::bail!("event attachment text is too long");
        }
    }
    let canonical =
        canonical_event_attachment(&event.attachments, event.canonical_attachment_id.as_deref())?;
    event.canonical_attachment_id = canonical.map(|attachment| attachment.id.clone());
    if let Some(bbox_attachment_id) = &event.bbox_attachment_id
        && !event
            .attachments
            .iter()
            .any(|attachment| attachment.id == *bbox_attachment_id)
    {
        anyhow::bail!("bounding-box attachment was not found in the event revision");
    }
    let icon = event_icon(Some(&event.icon_key), &event.kind);
    event.icon_key = icon.key.to_owned();
    if icon.rejected.is_some() {
        event.rejected_icon_key = icon.rejected;
    }
    Ok(())
}

fn validate_bounded_ascii(value: &str, name: &str, max_bytes: usize) -> anyhow::Result<()> {
    if value.is_empty()
        || value.len() > max_bytes
        || !value.bytes().all(|byte| byte.is_ascii_graphic())
    {
        anyhow::bail!("{name} must contain 1 to {max_bytes} visible ASCII characters");
    }
    Ok(())
}

async fn events_in_range(
    connection: &turso::Connection,
    camera_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<TimelineEvent>> {
    let mut rows = connection
        .query(
            "SELECT id, camera_id, stream, source, kind, start_time_ms,
                    end_time_ms, confidence, bbox_json, zone, thumbnail_filename,
                    revision, bbox_attachment_id, attachments_json,
                    canonical_attachment_id, icon_key, rejected_icon_key,
                    text, payload_json
             FROM recording_events
             WHERE camera_id = ?1
               AND start_time_ms < ?3
               AND COALESCE(end_time_ms, start_time_ms + 1) > ?2
             ORDER BY start_time_ms, id",
            turso::params![camera_id, start_ms, end_ms],
        )
        .await?;
    let mut events = Vec::new();
    while let Some(row) = rows.next().await? {
        events.push(event_from_row(&row, true)?);
    }
    Ok(events)
}

const EVENT_DETAIL_COLUMNS: &str = "id, camera_id, stream, source, kind, start_time_ms,
                    end_time_ms, confidence, bbox_json, zone, thumbnail_filename,
                    revision, bbox_attachment_id, attachments_json,
                    canonical_attachment_id, icon_key, rejected_icon_key,
                    text, payload_json";

async fn event_by_id(
    connection: &turso::Connection,
    id: &str,
) -> anyhow::Result<Option<TimelineEvent>> {
    let mut rows = connection
        .query(
            format!("SELECT {EVENT_DETAIL_COLUMNS} FROM recording_events WHERE id = ?1"),
            turso::params![id],
        )
        .await?;
    rows.next()
        .await?
        .map(|row| event_from_row(&row, true))
        .transpose()
}

async fn event_publication_identity(
    connection: &turso::Connection,
    id: &str,
) -> anyhow::Result<Option<EventPublicationIdentity>> {
    let mut rows = connection
        .query(
            "SELECT publication_id, publication_fingerprint
             FROM recording_events
             WHERE id = ?1",
            turso::params![id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    match (row.get::<Option<String>>(0)?, row.get::<Option<String>>(1)?) {
        (Some(publication_id), Some(fingerprint)) => Ok(Some(EventPublicationIdentity {
            publication_id,
            fingerprint,
        })),
        (None, None) => Ok(None),
        _ => anyhow::bail!("event publication identity is incomplete"),
    }
}

async fn upsert_operational_event(
    connection: &turso::Connection,
    event: OperationalEvent,
) -> anyhow::Result<()> {
    if event.id.is_empty() || event.revision == 0 {
        anyhow::bail!("operational event identity and revision must be present");
    }
    if event
        .end_time_ms
        .is_some_and(|end_time_ms| end_time_ms < event.start_time_ms)
    {
        anyhow::bail!("operational event end must not precede its start");
    }
    let affected_streams_json = serde_json::to_string(&event.evidence.affected_streams)?;
    connection
        .execute(
            "INSERT INTO operational_events (
                 id, camera_id, stream_id, kind, severity, revision, start_time_ms,
                 end_time_ms, duration_ms, cause, explanation, affected_streams_json,
                 recording_interrupted, evidence_source
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(id) DO UPDATE SET
                 stream_id = excluded.stream_id,
                 kind = excluded.kind,
                 severity = excluded.severity,
                 revision = excluded.revision,
                 end_time_ms = excluded.end_time_ms,
                 duration_ms = excluded.duration_ms,
                 cause = excluded.cause,
                 explanation = excluded.explanation,
                 affected_streams_json = excluded.affected_streams_json,
                 recording_interrupted = excluded.recording_interrupted,
                 evidence_source = excluded.evidence_source
             WHERE excluded.revision > operational_events.revision",
            turso::params![
                event.id,
                event.key.camera_id,
                event.key.stream_id,
                event.key.kind.as_str(),
                event.severity.as_str(),
                to_i64(event.revision, "operational event revision")?,
                event.start_time_ms,
                event.end_time_ms,
                event
                    .duration_ms
                    .map(|value| to_i64(value, "operational event duration"))
                    .transpose()?,
                event.evidence.cause,
                event.evidence.explanation,
                affected_streams_json,
                i64::from(event.evidence.recording_interrupted),
                event.evidence.source,
            ],
        )
        .await?;
    Ok(())
}

const OPERATIONAL_EVENT_COLUMNS: &str = "id, camera_id, stream_id, kind, severity, revision,
    start_time_ms, end_time_ms, duration_ms, cause, explanation, affected_streams_json,
    recording_interrupted, evidence_source";

async fn operational_events_in_range(
    connection: &turso::Connection,
    camera_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<OperationalEvent>> {
    let mut rows = connection
        .query(
            format!(
                "SELECT {OPERATIONAL_EVENT_COLUMNS}
                 FROM operational_events
                 WHERE camera_id = ?1
                   AND start_time_ms < ?3
                   AND COALESCE(end_time_ms, ?3) > ?2
                 ORDER BY start_time_ms, id"
            ),
            turso::params![camera_id, start_ms, end_ms],
        )
        .await?;
    let mut events = Vec::new();
    while let Some(row) = rows.next().await? {
        events.push(operational_event_from_row(&row)?);
    }
    Ok(events)
}

async fn open_operational_events(
    connection: &turso::Connection,
) -> anyhow::Result<Vec<OperationalEvent>> {
    let mut rows = connection
        .query(
            format!(
                "SELECT {OPERATIONAL_EVENT_COLUMNS}
                 FROM operational_events
                 WHERE end_time_ms IS NULL
                 ORDER BY start_time_ms, id"
            ),
            (),
        )
        .await?;
    let mut events = Vec::new();
    while let Some(row) = rows.next().await? {
        events.push(operational_event_from_row(&row)?);
    }
    Ok(events)
}

async fn link_event_keyframe(
    connection: &turso::Connection,
    link: CatalogEventKeyframeLink,
) -> anyhow::Result<()> {
    connection
        .execute(
            "INSERT INTO recording_event_keyframes (
                 event_id, stream_id, recording_id, fragment_sequence
             ) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(event_id, stream_id) DO UPDATE SET
                 recording_id = excluded.recording_id,
                 fragment_sequence = excluded.fragment_sequence",
            turso::params![
                link.event_id,
                link.stream_id,
                link.recording_id,
                to_i64(link.fragment_sequence, "event keyframe fragment sequence")?,
            ],
        )
        .await?;
    Ok(())
}

async fn resolve_event_keyframe(
    connection: &turso::Connection,
    event_id: &str,
    stream_id: &str,
) -> anyhow::Result<Option<EventKeyframeLocation>> {
    let mut rows = connection
        .query(
            RESOLVE_EVENT_KEYFRAME_SQL,
            turso::params![event_id, stream_id],
        )
        .await?;
    let mut location = rows
        .next()
        .await?
        .map(|row| {
            Ok::<EventKeyframeLocation, anyhow::Error>(EventKeyframeLocation {
                event_id: row.get(0)?,
                stream_id: row.get(1)?,
                event_time_ms: row.get(2)?,
                recording_id: row.get(3)?,
                fragment_sequence: to_u64(row.get(4)?, "keyframe fragment sequence")?,
                fragment_start_ms: row.get(5)?,
                path: row.get(6)?,
                byte_offset: to_u64(row.get(7)?, "keyframe byte offset")?,
                byte_len: to_u64(row.get(8)?, "keyframe byte length")?,
                archive: None,
            })
        })
        .transpose()?;
    drop(rows);
    if let Some(location) = &mut location {
        location.archive = archive_playback::read(connection, &location.recording_id).await?;
    }
    Ok(location)
}

async fn replace_event_search_terms(
    connection: &turso::Connection,
    event_id: &str,
    terms: Vec<EventSearchTerm>,
) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let event_exists = connection
            .query(
                "SELECT 1 FROM recording_events WHERE id = ?1",
                turso::params![event_id],
            )
            .await?
            .next()
            .await?
            .is_some();
        if !event_exists {
            anyhow::bail!("event was not found");
        }
        connection
            .execute(
                "DELETE FROM recording_event_search_terms
                 WHERE event_id = ?1 AND field <> 'event_type'",
                turso::params![event_id],
            )
            .await?;
        for term in terms {
            let normalized = normalize_search_text(&term.value)?;
            connection
                .execute(
                    "INSERT INTO recording_event_search_terms (
                         event_id, field, normalized_value, display_value
                     ) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(event_id, field, normalized_value) DO UPDATE SET
                         display_value = excluded.display_value",
                    turso::params![event_id, term.field.as_str(), normalized, term.value,],
                )
                .await?;
        }
        record_event_search_mutation(connection, event_id).await
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

#[cfg(test)]
async fn set_event_embedding(
    connection: &turso::Connection,
    event_id: &str,
    embedding: crate::storage::search::EventEmbedding,
) -> anyhow::Result<()> {
    set_event_embedding_record(
        connection,
        event_id,
        EventEmbeddingInput {
            embedding,
            provenance: crate::storage::search::EventEmbeddingProvenance::default(),
        },
    )
    .await
}

async fn set_event_embedding_record(
    connection: &turso::Connection,
    event_id: &str,
    input: EventEmbeddingInput,
) -> anyhow::Result<()> {
    let dimensions = i64::try_from(input.embedding.values.len())?;
    let encoded = serde_json::to_string(&input.embedding.values)?;
    let created_at_ms = input
        .provenance
        .created_at_ms
        .unwrap_or_else(current_unix_time_ms);
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let mut rows = connection
            .query(
                "SELECT revision FROM recording_events WHERE id = ?1",
                turso::params![event_id],
            )
            .await?;
        let current_revision = rows
            .next()
            .await?
            .ok_or_else(|| anyhow::anyhow!("event was not found"))?
            .get::<i64>(0)?;
        drop(rows);
        if let Some(expected) = input.provenance.event_revision {
            let expected = to_i64(expected, "embedding event revision")?;
            anyhow::ensure!(
                current_revision == expected,
                "event revision changed; embedding was rejected"
            );
        }
        connection
            .execute(
                "INSERT INTO recording_event_embeddings (
                     event_id, model_id, model_version, producer_id, created_at_ms,
                     dimensions, embedding, event_revision
                 )
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, vector32(?7), ?8)
                 ON CONFLICT(event_id, model_id, model_version) DO UPDATE SET
                     producer_id = excluded.producer_id,
                     created_at_ms = excluded.created_at_ms,
                     dimensions = excluded.dimensions,
                     embedding = excluded.embedding,
                     event_revision = excluded.event_revision",
                turso::params![
                    event_id,
                    input.embedding.model_id,
                    input.provenance.model_version,
                    input.provenance.producer_id,
                    created_at_ms,
                    dimensions,
                    encoded,
                    current_revision
                ],
            )
            .await?;
        record_event_search_mutation(connection, event_id).await
    }
    .await;
    match result {
        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn delete_event_embedding(
    connection: &turso::Connection,
    event_id: &str,
    model_id: &str,
    model_version: Option<&str>,
) -> anyhow::Result<u64> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let deleted = match model_version {
            Some(version) => {
                connection
                    .execute(
                        "DELETE FROM recording_event_embeddings
                         WHERE event_id = ?1 AND model_id = ?2 AND model_version = ?3",
                        turso::params![event_id, model_id, version],
                    )
                    .await?
            }
            None => {
                connection
                    .execute(
                        "DELETE FROM recording_event_embeddings
                         WHERE event_id = ?1 AND model_id = ?2",
                        turso::params![event_id, model_id],
                    )
                    .await?
            }
        };
        record_event_search_mutation(connection, event_id).await?;
        Ok::<u64, anyhow::Error>(deleted)
    }
    .await;
    match result {
        Ok(deleted) => {
            connection.execute_batch("COMMIT").await?;
            Ok(deleted)
        }
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK").await;
            Err(error)
        }
    }
}

async fn record_event_search_mutation(
    connection: &turso::Connection,
    event_id: &str,
) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_event_search_state
             SET revision = revision + 1
             WHERE id = 1",
            (),
        )
        .await?;
    let changed = connection
        .execute(
            "UPDATE recording_events
             SET search_revision = (
                 SELECT revision FROM recording_event_search_state WHERE id = 1
             )
             WHERE id = ?1",
            turso::params![event_id],
        )
        .await?;
    if changed == 0 {
        anyhow::bail!("event was not found");
    }
    Ok(())
}

async fn search_event_metadata(
    connection: &turso::Connection,
    query: EventMetadataQuery,
) -> anyhow::Result<EventSearchPage> {
    workflow::snapshot(
        connection,
        search_event_metadata_snapshot(connection, query),
    )
    .await
}

async fn search_event_metadata_snapshot(
    connection: &turso::Connection,
    query: EventMetadataQuery,
) -> anyhow::Result<EventSearchPage> {
    let fingerprint = metadata_search_fingerprint(&query);
    let cursor = query
        .page_token
        .as_deref()
        .map(decode_search_cursor)
        .transpose()?;
    let (event_snapshot_rowid, search_revision, last_start_time_ms, last_event_id) = match cursor {
        Some(EventSearchCursor::Metadata {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            search_revision,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            search_revision,
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the metadata query"),
        None => (
            maximum_rowid(connection, "recording_events").await?,
            maximum_search_revision(connection).await?,
            None,
            None,
        ),
    };
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;

    let mut sql = String::from(
        "FROM recording_events AS e
                 WHERE (e.stream IS NULL OR e.stream = ?1)
                     AND e.start_time_ms < ?2
                     AND COALESCE(e.end_time_ms, e.start_time_ms + 1) > ?3
                     AND e.rowid <= ?4",
    );
    let mut params = vec![
        turso::Value::Text(query.stream_id.clone()),
        turso::Value::Integer(query.end_time_ms),
        turso::Value::Integer(query.start_time_ms),
        turso::Value::Integer(event_snapshot_rowid),
    ];
    append_text_filter(&mut sql, "e.camera_id", &query.source_ids, &mut params);
    append_text_filter(&mut sql, "e.id", &query.event_ids, &mut params);
    append_text_filter(&mut sql, "lower(e.kind)", &query.event_types, &mut params);
    let origins = query
        .origins
        .iter()
        .map(|origin| origin.as_str().to_owned())
        .collect::<Vec<_>>();
    append_text_filter(&mut sql, "e.source", &origins, &mut params);
    append_zone_filter(
        &mut sql,
        &query.zones,
        query.include_missing_zone,
        &mut params,
    );
    if let Some(confidence) = query.minimum_confidence {
        sql.push_str(&format!(" AND e.confidence >= ?{}", params.len() + 1));
        params.push(turso::Value::Real(confidence));
    }
    append_confidence_band_filter(&mut sql, &query.confidence_bands);
    match query.image {
        EventImageFilter::Any => {}
        EventImageFilter::WithImage => sql.push_str(" AND e.canonical_attachment_id IS NOT NULL"),
        EventImageFilter::WithoutImage => sql.push_str(" AND e.canonical_attachment_id IS NULL"),
    }
    if let Some(text) = &query.text {
        sql.push_str(&format!(
            " AND EXISTS (
                 SELECT 1 FROM recording_event_search_terms AS t
                 WHERE t.event_id = e.id
                   AND t.normalized_value >= ?{} AND t.normalized_value < ?{}
             )",
            params.len() + 1,
            params.len() + 2,
        ));
        params.push(turso::Value::Text(text.clone()));
        params.push(turso::Value::Text(format!("{text}\u{10ffff}")));
    }
    workflow::append_filter(query.workflow.as_ref(), &mut sql, &mut params)?;
    let workflow_counts =
        workflow::counts(connection, query.workflow.as_ref(), &sql, &params).await?;
    if let (Some(last_start_time_ms), Some(last_event_id)) = (last_start_time_ms, last_event_id) {
        sql.push_str(&format!(
            " AND (
                 e.start_time_ms < ?{}
                 OR (e.start_time_ms = ?{} AND e.id > ?{})
             )",
            params.len() + 1,
            params.len() + 2,
            params.len() + 3,
        ));
        params.push(turso::Value::Integer(last_start_time_ms));
        params.push(turso::Value::Integer(last_start_time_ms));
        params.push(turso::Value::Text(last_event_id));
    }
    sql.push_str(&format!(
        " ORDER BY e.start_time_ms DESC, e.id LIMIT ?{}",
        params.len() + 1
    ));
    params.push(turso::Value::Integer(i64::from(query.page_size) + 1));

    let mut rows = connection
        .query(
            format!("SELECT {EVENT_SEARCH_COLUMNS} {sql}"),
            turso::params_from_iter(params),
        )
        .await?;
    let mut hits = Vec::with_capacity(query.page_size as usize);
    let mut has_more = false;
    while let Some(row) = rows.next().await? {
        if hits.len() == query.page_size as usize {
            has_more = true;
            break;
        }
        hits.push(event_search_hit(
            &row,
            None,
            query.preview_before_ms,
            query.preview_after_ms,
        )?);
    }
    workflow::hydrate(connection, query.workflow.as_ref(), &mut hits).await?;
    if query.include_preview_keyframes {
        attach_default_previews(connection, &mut hits, &query.stream_id).await?;
    }
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;
    let next_page_token = has_more
        .then(|| {
            let last = hits
                .last()
                .ok_or_else(|| anyhow::anyhow!("event search page has no cursor row"))?;
            encode_search_cursor(&EventSearchCursor::Metadata {
                fingerprint,
                event_snapshot_rowid,
                search_revision,
                last_start_time_ms: last.start_time_ms,
                last_event_id: last.event_id.clone(),
            })
        })
        .transpose()?;
    Ok(EventSearchPage {
        hits,
        next_page_token,
        candidates_truncated: false,
        workflow_counts,
        normalized_summary: None,
        semantic_summary: None,
        diagnostics: None,
    })
}

fn append_zone_filter(
    sql: &mut String,
    zones: &[String],
    include_missing_zone: bool,
    params: &mut Vec<turso::Value>,
) {
    if zones.is_empty() && !include_missing_zone {
        return;
    }
    let mut clauses = Vec::new();
    if !zones.is_empty() {
        let placeholders: Vec<String> = zones
            .iter()
            .map(|value| {
                params.push(turso::Value::Text(value.clone()));
                format!("?{}", params.len())
            })
            .collect();
        clauses.push(format!(
            "lower(trim(e.zone)) IN ({})",
            placeholders.join(",")
        ));
    }
    if include_missing_zone {
        clauses.push("(e.zone IS NULL OR trim(e.zone) = '')".to_owned());
    }
    sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
}

fn append_confidence_band_filter(
    sql: &mut String,
    bands: &[crate::storage::analytics::ConfidenceBand],
) {
    if bands.is_empty() {
        return;
    }
    let mut clauses = Vec::with_capacity(bands.len());
    for band in bands {
        let expr = match band {
            crate::storage::analytics::ConfidenceBand::Unknown => {
                "(e.confidence IS NULL OR e.confidence < 0.0 OR e.confidence > 1.0)"
            }
            crate::storage::analytics::ConfidenceBand::Low => {
                "(e.confidence >= 0.0 AND e.confidence < 0.5)"
            }
            crate::storage::analytics::ConfidenceBand::Medium => {
                "(e.confidence >= 0.5 AND e.confidence < 0.8)"
            }
            crate::storage::analytics::ConfidenceBand::High => {
                "(e.confidence >= 0.8 AND e.confidence <= 1.0)"
            }
        };
        clauses.push(expr);
    }
    sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
}

fn append_text_filter(
    sql: &mut String,
    column: &str,
    values: &[String],
    params: &mut Vec<turso::Value>,
) {
    if values.is_empty() {
        return;
    }
    sql.push_str(" AND ");
    sql.push_str(column);
    sql.push_str(" IN (");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        sql.push_str(&format!("?{}", params.len() + 1));
        params.push(turso::Value::Text(value.clone()));
    }
    sql.push(')');
}

async fn search_event_text(
    connection: &turso::Connection,
    query: EventTextSearchQuery,
) -> anyhow::Result<EventSearchPage> {
    workflow::snapshot(connection, search_event_text_snapshot(connection, query)).await
}

async fn search_event_text_snapshot(
    connection: &turso::Connection,
    query: EventTextSearchQuery,
) -> anyhow::Result<EventSearchPage> {
    let fingerprint = text_search_fingerprint(&query);
    let cursor = query
        .page_token
        .as_deref()
        .map(decode_search_cursor)
        .transpose()?;
    let (event_snapshot_rowid, search_revision, last_start_time_ms, last_event_id) = match cursor {
        Some(EventSearchCursor::Text {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            search_revision,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            search_revision,
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the text query"),
        None => {
            let search_revision = maximum_search_revision(connection).await?;
            (
                maximum_rowid(connection, "recording_events").await?,
                search_revision,
                None,
                None,
            )
        }
    };
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;
    let prefix_end = format!("{}\u{10ffff}", query.query);
    let field = query.field.map(|field| field.as_str().to_owned());
    let include_event_text = i64::from(query.field == Some(crate::storage::EventSearchField::Text));
    let source_id = query.source_id;
    let mut sql = String::from(
        "FROM recording_events AS e
             WHERE EXISTS (SELECT 1 FROM recording_event_search_terms AS t
               WHERE t.event_id = e.id AND t.normalized_value >= ?1 AND t.normalized_value < ?2
               AND (?3 IS NULL OR t.field = ?4 OR (?5 = 1 AND t.field = 'event_text'))
             )
               AND (?6 IS NULL OR e.camera_id = ?7)
                   AND (e.stream IS NULL OR e.stream = ?8)
                   AND e.start_time_ms < ?10
                   AND COALESCE(e.end_time_ms, e.start_time_ms + 1) > ?9
                         AND e.rowid <= ?11",
    );
    let mut params = turso::params![
        query.query,
        prefix_end,
        field.clone(),
        field,
        include_event_text,
        source_id.clone(),
        source_id,
        query.stream_id.clone(),
        query.start_time_ms,
        query.end_time_ms,
        event_snapshot_rowid,
    ]
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    workflow::append_filter(query.workflow.as_ref(), &mut sql, &mut params)?;
    let workflow_counts =
        workflow::counts(connection, query.workflow.as_ref(), &sql, &params).await?;
    let cursor_parameter = params.len() + 1;
    sql.push_str(&format!(
        " AND (?{cursor_parameter} IS NULL OR e.start_time_ms < ?{cursor_parameter}
        OR (e.start_time_ms = ?{cursor_parameter} AND e.id > ?{}))
        ORDER BY e.start_time_ms DESC, e.id LIMIT ?{}",
        cursor_parameter + 1,
        cursor_parameter + 2
    ));
    params.extend(
        turso::params![
            last_start_time_ms,
            last_event_id,
            i64::from(query.page_size) + 1
        ]
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?,
    );
    let mut rows = connection
        .query(
            format!("SELECT {EVENT_SEARCH_COLUMNS} {sql}"),
            turso::params_from_iter(params),
        )
        .await?;
    let mut hits = Vec::with_capacity(query.page_size as usize);
    let mut has_more = false;
    while let Some(row) = rows.next().await? {
        if hits.len() == query.page_size as usize {
            has_more = true;
            break;
        }
        hits.push(event_search_hit(
            &row,
            None,
            query.preview_before_ms,
            query.preview_after_ms,
        )?);
    }
    attach_default_previews(connection, &mut hits, &query.stream_id).await?;
    workflow::hydrate(connection, query.workflow.as_ref(), &mut hits).await?;
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;
    let next_page_token = has_more
        .then(|| {
            let last = hits
                .last()
                .ok_or_else(|| anyhow::anyhow!("event search page has no cursor row"))?;
            encode_search_cursor(&EventSearchCursor::Text {
                fingerprint,
                event_snapshot_rowid,
                search_revision,
                last_start_time_ms: last.start_time_ms,
                last_event_id: last.event_id.clone(),
            })
        })
        .transpose()?;
    Ok(EventSearchPage {
        hits,
        next_page_token,
        candidates_truncated: false,
        workflow_counts,
        normalized_summary: None,
        semantic_summary: None,
        diagnostics: None,
    })
}

async fn search_event_semantic(
    connection: &turso::Connection,
    query: EventSemanticSearchQuery,
) -> anyhow::Result<EventSearchPage> {
    workflow::snapshot(
        connection,
        search_event_semantic_snapshot(connection, query),
    )
    .await
}

async fn search_event_semantic_snapshot(
    connection: &turso::Connection,
    query: EventSemanticSearchQuery,
) -> anyhow::Result<EventSearchPage> {
    let fingerprint = semantic_search_fingerprint(&query);
    let cursor = query
        .page_token
        .as_deref()
        .map(decode_search_cursor)
        .transpose()?;
    let (
        event_snapshot_rowid,
        embedding_snapshot_rowid,
        search_revision,
        last_distance,
        last_start_time_ms,
        last_event_id,
    ) = match cursor {
        Some(EventSearchCursor::Semantic {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            embedding_snapshot_rowid,
            search_revision,
            last_distance_bits,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            embedding_snapshot_rowid,
            search_revision,
            Some(f64::from_bits(last_distance_bits)),
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the semantic query"),
        None => {
            let search_revision = maximum_search_revision(connection).await?;
            (
                maximum_rowid(connection, "recording_events").await?,
                maximum_rowid(connection, "recording_event_embeddings").await?,
                search_revision,
                None,
                None,
                None,
            )
        }
    };
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;
    let dimensions = i64::try_from(query.embedding.values.len())?;
    let encoded = serde_json::to_string(&query.embedding.values)?;
    let source_id = query.source_id;
    // A legacy embedding without a revision is valid only for an event that has never changed.
    let mut from_sql = String::from(
        "FROM recording_event_embeddings AS s JOIN recording_events AS e ON e.id = s.event_id
         WHERE COALESCE(s.event_revision, 1) = e.revision
             AND s.model_id = ?2 AND s.model_version = '' AND s.dimensions = ?3 AND (?4 IS NULL OR e.camera_id = ?5)
             AND (e.stream IS NULL OR e.stream = ?6) AND e.start_time_ms < ?8
             AND COALESCE(e.end_time_ms, e.start_time_ms + 1) > ?7
             AND e.rowid <= ?9 AND s.rowid <= ?10",
    );
    let mut params = turso::params![
        encoded,
        query.embedding.model_id.clone(),
        dimensions,
        source_id.clone(),
        source_id,
        query.stream_id.clone(),
        query.start_time_ms,
        query.end_time_ms,
        event_snapshot_rowid,
        embedding_snapshot_rowid,
    ]
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    workflow::append_filter(query.workflow.as_ref(), &mut from_sql, &mut params)?;
    let workflow_counts =
        workflow::counts(connection, query.workflow.as_ref(), &from_sql, &params).await?;
    let candidates_truncated =
        semantic_candidates_truncated(connection, &from_sql, &params).await?;
    let distance_parameter = params.len() + 1;
    let time_parameter = distance_parameter + 1;
    let id_parameter = distance_parameter + 2;
    let limit_parameter = distance_parameter + 3;
    params.extend(
        turso::params![
            last_distance,
            last_start_time_ms,
            last_event_id,
            i64::from(query.page_size) + 1
        ]
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?,
    );
    let sql = format!(
        "WITH candidates AS (
                 SELECT {EVENT_SEARCH_COLUMNS}, s.embedding
                                 {from_sql}
                                 ORDER BY e.start_time_ms DESC, e.id
                                 LIMIT {MAX_SEMANTIC_CANDIDATES}
                         ),
                         scored AS (
                                 SELECT id, camera_id, stream, source, kind, start_time_ms,
                                     end_time_ms, confidence, bbox_json, zone,
                                     thumbnail_filename, revision, bbox_attachment_id,
                                     attachments_json, canonical_attachment_id, icon_key,
                                     rejected_icon_key, text,
                                     vector_distance_cos(embedding, vector32(?1)) AS distance
                                 FROM candidates
                         )
                            SELECT id, camera_id, stream, source, kind, start_time_ms,
                                end_time_ms, confidence, bbox_json, zone,
                                thumbnail_filename, revision, bbox_attachment_id,
                                attachments_json, canonical_attachment_id, icon_key,
                                rejected_icon_key, text, distance
                         FROM scored
                            WHERE ?{distance_parameter} IS NULL
                                OR distance > ?{distance_parameter}
                                OR (distance = ?{distance_parameter} AND start_time_ms < ?{time_parameter})
                                OR (distance = ?{distance_parameter} AND start_time_ms = ?{time_parameter} AND id > ?{id_parameter})
                         ORDER BY distance, start_time_ms DESC, id
                            LIMIT ?{limit_parameter}"
    );
    let mut rows = connection
        .query(sql, turso::params_from_iter(params))
        .await?;
    let mut hits = Vec::with_capacity(query.page_size as usize);
    let mut has_more = false;
    while let Some(row) = rows.next().await? {
        if hits.len() == query.page_size as usize {
            has_more = true;
            break;
        }
        let distance = row.get::<f64>(18)?;
        hits.push(event_search_hit(
            &row,
            Some(distance),
            query.preview_before_ms,
            query.preview_after_ms,
        )?);
    }
    attach_default_previews(connection, &mut hits, &query.stream_id).await?;
    workflow::hydrate(connection, query.workflow.as_ref(), &mut hits).await?;
    ensure_search_snapshot_current(connection, search_revision, event_snapshot_rowid).await?;
    let next_page_token = has_more
        .then(|| {
            let last = hits
                .last()
                .ok_or_else(|| anyhow::anyhow!("event search page has no cursor row"))?;
            let distance = last
                .semantic_distance
                .ok_or_else(|| anyhow::anyhow!("semantic search result has no distance"))?;
            encode_search_cursor(&EventSearchCursor::Semantic {
                fingerprint,
                event_snapshot_rowid,
                embedding_snapshot_rowid,
                search_revision,
                last_distance_bits: distance.to_bits(),
                last_start_time_ms: last.start_time_ms,
                last_event_id: last.event_id.clone(),
            })
        })
        .transpose()?;
    let semantic_summary = Some(EventSearchSemanticSummary {
        model_id: query.embedding.model_id,
        model_version: String::new(),
        producer_id: "unknown".to_owned(),
        dimensions: u32::try_from(query.embedding.values.len()).unwrap_or(u32::MAX),
        score_interpretation: "cosine_similarity_higher_is_closer".to_owned(),
        minimum_score: None,
        searched_start_time_ms: query.start_time_ms,
        searched_end_time_ms: query.end_time_ms,
        candidate_count: u64::try_from(hits.len()).unwrap_or(u64::MAX),
        candidates_truncated,
    });
    Ok(EventSearchPage {
        hits,
        next_page_token,
        candidates_truncated,
        workflow_counts,
        normalized_summary: None,
        semantic_summary,
        diagnostics: None,
    })
}

async fn semantic_candidates_truncated(
    connection: &turso::Connection,
    from_sql: &str,
    params: &[turso::Value],
) -> anyhow::Result<bool> {
    let sql = format!(
        "SELECT COUNT(*)
             FROM (
                 SELECT 1 {from_sql}
                 LIMIT {}
             )",
        MAX_SEMANTIC_CANDIDATES + 1,
    );
    let mut rows = connection
        .query(sql, turso::params_from_iter(params.iter().cloned()))
        .await?;
    let count = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("semantic candidate count returned no row"))?
        .get::<i64>(0)?;
    Ok(count > MAX_SEMANTIC_CANDIDATES)
}

fn metadata_search_fingerprint(query: &EventMetadataQuery) -> String {
    let mut hasher = Sha256::new();
    update_search_fingerprint(&mut hasher, b"metadata");
    if let Some(workflow) = &query.workflow {
        update_search_fingerprint(&mut hasher, workflow.fingerprint().as_bytes());
    }
    for event_id in &query.event_ids {
        update_search_fingerprint(&mut hasher, event_id.as_bytes());
    }
    update_search_fingerprint(&mut hasher, b"source_ids");
    for source_id in &query.source_ids {
        update_search_fingerprint(&mut hasher, source_id.as_bytes());
    }
    update_search_fingerprint(&mut hasher, b"event_types");
    for event_type in &query.event_types {
        update_search_fingerprint(&mut hasher, event_type.as_bytes());
    }
    update_search_fingerprint(&mut hasher, b"origins");
    for origin in &query.origins {
        update_search_fingerprint(&mut hasher, origin.as_str().as_bytes());
    }
    update_search_fingerprint(&mut hasher, b"zones");
    for zone in &query.zones {
        update_search_fingerprint(&mut hasher, zone.as_bytes());
    }
    update_search_fingerprint(&mut hasher, &[u8::from(query.include_missing_zone)]);
    update_search_fingerprint(
        &mut hasher,
        &query
            .minimum_confidence
            .map(f64::to_bits)
            .unwrap_or_default()
            .to_le_bytes(),
    );
    update_search_fingerprint(&mut hasher, b"confidence_bands");
    for band in &query.confidence_bands {
        update_search_fingerprint(&mut hasher, band.as_str().as_bytes());
    }
    let image = match query.image {
        EventImageFilter::Any => b"any".as_slice(),
        EventImageFilter::WithImage => b"with".as_slice(),
        EventImageFilter::WithoutImage => b"without".as_slice(),
    };
    update_search_fingerprint(&mut hasher, image);
    update_search_fingerprint(
        &mut hasher,
        query.text.as_deref().unwrap_or_default().as_bytes(),
    );
    update_search_fingerprint(&mut hasher, query.stream_id.as_bytes());
    update_search_fingerprint(&mut hasher, &query.start_time_ms.to_le_bytes());
    update_search_fingerprint(&mut hasher, &query.end_time_ms.to_le_bytes());
    update_search_fingerprint(&mut hasher, &query.preview_before_ms.to_le_bytes());
    update_search_fingerprint(&mut hasher, &query.preview_after_ms.to_le_bytes());
    update_search_fingerprint(&mut hasher, &query.page_size.to_le_bytes());
    encode_lower_hex(hasher.finalize())
}

fn text_search_fingerprint(query: &EventTextSearchQuery) -> String {
    let workflow = query
        .workflow
        .as_ref()
        .map(workflow::Query::fingerprint)
        .unwrap_or_default();
    search_fingerprint(&[
        b"text",
        workflow.as_bytes(),
        query.query.as_bytes(),
        query
            .field
            .map_or(b"".as_slice(), |field| field.as_str().as_bytes()),
        query.source_id.as_deref().unwrap_or_default().as_bytes(),
        query.stream_id.as_bytes(),
        &query.start_time_ms.to_le_bytes(),
        &query.end_time_ms.to_le_bytes(),
        &query.preview_before_ms.to_le_bytes(),
        &query.preview_after_ms.to_le_bytes(),
        &query.page_size.to_le_bytes(),
    ])
}

fn semantic_search_fingerprint(query: &EventSemanticSearchQuery) -> String {
    let workflow = query
        .workflow
        .as_ref()
        .map(workflow::Query::fingerprint)
        .unwrap_or_default();
    let embedding_bytes = query
        .embedding
        .values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect::<Vec<_>>();
    search_fingerprint(&[
        b"semantic",
        workflow.as_bytes(),
        query.embedding.model_id.as_bytes(),
        &embedding_bytes,
        query.source_id.as_deref().unwrap_or_default().as_bytes(),
        query.stream_id.as_bytes(),
        &query.start_time_ms.to_le_bytes(),
        &query.end_time_ms.to_le_bytes(),
        &query.preview_before_ms.to_le_bytes(),
        &query.preview_after_ms.to_le_bytes(),
        &query.page_size.to_le_bytes(),
    ])
}

fn search_fingerprint(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        update_search_fingerprint(&mut hasher, part);
    }
    encode_lower_hex(hasher.finalize())
}

fn update_search_fingerprint(hasher: &mut Sha256, part: &[u8]) {
    hasher.update(u64::try_from(part.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(part);
}

fn encode_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(HEX[(byte >> 4) as usize]));
        output.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    output
}

fn encode_search_cursor(cursor: &EventSearchCursor) -> anyhow::Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor)?))
}

fn decode_search_cursor(token: &str) -> anyhow::Result<EventSearchCursor> {
    if token.is_empty() || token.len() > MAX_SEARCH_PAGE_TOKEN_BYTES {
        anyhow::bail!("event search page token has an invalid length");
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| anyhow::anyhow!("event search page token is invalid"))?;
    serde_json::from_slice(&decoded)
        .map_err(|_| anyhow::anyhow!("event search page token is invalid"))
}

async fn maximum_rowid(connection: &turso::Connection, table: &str) -> anyhow::Result<i64> {
    let sql = match table {
        "recording_events" => "SELECT COALESCE(MAX(rowid), 0) FROM recording_events",
        "recording_event_embeddings" => {
            "SELECT COALESCE(MAX(rowid), 0) FROM recording_event_embeddings"
        }
        _ => anyhow::bail!("unsupported event search snapshot table"),
    };
    let mut rows = connection.query(sql, ()).await?;
    rows.next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("event search snapshot query returned no row"))?
        .get(0)
        .map_err(Into::into)
}

async fn maximum_search_revision(connection: &turso::Connection) -> anyhow::Result<i64> {
    let mut rows = connection
        .query(
            "SELECT revision FROM recording_event_search_state WHERE id = 1",
            (),
        )
        .await?;
    rows.next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("event search revision query returned no row"))?
        .get(0)
        .map_err(Into::into)
}

async fn ensure_search_snapshot_current(
    connection: &turso::Connection,
    search_revision: i64,
    event_snapshot_rowid: i64,
) -> anyhow::Result<()> {
    let mut rows = connection
        .query(
            "SELECT EXISTS (
                 SELECT 1 FROM recording_events
                 WHERE search_revision > ?1 AND rowid <= ?2
             )",
            turso::params![search_revision, event_snapshot_rowid],
        )
        .await?;
    let changed = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("event search revision check returned no row"))?
        .get::<i64>(0)?
        != 0;
    if changed {
        anyhow::bail!("event search snapshot changed; restart the query");
    }
    Ok(())
}

fn event_search_hit(
    row: &turso::Row,
    semantic_distance: Option<f64>,
    preview_before_ms: u64,
    preview_after_ms: u64,
) -> anyhow::Result<EventSearchHit> {
    let event = event_from_row(row, false)?;
    let text = row.get(17)?;
    let canonical_attachment = event.canonical_attachment().cloned();
    let attachments = event.attachments.clone();
    let image_available = event.canonical_image_available();
    let preview_start_ms = event
        .start_time_ms
        .saturating_sub(i64::try_from(preview_before_ms).unwrap_or(i64::MAX));
    let requested_end_ms = event
        .end_time_ms
        .unwrap_or(event.start_time_ms)
        .saturating_add(i64::try_from(preview_after_ms).unwrap_or(i64::MAX));
    let preview_end_ms = requested_end_ms.min(preview_start_ms.saturating_add(60_000));
    Ok(EventSearchHit {
        event_id: event.id,
        revision: event.revision,
        source_id: event.camera_id,
        event_type: event.kind,
        origin: event.source,
        start_time_ms: event.start_time_ms,
        end_time_ms: event.end_time_ms,
        confidence: event.confidence,
        bbox: event.bbox,
        zone: event.zone,
        text,
        has_image_attachment: canonical_attachment.is_some(),
        canonical_attachment,
        attachments,
        thumbnail_filename: event.thumbnail_filename,
        image_available,
        icon_key: event.icon_key,
        rejected_icon_key: event.rejected_icon_key,
        bbox_attachment_id: event.bbox_attachment_id,
        score: semantic_distance.map(|distance| 1.0 - distance),
        semantic_distance,
        preview_start_ms,
        preview_end_ms,
        keyframes: Vec::new(),
        keyframes_truncated: requested_end_ms > preview_end_ms,
        workflow: None,
    })
}

async fn resolve_event_preview_batch(
    connection: &turso::Connection,
    requests: Vec<EventPreviewRequest>,
) -> anyhow::Result<Vec<EventPreviewResolution>> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let mut values = String::new();
    let mut params = Vec::<turso::Value>::with_capacity(requests.len() * 8);
    for (index, request) in requests.iter().enumerate() {
        if index > 0 {
            values.push(',');
        }
        values.push_str("(?, ?, ?, ?, ?, ?, ?, ?)");
        params.extend([
            turso::Value::Integer(i64::try_from(index)?),
            turso::Value::Text(request.event_id.clone()),
            turso::Value::Text(request.source_id.clone()),
            turso::Value::Text(request.stream_id.clone()),
            turso::Value::Text(request.recording_stream_id.clone()),
            turso::Value::Integer(request.event_time_ms),
            turso::Value::Integer(request.start_time_ms),
            turso::Value::Integer(request.end_time_ms),
        ]);
    }
    let sql = format!(
        "WITH requested(
                         request_index, event_id, source_id, stream_id, recording_stream_id,
                         event_time_ms, start_time_ms, end_time_ms
                 ) AS (VALUES {values}),
                 candidates AS (
                         SELECT q.request_index, q.event_id, q.stream_id, q.event_time_ms,
                                        r.id AS recording_id, f.sequence, f.start_ms, r.path,
                                        k.byte_offset, k.byte_len
                         FROM requested AS q
                         JOIN recording_files AS r
                             ON r.source_id = q.source_id
                            AND r.logical_stream_id = q.stream_id
                         JOIN recording_fragments AS f ON f.recording_id = r.id
                         JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                         WHERE f.start_ms < q.end_time_ms
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
                             AND f.start_ms + f.duration_ms > q.start_time_ms
                         UNION ALL
                         SELECT q.request_index, q.event_id, q.stream_id, q.event_time_ms,
                                        r.id AS recording_id, f.sequence, f.start_ms, r.path,
                                        k.byte_offset, k.byte_len
                         FROM requested AS q
                         JOIN recording_files AS r
                             ON r.source_id IS NULL
                            AND r.stream_id = q.recording_stream_id
                         JOIN recording_fragments AS f ON f.recording_id = r.id
                         JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                         WHERE f.start_ms < q.end_time_ms
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
                             AND f.start_ms + f.duration_ms > q.start_time_ms
                 ),
                 ranked AS (
                         SELECT candidates.*,
                                        ROW_NUMBER() OVER (
                                                PARTITION BY request_index
                                                ORDER BY start_ms, recording_id, sequence
                                        ) AS rank
                         FROM candidates
                 )
         SELECT request_index, event_id, stream_id, event_time_ms,
                recording_id, sequence, start_ms, path, byte_offset, byte_len, rank
         FROM ranked
         WHERE rank <= 65
         ORDER BY request_index, rank"
    );
    let mut rows = connection
        .query(sql, turso::params_from_iter(params))
        .await?;
    let mut resolutions = requests
        .into_iter()
        .map(|request| EventPreviewResolution {
            event_id: request.event_id,
            keyframes: Vec::new(),
            truncated: false,
        })
        .collect::<Vec<_>>();
    while let Some(row) = rows.next().await? {
        let request_index = usize::try_from(row.get::<i64>(0)?)?;
        let resolution = resolutions
            .get_mut(request_index)
            .ok_or_else(|| anyhow::anyhow!("preview query returned an invalid request index"))?;
        let rank = row.get::<i64>(10)?;
        if rank > 64 {
            resolution.truncated = true;
            continue;
        }
        resolution.keyframes.push(EventKeyframeLocation {
            event_id: row.get(1)?,
            stream_id: row.get(2)?,
            event_time_ms: row.get(3)?,
            recording_id: row.get(4)?,
            fragment_sequence: to_u64(row.get(5)?, "preview fragment sequence")?,
            fragment_start_ms: row.get(6)?,
            path: row.get(7)?,
            byte_offset: to_u64(row.get(8)?, "preview keyframe byte offset")?,
            byte_len: to_u64(row.get(9)?, "preview keyframe byte length")?,
            archive: None,
        });
    }
    drop(rows);
    let mut archives: BTreeMap<String, Option<archive_playback::ArchiveRead>> = BTreeMap::new();
    for resolution in &mut resolutions {
        for keyframe in &mut resolution.keyframes {
            let archive = if let Some(cached) = archives.get(&keyframe.recording_id) {
                cached.clone()
            } else {
                let archive = archive_playback::read(connection, &keyframe.recording_id).await?;
                archives.insert(keyframe.recording_id.clone(), archive.clone());
                archive
            };
            keyframe.archive = archive;
        }
    }
    Ok(resolutions)
}

async fn attach_default_previews(
    connection: &turso::Connection,
    hits: &mut [EventSearchHit],
    stream_id: &str,
) -> anyhow::Result<()> {
    let requests = hits
        .iter()
        .map(|hit| EventPreviewRequest {
            event_id: hit.event_id.clone(),
            source_id: hit.source_id.clone(),
            stream_id: stream_id.to_owned(),
            recording_stream_id: format!("{}/{stream_id}", hit.source_id),
            event_time_ms: hit.start_time_ms,
            start_time_ms: hit.preview_start_ms,
            end_time_ms: hit.preview_end_ms,
        })
        .collect();
    for (hit, resolution) in hits
        .iter_mut()
        .zip(resolve_event_preview_batch(connection, requests).await?)
    {
        if hit.event_id != resolution.event_id {
            anyhow::bail!("event preview resolution order changed");
        }
        hit.keyframes = resolution.keyframes;
        hit.keyframes_truncated |= resolution.truncated;
    }
    Ok(())
}

async fn resolve_media_object(
    connection: &turso::Connection,
    source_id: &str,
    logical_stream_id: &str,
    legacy_recording_stream_id: Option<&str>,
    recording_id: &str,
    fragment_sequence: u64,
) -> anyhow::Result<Option<CatalogMediaObjectLocation>> {
    let mut rows = connection
        .query(
            "SELECT r.id, f.sequence, r.path, r.init_offset, r.init_len,
                    f.byte_offset, f.byte_len, k.byte_offset, k.byte_len
             FROM recording_files AS r
             JOIN recording_fragments AS f ON f.recording_id = r.id
             JOIN recording_keyframes AS k
               ON k.recording_id = f.recording_id
              AND k.fragment_sequence = f.sequence
             WHERE r.id = ?1 AND f.sequence = ?2
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND (
                   (r.source_id = ?3 AND r.logical_stream_id = ?4)
                   OR (
                       r.source_id IS NULL
                       AND (r.logical_stream_id IS NULL OR r.logical_stream_id = ?4)
                       AND ?5 IS NOT NULL
                       AND r.stream_id = ?6
                   )
               )",
            turso::params![
                recording_id,
                to_i64(fragment_sequence, "media object fragment sequence")?,
                source_id,
                logical_stream_id,
                legacy_recording_stream_id,
                legacy_recording_stream_id,
            ],
        )
        .await?;
    let mut object = rows
        .next()
        .await?
        .map(|row| {
            Ok::<CatalogMediaObjectLocation, anyhow::Error>(CatalogMediaObjectLocation {
                recording_id: row.get(0)?,
                fragment_sequence: to_u64(row.get(1)?, "media object fragment sequence")?,
                path: row.get(2)?,
                initialization_offset: to_u64(row.get(3)?, "initialization byte offset")?,
                initialization_len: to_u64(row.get(4)?, "initialization byte length")?,
                fragment_offset: to_u64(row.get(5)?, "fragment byte offset")?,
                fragment_len: to_u64(row.get(6)?, "fragment byte length")?,
                keyframe_offset: to_u64(row.get(7)?, "keyframe byte offset")?,
                keyframe_len: to_u64(row.get(8)?, "keyframe byte length")?,
                archive: None,
            })
        })
        .transpose()?;
    drop(rows);
    if let Some(object) = &mut object {
        object.archive = archive_playback::read(connection, &object.recording_id).await?;
    }
    Ok(object)
}

async fn resolve_scrub_keyframe(
    connection: &turso::Connection,
    source_id: &str,
    logical_stream_id: &str,
    recording_stream_id: &str,
    requested_time_ms: i64,
) -> anyhow::Result<Option<CatalogScrubKeyframe>> {
    let lookup_end = requested_time_ms
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("scrub media time overflowed"))?;
    let mut rows = connection
        .query(
            "SELECT r.id, f.sequence, f.start_ms, r.finalized, r.path, r.init_offset, r.init_len,
                    f.byte_offset, f.byte_len, k.byte_offset, k.byte_len
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             JOIN recording_keyframes AS k
               ON k.recording_id = f.recording_id
              AND k.fragment_sequence = f.sequence
             WHERE r.stream_id = ?1
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND f.start_ms < ?3
               AND f.start_ms + f.duration_ms > ?2
               AND (
                   (r.source_id = ?4 AND r.logical_stream_id = ?5)
                   OR (
                       r.source_id IS NULL
                       AND (r.logical_stream_id IS NULL OR r.logical_stream_id = ?5)
                   )
               )
             ORDER BY f.start_ms DESC, f.sequence DESC
             LIMIT 1",
            turso::params![
                recording_stream_id,
                requested_time_ms,
                lookup_end,
                source_id,
                logical_stream_id,
            ],
        )
        .await?;
    let mut resolved = rows
        .next()
        .await?
        .map(|row| {
            Ok::<CatalogScrubKeyframe, anyhow::Error>(CatalogScrubKeyframe {
                fragment_start_ms: row.get(2)?,
                finalized: row.get::<i64>(3)? != 0,
                location: CatalogMediaObjectLocation {
                    recording_id: row.get(0)?,
                    fragment_sequence: to_u64(row.get(1)?, "scrub keyframe fragment sequence")?,
                    path: row.get(4)?,
                    initialization_offset: to_u64(row.get(5)?, "initialization byte offset")?,
                    initialization_len: to_u64(row.get(6)?, "initialization byte length")?,
                    fragment_offset: to_u64(row.get(7)?, "fragment byte offset")?,
                    fragment_len: to_u64(row.get(8)?, "fragment byte length")?,
                    keyframe_offset: to_u64(row.get(9)?, "keyframe byte offset")?,
                    keyframe_len: to_u64(row.get(10)?, "keyframe byte length")?,
                    archive: None,
                },
            })
        })
        .transpose()?;
    drop(rows);
    if let Some(resolved) = &mut resolved {
        resolved.location.archive =
            archive_playback::read(connection, &resolved.location.recording_id).await?;
    }
    Ok(resolved)
}

async fn catalog_stats(connection: &turso::Connection) -> anyhow::Result<CatalogStats> {
    // ponytail: Fold 12 full scans into four single-pass aggregate derived tables.
    let mut rows = connection
        .query(
            "SELECT
                 files.recording_files,
                 files.finalized_files,
                 files.active_files,
                 files.protected_files,
                 bytes.recording_bytes,
                 frags.fragments,
                 frags.fragment_bytes,
                 events.events,
                 events.open_events,
                 events.event_thumbnails,
                 frags.oldest_recording_at_ms,
                 frags.newest_recording_at_ms
             FROM (
                 SELECT
                     COUNT(*) AS recording_files,
                     COALESCE(SUM(CASE WHEN finalized = 1 THEN 1 ELSE 0 END), 0) AS finalized_files,
                     COALESCE(SUM(CASE WHEN finalized = 0 THEN 1 ELSE 0 END), 0) AS active_files,
                     COALESCE(SUM(CASE WHEN protected = 1 THEN 1 ELSE 0 END), 0) AS protected_files
                 FROM recording_files
             ) files
             CROSS JOIN (
                 SELECT COALESCE(SUM(file_bytes), 0) AS recording_bytes
                 FROM (
                     SELECT MAX(file_bytes) AS file_bytes
                     FROM recording_files
                     WHERE finalized = 1
                     GROUP BY COALESCE(file_identity, 'path:' || path)
                 )
             ) bytes
             CROSS JOIN (
                 SELECT
                     COUNT(*) AS fragments,
                     COALESCE(SUM(byte_len), 0) AS fragment_bytes,
                     MIN(start_ms) AS oldest_recording_at_ms,
                     MAX(start_ms + duration_ms) AS newest_recording_at_ms
                 FROM recording_fragments
             ) frags
             CROSS JOIN (
                 SELECT
                     COUNT(*) AS events,
                     COALESCE(SUM(CASE WHEN end_time_ms IS NULL THEN 1 ELSE 0 END), 0) AS open_events,
                     COALESCE(SUM(CASE WHEN thumbnail_filename IS NOT NULL THEN 1 ELSE 0 END), 0) AS event_thumbnails
                 FROM recording_events
             ) events",
            turso::params![],
        )
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("catalog statistics query returned no row"))?;
    Ok(CatalogStats {
        recording_files: to_u64(row.get(0)?, "recording file count")?,
        finalized_files: to_u64(row.get(1)?, "finalized recording count")?,
        active_files: to_u64(row.get(2)?, "active recording count")?,
        protected_files: to_u64(row.get(3)?, "protected recording count")?,
        recording_bytes: to_u64(row.get(4)?, "recording bytes")?,
        fragments: to_u64(row.get(5)?, "fragment count")?,
        fragment_bytes: to_u64(row.get(6)?, "fragment bytes")?,
        events: to_u64(row.get(7)?, "event count")?,
        open_events: to_u64(row.get(8)?, "open event count")?,
        event_thumbnails: to_u64(row.get(9)?, "event thumbnail count")?,
        oldest_recording_at_ms: row.get(10)?,
        newest_recording_at_ms: row.get(11)?,
    })
}

fn event_from_row(row: &turso::Row, protocol_metadata: bool) -> anyhow::Result<TimelineEvent> {
    let source = row.get::<String>(3)?;
    let source = EventSource::parse(&source)
        .ok_or_else(|| anyhow::anyhow!("unknown event source '{source}'"))?;
    let bbox_json = row.get::<Option<String>>(8)?;
    let bbox = bbox_json.as_deref().map(serde_json::from_str).transpose()?;
    let attachments_json = row.get::<String>(13)?;
    let attachments: Vec<EventAttachment> = serde_json::from_str(&attachments_json)?;
    let (text, payload) = if protocol_metadata {
        let payload_json = row.get::<Option<String>>(18)?;
        (
            row.get(17)?,
            payload_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
        )
    } else {
        (None, None)
    };
    Ok(TimelineEvent {
        id: row.get(0)?,
        revision: to_u64(row.get(11)?, "event revision")?,
        camera_id: row.get(1)?,
        stream: row.get(2)?,
        source,
        kind: row.get(4)?,
        start_time_ms: row.get(5)?,
        end_time_ms: row.get(6)?,
        confidence: row.get(7)?,
        bbox,
        bbox_attachment_id: row.get(12)?,
        zone: row.get(9)?,
        text,
        payload,
        attachments,
        canonical_attachment_id: row.get(14)?,
        icon_key: row.get(15)?,
        rejected_icon_key: row.get(16)?,
        thumbnail_filename: row.get(10)?,
    })
}

fn operational_event_from_row(row: &turso::Row) -> anyhow::Result<OperationalEvent> {
    let kind = row.get::<String>(3)?;
    let kind = OperationalEventKind::parse(&kind)
        .ok_or_else(|| anyhow::anyhow!("unknown operational event kind '{kind}'"))?;
    let severity = row.get::<String>(4)?;
    let severity = OperationalSeverity::parse(&severity)
        .ok_or_else(|| anyhow::anyhow!("unknown operational event severity '{severity}'"))?;
    let duration_ms = row
        .get::<Option<i64>>(8)?
        .map(|value| to_u64(value, "operational event duration"))
        .transpose()?;
    let affected_streams = serde_json::from_str(&row.get::<String>(11)?)?;
    Ok(OperationalEvent {
        id: row.get(0)?,
        key: OperationalEventKey {
            camera_id: row.get(1)?,
            stream_id: row.get(2)?,
            kind,
        },
        severity,
        revision: to_u64(row.get(5)?, "operational event revision")?,
        start_time_ms: row.get(6)?,
        end_time_ms: row.get(7)?,
        duration_ms,
        evidence: OperationalEvidence {
            cause: row.get(9)?,
            explanation: row.get(10)?,
            affected_streams,
            recording_interrupted: row.get::<i64>(12)? != 0,
            source: row.get(13)?,
        },
    })
}

fn to_i64(value: u64, name: &str) -> anyhow::Result<i64> {
    i64::try_from(value).map_err(|_| anyhow::anyhow!("{name} exceeds Turso INTEGER range"))
}

fn current_unix_time_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(unix)]
pub(crate) fn recording_file_identity(
    _path: &Path,
    metadata: &std::fs::Metadata,
) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    Some(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
pub(crate) fn recording_file_identity(
    path: &Path,
    _metadata: &std::fs::Metadata,
) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let file = std::fs::File::open(path).ok()?;
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns a valid handle for this call and `information` is writable storage.
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information).ok()?;
    }
    let file_index =
        u64::from(information.nFileIndexHigh) << 32 | u64::from(information.nFileIndexLow);
    Some(format!("{}:{file_index}", information.dwVolumeSerialNumber))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn recording_file_identity(
    _path: &Path,
    _metadata: &std::fs::Metadata,
) -> Option<String> {
    None
}

fn to_u64(value: i64, name: &str) -> anyhow::Result<u64> {
    u64::try_from(value).map_err(|_| anyhow::anyhow!("{name} is negative in the Turso catalog"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::storage::search::EventEmbedding;
    use bytes::Bytes;
    use std::io::BufWriter;

    pub(super) fn test_dir(name: &str) -> PathBuf {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-output")
            .join(name);
        if path.exists() {
            std::fs::remove_dir_all(&path).unwrap();
        }
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn catalog_persists_and_queries_fragments_by_stream_time() {
        let root = test_dir("turso-catalog");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-1".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("front-door".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: None,
                path: "front-door/main/recording-1.mp4".to_owned(),
                init_offset: 0,
                init_len: 512,
                finalized: false,
            })
            .unwrap();
        handle
            .insert_fragment(CatalogFragment {
                recording_id: "recording-1".to_owned(),
                sequence: 1,
                start_ms: 2_000,
                duration_ms: 2_000,
                byte_offset: 512,
                byte_len: 8_192,
                random_access: true,
            })
            .unwrap();

        let fragments = handle
            .fragments_in_range("front-door/main", 2_500, 3_000)
            .unwrap();
        assert_eq!(
            fragments,
            vec![CatalogFragment {
                recording_id: "recording-1".to_owned(),
                sequence: 1,
                start_ms: 2_000,
                duration_ms: 2_000,
                byte_offset: 512,
                byte_len: 8_192,
                random_access: true,
            }]
        );
        assert!(
            handle
                .fragments_in_range("back-yard/main", 2_500, 3_000)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            handle.stats().unwrap(),
            CatalogStats {
                recording_files: 1,
                finalized_files: 0,
                active_files: 1,
                protected_files: 0,
                recording_bytes: 0,
                fragments: 1,
                fragment_bytes: 8_192,
                events: 0,
                open_events: 0,
                event_thumbnails: 0,
                oldest_recording_at_ms: Some(2_000),
                newest_recording_at_ms: Some(4_000),
            }
        );

        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_snapshot_is_consistent_and_independent_from_later_writes() {
        let root = test_dir("turso-catalog-snapshot");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-before".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("front-door".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(2_000),
                path: "front-door/main/before.mp4".to_owned(),
                init_offset: 0,
                init_len: 512,
                finalized: true,
            })
            .unwrap();
        let snapshot_path = root.join("snapshot.db");

        handle
            .snapshot_to(&snapshot_path, 16 * 1024 * 1024)
            .unwrap();

        assert!(RecordingCatalog::open(&snapshot_path).is_err());
        let snapshot =
            pollster::block_on(turso::Builder::new_local(snapshot_path.to_str().unwrap()).build())
                .unwrap();
        let snapshot = snapshot.connect().unwrap();
        assert_eq!(
            pollster::block_on(catalog_stats(&snapshot))
                .unwrap()
                .recording_files,
            1
        );
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-after".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("front-door".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 3_000,
                ended_at_ms: Some(4_000),
                path: "front-door/main/after.mp4".to_owned(),
                init_offset: 0,
                init_len: 512,
                finalized: true,
            })
            .unwrap();
        assert_eq!(handle.stats().unwrap().recording_files, 2);
        assert_eq!(
            pollster::block_on(catalog_stats(&snapshot))
                .unwrap()
                .recording_files,
            1
        );
    }

    #[test]
    fn catalog_tracks_event_lifecycle_and_time_overlap() {
        let root = test_dir("turso-events");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        handle
            .insert_event(TimelineEvent {
                id: "event-1".to_owned(),
                revision: 1,
                camera_id: "front-door".to_owned(),
                stream: Some("sub".to_owned()),
                source: EventSource::Camera,
                kind: "motion".to_owned(),
                start_time_ms: 2_000,
                end_time_ms: None,
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "motion".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
            })
            .unwrap();
        handle.close_event("event-1", 4_000).unwrap();
        handle
            .attach_event_thumbnail("event-1", "event-1.jpg", 12)
            .unwrap();

        let events = handle.events_in_range("front-door", 2_500, 3_000).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].end_time_ms, Some(4_000));
        assert_eq!(events[0].revision, 3);
        assert_eq!(
            events[0].canonical_attachment_id.as_deref(),
            Some("thumbnail")
        );
        assert_eq!(events[0].attachments.len(), 1);
        assert_eq!(events[0].thumbnail_filename.as_deref(), Some("event-1.jpg"));
        assert_eq!(
            handle.event_by_id("event-1").unwrap(),
            events.first().cloned()
        );
        assert!(
            handle
                .events_in_range("front-door", 4_000, 5_000)
                .unwrap()
                .is_empty()
        );
        assert!(
            handle
                .events_in_range("back-yard", 2_500, 3_000)
                .unwrap()
                .is_empty()
        );
        handle.detach_event_thumbnail("event-1").unwrap();
        assert_eq!(
            handle
                .event_by_id("event-1")
                .unwrap()
                .and_then(|event| event.thumbnail_filename),
            None
        );

        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_revisions_persist_and_replace_canonical_presentation() {
        let root = test_dir("turso-event-presentation-revisions");
        let database_path = root.join("recordings.db");
        let catalog = RecordingCatalog::open(&database_path).unwrap();
        let handle = catalog.handle();
        let mut event = test_event("event-1", 2_000);
        event.source = EventSource::KeepPeek;
        event.bbox = Some([0.1, 0.2, 0.3, 0.4]);
        event.attachments = vec![
            EventAttachment {
                id: "snapshot-later".to_owned(),
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(20),
                ordinal: 4,
                timestamp_ms: Some(2_040),
                text: None,
            },
            EventAttachment {
                id: "story-explicit".to_owned(),
                attachment_type: "story-frame".to_owned(),
                content_type: "image/webp".to_owned(),
                byte_len: Some(10),
                ordinal: 0,
                timestamp_ms: Some(2_010),
                text: Some("first evidence".to_owned()),
            },
        ];
        event.canonical_attachment_id = Some("story-explicit".to_owned());
        event.bbox_attachment_id = Some("story-explicit".to_owned());
        event.icon_key = "<svg onload=alert(1)>".to_owned();
        event.text = Some("Person waiting at the porch".to_owned());
        event.payload = Some(serde_json::Map::from_iter([(
            "object_class".to_owned(),
            serde_json::Value::String("person".to_owned()),
        )]));
        handle.insert_event(event).unwrap();
        drop(handle);
        catalog.shutdown();

        let catalog = RecordingCatalog::open(&database_path).unwrap();
        let handle = catalog.handle();
        let persisted = handle.event_by_id("event-1").unwrap().unwrap();
        assert_eq!(persisted.revision, 1);
        assert_eq!(
            persisted.canonical_attachment_id.as_deref(),
            Some("story-explicit")
        );
        assert_eq!(persisted.icon_key, "motion");
        assert_eq!(
            persisted.text.as_deref(),
            Some("Person waiting at the porch")
        );
        assert_eq!(
            persisted.payload.as_ref().unwrap()["object_class"],
            "person"
        );
        handle
            .replace_event_search_terms(
                "event-1",
                vec![EventSearchTerm {
                    field: crate::storage::EventSearchField::Text,
                    value: "operator alias".to_owned(),
                }],
            )
            .unwrap();
        assert_eq!(
            persisted.rejected_icon_key.as_deref(),
            Some("<svg?onload=alert(1)>")
        );
        assert!(persisted.canonical_image_owns_bbox());
        assert_eq!(
            persisted
                .attachments
                .iter()
                .map(|attachment| attachment.id.as_str())
                .collect::<Vec<_>>(),
            ["snapshot-later", "story-explicit"]
        );

        let mut revision_two = persisted;
        revision_two.revision = 2;
        revision_two.attachments.reverse();
        revision_two.attachments.push(EventAttachment {
            id: "snapshot-first".to_owned(),
            attachment_type: "snapshot".to_owned(),
            content_type: "image/png".to_owned(),
            byte_len: Some(15),
            ordinal: 0,
            timestamp_ms: Some(2_020),
            text: None,
        });
        revision_two.canonical_attachment_id = None;
        revision_two.icon_key = "vehicle".to_owned();
        revision_two.rejected_icon_key = None;
        revision_two.text = Some("Vehicle entered the driveway".to_owned());
        revision_two.payload = Some(serde_json::Map::from_iter([(
            "object_class".to_owned(),
            serde_json::Value::String("vehicle".to_owned()),
        )]));
        handle.insert_event(revision_two).unwrap();
        let replaced = handle.event_by_id("event-1").unwrap().unwrap();
        assert_eq!(replaced.revision, 2);
        assert_eq!(
            replaced.canonical_attachment_id.as_deref(),
            Some("snapshot-first")
        );
        assert_eq!(replaced.icon_key, "vehicle");
        assert_eq!(
            replaced.text.as_deref(),
            Some("Vehicle entered the driveway")
        );
        assert_eq!(
            replaced.payload.as_ref().unwrap()["object_class"],
            "vehicle"
        );
        for query in ["operator", "vehicle entered"] {
            let mut search = EventTextSearchQuery::new(query, "main", 0, 10_000);
            search.field = Some(crate::storage::EventSearchField::Text);
            let hits = handle.search_event_text(search).unwrap();
            assert_eq!(hits.hits.len(), 1);
            assert_eq!(hits.hits[0].event_id, "event-1");
        }
        assert!(!replaced.canonical_image_owns_bbox());
        assert_eq!(
            replaced
                .attachments
                .iter()
                .map(|attachment| attachment.id.as_str())
                .collect::<Vec<_>>(),
            ["story-explicit", "snapshot-later", "snapshot-first"]
        );

        let stale_error = handle.insert_event(replaced.clone()).unwrap_err();
        assert!(
            stale_error
                .to_string()
                .contains("does not exceed stored revision 2")
        );
        let mut invalid = replaced.clone();
        invalid.revision = 3;
        invalid.canonical_attachment_id = Some("missing".to_owned());
        let invalid_error = handle.insert_event(invalid).unwrap_err();
        assert_eq!(
            invalid_error.to_string(),
            "canonical attachment was not found in the event revision"
        );

        let mut revision_three = replaced;
        revision_three.revision = 3;
        revision_three.attachments = vec![EventAttachment {
            id: "replacement-story".to_owned(),
            attachment_type: "story-frame".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: None,
            ordinal: 2,
            timestamp_ms: None,
            text: None,
        }];
        revision_three.canonical_attachment_id = None;
        revision_three.bbox_attachment_id = Some("replacement-story".to_owned());
        handle.insert_event(revision_three).unwrap();
        let final_event = handle.event_by_id("event-1").unwrap().unwrap();
        assert_eq!(final_event.revision, 3);
        assert_eq!(
            final_event.canonical_attachment_id.as_deref(),
            Some("replacement-story")
        );
        assert!(final_event.canonical_image_owns_bbox());

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_restores_and_revises_open_operational_events() {
        let root = test_dir("turso-operational-events");
        let catalog_path = root.join("recordings.db");
        let mut event = OperationalEvent {
            id: "operational-1".to_owned(),
            key: OperationalEventKey {
                camera_id: "front-door".to_owned(),
                stream_id: Some("sub".to_owned()),
                kind: OperationalEventKind::StreamStale,
            },
            evidence: OperationalEvidence {
                cause: "frames_stale".to_owned(),
                explanation: "No recent frames".to_owned(),
                affected_streams: vec!["sub".to_owned()],
                recording_interrupted: true,
                source: "canonical_health".to_owned(),
            },
            severity: OperationalSeverity::Warning,
            revision: 1,
            start_time_ms: 2_000,
            end_time_ms: None,
            duration_ms: None,
        };
        {
            let catalog = RecordingCatalog::open(&catalog_path).unwrap();
            catalog
                .handle()
                .upsert_operational_event(event.clone())
                .unwrap();
            catalog.shutdown();
        }

        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        assert_eq!(
            handle.open_operational_events().unwrap(),
            vec![event.clone()]
        );
        event.revision = 2;
        event.severity = OperationalSeverity::Critical;
        event.evidence.cause = "keyframes_missing".to_owned();
        handle.upsert_operational_event(event.clone()).unwrap();
        let mut stale_revision = event.clone();
        stale_revision.revision = 1;
        stale_revision.evidence.cause = "stale_revision".to_owned();
        handle.upsert_operational_event(stale_revision).unwrap();
        let queried = handle
            .operational_events_in_range("front-door", 2_500, 3_000)
            .unwrap();
        assert_eq!(queried, vec![event.clone()]);

        event.revision = 3;
        event.end_time_ms = Some(4_000);
        event.duration_ms = Some(2_000);
        handle.upsert_operational_event(event.clone()).unwrap();
        assert!(handle.open_operational_events().unwrap().is_empty());
        assert_eq!(
            handle
                .operational_events_in_range("front-door", 3_000, 5_000)
                .unwrap(),
            vec![event]
        );
        assert!(
            handle
                .operational_events_in_range("front-door", 4_000, 5_000)
                .unwrap()
                .is_empty()
        );

        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_keyframe_lookup_uses_the_composite_link_key() {
        let root = test_dir("turso-event-keyframe-plan");
        let path = root.join("recordings.db");
        let details = pollster::block_on(async {
            let database = turso::Builder::new_local(path.to_str().unwrap())
                .build()
                .await
                .unwrap();
            let connection = database.connect().unwrap();
            initialize_schema(&connection).await.unwrap();
            let mut rows = connection
                .query(
                    format!("EXPLAIN QUERY PLAN {RESOLVE_EVENT_KEYFRAME_SQL}"),
                    turso::params!["event-1", "main"],
                )
                .await
                .unwrap();
            let mut details = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                details.push(row.get::<String>(3).unwrap());
            }
            details
        });
        assert!(
            details.iter().any(|detail| {
                detail.contains("sqlite_autoindex_recording_event_keyframes_1")
                    && detail.contains("event_id")
            }),
            "query plan did not use the event-link primary key: {details:?}"
        );
        assert!(
            details.iter().all(|detail| !detail.starts_with("SCAN l")),
            "query plan scanned the event-keyframe link table: {details:?}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn schema_migration_backfills_existing_event_types_once() {
        let root = test_dir("turso-event-search-migration");
        let path = root.join("recordings.db");
        let (
            term_count,
            migration_count,
            identity_column_count,
            revision,
            bbox_attachment_id,
            attachments,
            canonical_attachment_id,
            icon_key,
        ) = pollster::block_on(async {
            let database = turso::Builder::new_local(path.to_str().unwrap())
                .build()
                .await
                .unwrap();
            let connection = database.connect().unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE recording_files (
                         id TEXT PRIMARY KEY,
                         stream_id TEXT NOT NULL,
                         started_at_ms INTEGER NOT NULL,
                         ended_at_ms INTEGER,
                         path TEXT NOT NULL UNIQUE,
                         init_offset INTEGER NOT NULL,
                         init_len INTEGER NOT NULL,
                         finalized INTEGER NOT NULL
                     );
                     CREATE TABLE recording_events (
                         id TEXT PRIMARY KEY,
                         camera_id TEXT NOT NULL,
                         stream TEXT,
                         source TEXT NOT NULL,
                         kind TEXT NOT NULL,
                         start_time_ms INTEGER NOT NULL,
                         end_time_ms INTEGER,
                         confidence REAL,
                         bbox_json TEXT,
                         zone TEXT,
                         thumbnail_filename TEXT
                     );
                     INSERT INTO recording_events (
                         id, camera_id, source, kind, start_time_ms,
                         bbox_json, thumbnail_filename
                     ) VALUES (
                         'event-1', 'front-door', 'camera', 'Vehicle', 1000,
                         '[0.1,0.2,0.3,0.4]', 'event-1.jpg'
                     );",
                )
                .await
                .unwrap();
            initialize_schema(&connection).await.unwrap();
            initialize_schema(&connection).await.unwrap();
            let term_count = query_count(
                &connection,
                "SELECT COUNT(*) FROM recording_event_search_terms
                 WHERE event_id = 'event-1'
                   AND field = 'event_type'
                   AND normalized_value = 'vehicle'",
            )
            .await;
            let migration_count = query_count(
                &connection,
                "SELECT COUNT(*) FROM catalog_schema_migrations WHERE version = 2",
            )
            .await;
            let mut columns = connection
                .query("PRAGMA table_info(recording_files)", ())
                .await
                .unwrap();
            let mut identity_column_count = 0;
            while let Some(row) = columns.next().await.unwrap() {
                if matches!(
                    row.get::<String>(1).unwrap().as_str(),
                    "source_id" | "logical_stream_id"
                ) {
                    identity_column_count += 1;
                }
            }
            let mut rows = connection
                .query(
                    "SELECT revision, bbox_attachment_id, attachments_json,
                            canonical_attachment_id, icon_key
                     FROM recording_events WHERE id = 'event-1'",
                    (),
                )
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            let attachments =
                serde_json::from_str::<Vec<EventAttachment>>(&row.get::<String>(2).unwrap())
                    .unwrap();
            (
                term_count,
                migration_count,
                identity_column_count,
                row.get::<i64>(0).unwrap(),
                row.get::<Option<String>>(1).unwrap(),
                attachments,
                row.get::<Option<String>>(3).unwrap(),
                row.get::<String>(4).unwrap(),
            )
        });
        assert_eq!(term_count, 1);
        assert_eq!(migration_count, 1);
        assert_eq!(identity_column_count, 2);
        assert_eq!(revision, 1);
        assert_eq!(bbox_attachment_id.as_deref(), Some("thumbnail"));
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].id, "thumbnail");
        assert_eq!(attachments[0].timestamp_ms, Some(1_000));
        assert_eq!(canonical_attachment_id.as_deref(), Some("thumbnail"));
        assert_eq!(icon_key, "vehicle");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_keyframes_reconcile_in_both_arrival_orders() {
        let root = test_dir("turso-event-keyframe-reconciliation");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-1".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("192.0.2.10".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(3_000),
                path: root.join("recording.mp4").to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 7,
                finalized: true,
            })
            .unwrap();
        handle
            .insert_event(test_event("event-before", 1_500))
            .unwrap();
        handle
            .insert_fragment_with_keyframe(test_fragment(), test_keyframe())
            .unwrap();
        assert!(
            handle
                .resolve_event_keyframe("event-before", "main")
                .unwrap()
                .is_some()
        );

        handle
            .insert_event(test_event("event-after", 1_600))
            .unwrap();
        assert!(
            handle
                .resolve_event_keyframe("event-after", "main")
                .unwrap()
                .is_some()
        );
        assert!(
            handle
                .resolve_event_keyframe("event-after", "sub")
                .unwrap()
                .is_none()
        );

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_backfills_legacy_mp4_keyframes_and_removes_missing_files() {
        let root = test_dir("turso-keyframe-backfill");
        let recording_path = root.join("legacy.mp4");
        let (initialization, fragments) = write_fragmented_recording(&recording_path);
        let missing_path = root.join("missing.mp4");
        let catalog_path = root.join("recordings.db");
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        for (id, path) in [
            ("legacy-recording", recording_path.as_path()),
            ("missing-recording", missing_path.as_path()),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: "front-door/main".to_owned(),
                    source_id: None,
                    logical_stream_id: None,
                    started_at_ms: 1_000,
                    ended_at_ms: Some(3_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: initialization.offset,
                    init_len: initialization.size,
                    finalized: true,
                })
                .unwrap();
            for (index, fragment) in fragments.iter().enumerate() {
                handle
                    .insert_fragment(CatalogFragment {
                        recording_id: id.to_owned(),
                        sequence: u64::from(fragment.sequence_number),
                        start_ms: 1_000 + index as i64 * 1_000,
                        duration_ms: 1_000,
                        byte_offset: fragment.range.offset,
                        byte_len: fragment.range.size,
                        random_access: true,
                    })
                    .unwrap();
            }
        }
        handle
            .insert_event(test_event("legacy-event", 1_500))
            .unwrap();
        drop(handle);
        catalog.shutdown();

        let mut catalog = RecordingCatalog::open(&catalog_path).unwrap();
        catalog.wait_for_maintenance();
        let handle = catalog.handle();
        handle
            .backfill_recording_identity("front-door/main", "192.0.2.10", "main")
            .unwrap();
        let location = handle
            .resolve_event_keyframe("legacy-event", "main")
            .unwrap()
            .unwrap();
        assert_eq!(location.recording_id, "legacy-recording");
        assert_eq!(handle.stats().unwrap().recording_files, 1);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_recovers_an_interrupted_recording_finalization() {
        let root = test_dir("turso-interrupted-finalization");
        let final_path = root.join("recording.mp4");
        let active_path = root.join("recording.mp4.active");
        let (initialization, fragments) = write_fragmented_recording(&final_path);
        let catalog_path = root.join("recordings.db");
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-1".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("192.0.2.10".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(3_000),
                path: active_path.to_string_lossy().into_owned(),
                init_offset: initialization.offset,
                init_len: initialization.size,
                finalized: false,
            })
            .unwrap();
        for (index, fragment) in fragments.iter().enumerate() {
            handle
                .insert_fragment(CatalogFragment {
                    recording_id: "recording-1".to_owned(),
                    sequence: u64::from(fragment.sequence_number),
                    start_ms: 1_000 + index as i64 * 1_000,
                    duration_ms: 1_000,
                    byte_offset: fragment.range.offset,
                    byte_len: fragment.range.size,
                    random_access: true,
                })
                .unwrap();
        }
        handle.insert_event(test_event("event-1", 1_500)).unwrap();
        drop(handle);
        catalog.shutdown();

        let mut catalog = RecordingCatalog::open(&catalog_path).unwrap();
        catalog.wait_for_maintenance();
        let handle = catalog.handle();
        let location = handle
            .resolve_event_keyframe("event-1", "main")
            .unwrap()
            .unwrap();
        assert_eq!(location.path, final_path.to_string_lossy());
        assert_eq!(handle.stats().unwrap().finalized_files, 1);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_recording_preserves_events_and_removes_media_links() {
        let root = test_dir("turso-retention-cascade");
        let recording_path = root.join("recording.mp4");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "recording-1".to_owned(),
                stream_id: "front-door/main".to_owned(),
                source_id: Some("192.0.2.10".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(3_000),
                path: recording_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 7,
                finalized: true,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(test_fragment(), test_keyframe())
            .unwrap();
        handle.insert_event(test_event("event-1", 1_500)).unwrap();
        assert!(
            handle
                .resolve_event_keyframe("event-1", "main")
                .unwrap()
                .is_some()
        );

        handle.delete_recording("recording-1").unwrap();
        assert!(handle.event_by_id("event-1").unwrap().is_some());
        assert!(
            handle
                .resolve_event_keyframe("event-1", "main")
                .unwrap()
                .is_none()
        );
        assert_eq!(handle.stats().unwrap().recording_files, 0);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_intent_recovers_after_file_deletion_and_completion_is_idempotent() {
        let root = test_dir("turso-cleanup-reconciliation");
        let catalog_path = root.join("recordings.db");
        let recording_path = root.join("old.mp4");
        std::fs::write(&recording_path, vec![0; 64]).unwrap();
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "old".to_owned(),
                stream_id: "front/sub".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("sub".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(2_000),
                path: recording_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: true,
            })
            .unwrap();
        handle
            .update_recording_path("old", &recording_path, true)
            .unwrap();

        let claimed = handle.claim_cleanup_candidate().unwrap().unwrap();
        assert_eq!(claimed.recording_id, "old");
        assert_eq!(claimed.file_bytes, 64);
        assert!(!claimed.pending);
        drop(handle);
        catalog.shutdown();

        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        let before_deletion = handle.pending_cleanup_candidate().unwrap().unwrap();
        assert_eq!(before_deletion.recording_id, "old");
        assert!(before_deletion.path.is_file());
        std::fs::remove_file(&recording_path).unwrap();
        drop(handle);
        catalog.shutdown();

        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let handle = catalog.handle();
        let recovered = handle.claim_cleanup_candidate().unwrap().unwrap();
        assert_eq!(recovered.recording_id, "old");
        assert!(recovered.pending);
        handle
            .complete_cleanup("old", CatalogDeletionReason::ArchiveLimit)
            .unwrap();
        handle
            .complete_cleanup("old", CatalogDeletionReason::ArchiveLimit)
            .unwrap();
        assert!(handle.claim_cleanup_candidate().unwrap().is_none());

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_candidates_exclude_active_and_protected_recordings() {
        let root = test_dir("turso-cleanup-protection");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        for (id, finalized, started_at_ms) in [("protected", true, 1_000), ("active", false, 2_000)]
        {
            let path = root.join(format!("{id}.mp4"));
            std::fs::write(&path, vec![0; 32]).unwrap();
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: "front/sub".to_owned(),
                    source_id: Some("front".to_owned()),
                    logical_stream_id: Some("sub".to_owned()),
                    started_at_ms,
                    ended_at_ms: finalized.then_some(started_at_ms + 1_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 8,
                    finalized,
                })
                .unwrap();
            if finalized {
                handle.update_recording_path(id, &path, true).unwrap();
            }
        }
        handle.set_recording_protected("protected", true).unwrap();

        assert!(handle.claim_cleanup_candidate().unwrap().is_none());
        handle.set_recording_protected("protected", false).unwrap();
        assert_eq!(
            handle
                .claim_cleanup_candidate()
                .unwrap()
                .map(|candidate| candidate.recording_id),
            Some("protected".to_owned())
        );

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_search_backfill_does_not_commit_its_migration_marker() {
        let root = test_dir("turso-event-search-migration-rollback");
        let path = root.join("recordings.db");
        let marker_count = pollster::block_on(async {
            let database = turso::Builder::new_local(path.to_str().unwrap())
                .build()
                .await
                .unwrap();
            let connection = database.connect().unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE recording_events (
                         id TEXT PRIMARY KEY,
                         camera_id TEXT NOT NULL,
                         stream TEXT,
                         source TEXT NOT NULL,
                         kind TEXT NOT NULL,
                         start_time_ms INTEGER NOT NULL,
                         end_time_ms INTEGER,
                         confidence REAL,
                         bbox_json TEXT,
                         zone TEXT,
                         thumbnail_filename TEXT
                     );
                     CREATE TABLE recording_event_search_terms (
                         event_id TEXT NOT NULL,
                         field TEXT NOT NULL,
                         normalized_value TEXT NOT NULL,
                         display_value TEXT NOT NULL,
                         PRIMARY KEY(event_id, field, normalized_value)
                     );
                     CREATE TRIGGER fail_event_search_backfill
                     BEFORE INSERT ON recording_event_search_terms
                     BEGIN
                         SELECT RAISE(ABORT, 'simulated migration failure');
                     END;
                     INSERT INTO recording_events (
                         id, camera_id, source, kind, start_time_ms
                     ) VALUES ('event-1', 'front-door', 'camera', 'Vehicle', 1000);",
                )
                .await
                .unwrap();
            assert!(initialize_schema(&connection).await.is_err());
            query_count(
                &connection,
                "SELECT COUNT(*) FROM catalog_schema_migrations WHERE version = 2",
            )
            .await
        });
        assert_eq!(marker_count, 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_embeddings_only_rank_with_unmodified_event_revisions() -> anyhow::Result<()> {
        let root = test_dir("turso-embedding-revision-migration");
        pollster::block_on(async {
            let path = root.join("recordings.db");
            let database = turso::Builder::new_local(path.to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            connection.execute_batch(
                "CREATE TABLE recording_events (
                      id TEXT PRIMARY KEY, revision INTEGER NOT NULL DEFAULT 1,
                      camera_id TEXT NOT NULL, stream TEXT, source TEXT NOT NULL, kind TEXT NOT NULL,
                      start_time_ms INTEGER NOT NULL, end_time_ms INTEGER, confidence REAL,
                      bbox_json TEXT, zone TEXT, thumbnail_filename TEXT
                 );
                 CREATE TABLE recording_event_embeddings (
                      event_id TEXT NOT NULL REFERENCES recording_events(id) ON DELETE CASCADE,
                      model_id TEXT NOT NULL, dimensions INTEGER NOT NULL, embedding BLOB NOT NULL,
                      PRIMARY KEY(event_id, model_id)
                 );
                 INSERT INTO recording_events (id, revision, camera_id, stream, source, kind, start_time_ms)
                 VALUES ('unchanged',1,'front','main','camera','motion',100),
                        ('revised',2,'front','main','camera','motion',200);
                 INSERT INTO recording_event_embeddings (event_id, model_id, dimensions, embedding)
                 SELECT id, 'model-v1', 2, vector32('[1,0]') FROM recording_events;"
            ).await?;
            initialize_schema(&connection).await?;
            initialize_schema(&connection).await?;
            let query = EventSemanticSearchQuery::new(
                EventEmbedding {
                    model_id: "model-v1".to_owned(),
                    values: vec![1.0, 0.0],
                },
                "main",
                0,
                1_000,
            );
            let initial = search_event_semantic(&connection, query.clone()).await?;
            assert_eq!(initial.hits.len(), 1);
            assert_eq!(initial.hits[0].event_id, "unchanged");

            set_event_embedding(&connection, "revised", query.embedding.clone()).await?;
            let refreshed = search_event_semantic(&connection, query.clone()).await?;
            assert_eq!(refreshed.hits.len(), 2);
            close_event(&connection, "unchanged", 300).await?;
            let after_close = search_event_semantic(&connection, query).await?;
            assert_eq!(after_close.hits.len(), 1);
            assert_eq!(after_close.hits[0].event_id, "revised");
            assert_eq!(
                query_count(
                    &connection,
                    "SELECT COUNT(*) FROM recording_event_embeddings WHERE event_id = 'unchanged'"
                )
                .await,
                0,
            );
            Ok::<(), anyhow::Error>(())
        })?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn detach_event_thumbnail_increments_revision_and_invalidates_embeddings() -> anyhow::Result<()>
    {
        let root = test_dir("turso-detach-thumbnail-embeddings");
        let path = root.join("recordings.db");
        pollster::block_on(async {
            let database = turso::Builder::new_local(path.to_str().unwrap())
                .build()
                .await?;
            let connection = database.connect()?;
            initialize_schema(&connection).await?;
            let mut by_id = test_event("detach-by-id", 100);
            by_id.thumbnail_filename = Some("thumb-id.jpg".to_owned());
            insert_event(&connection, by_id, None).await?;
            let mut by_file = test_event("detach-by-file", 200);
            by_file.thumbnail_filename = Some("thumb-file.jpg".to_owned());
            insert_event(&connection, by_file, None).await?;
            let embedding = EventEmbedding {
                model_id: "model-v1".to_owned(),
                values: vec![1.0, 0.0],
            };
            set_event_embedding(&connection, "detach-by-id", embedding.clone()).await?;
            set_event_embedding(&connection, "detach-by-file", embedding.clone()).await?;

            detach_event_thumbnail(&connection, "detach-by-id").await?;
            detach_event_thumbnail_file(&connection, "thumb-file.jpg").await?;

            assert_eq!(
                query_count(
                    &connection,
                    "SELECT revision FROM recording_events WHERE id = 'detach-by-id'"
                )
                .await,
                2,
            );
            assert_eq!(
                query_count(
                    &connection,
                    "SELECT revision FROM recording_events WHERE id = 'detach-by-file'"
                )
                .await,
                2,
            );
            assert_eq!(
                query_count(
                    &connection,
                    "SELECT COUNT(*) FROM recording_event_embeddings"
                )
                .await,
                0,
            );
            Ok::<(), anyhow::Error>(())
        })?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    pub fn test_event(id: &str, start_time_ms: i64) -> TimelineEvent {
        TimelineEvent {
            id: id.to_owned(),
            revision: 1,
            camera_id: "192.0.2.10".to_owned(),
            stream: Some("main".to_owned()),
            source: EventSource::Camera,
            kind: "motion".to_owned(),
            start_time_ms,
            end_time_ms: Some(start_time_ms + 100),
            confidence: None,
            bbox: None,
            bbox_attachment_id: None,
            zone: None,
            text: None,
            payload: None,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: "motion".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
        }
    }

    #[test]
    fn event_workflow_review_is_principal_scoped_revisioned_and_durable() {
        let root = test_dir("turso-event-workflow-review");
        let path = root.join("recordings.db");
        let catalog = RecordingCatalog::open(&path).unwrap();
        let handle = catalog.handle();
        let mut event = test_event("review-1", 1_000);
        event.camera_id = "stable-source-1".to_owned();
        handle.insert_event(event.clone()).unwrap();
        let key = workflow::EventKey {
            source_id: "stable-source-1".to_owned(),
            event_id: "review-1".to_owned(),
        };
        let change = workflow::ReviewChange {
            key: key.clone(),
            expected_revision: 0,
            reviewed: true,
            dismissed: false,
        };
        let changed = handle
            .mutate_event_reviews("principal-a", vec![change.clone()])
            .unwrap();
        assert_eq!(changed.len(), 1);
        assert!(changed[0].reviewed);
        assert!(!changed[0].dismissed);
        assert_eq!(changed[0].review_revision, 1);
        assert_eq!(
            handle
                .event_workflow("principal-a", vec![key.clone()])
                .unwrap(),
            changed
        );
        assert!(
            handle
                .mutate_event_reviews("principal-a", vec![change])
                .is_err()
        );
        let independent = handle
            .event_workflow("principal-b", vec![key.clone()])
            .unwrap();
        assert!(!independent[0].reviewed);
        assert_eq!(independent[0].review_revision, 0);
        event.revision = 2;
        handle.insert_event(event).unwrap();
        drop(handle);
        catalog.shutdown();

        let reopened = RecordingCatalog::open(&path).unwrap();
        let persisted = reopened
            .handle()
            .event_workflow("principal-a", vec![key])
            .unwrap();
        assert!(persisted[0].reviewed);
        assert_eq!(persisted[0].review_revision, 1);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    pub(super) fn test_fragment() -> CatalogFragment {
        CatalogFragment {
            recording_id: "recording-1".to_owned(),
            sequence: 1,
            start_ms: 1_000,
            duration_ms: 2_000,
            byte_offset: 7,
            byte_len: 24,
            random_access: true,
        }
    }

    #[test]
    fn event_workflow_bookmarks_are_shared_owned_audited_and_revisioned() {
        let root = test_dir("turso-event-workflow-bookmarks");
        let path = root.join("recordings.db");
        let catalog = RecordingCatalog::open(&path).unwrap();
        let handle = catalog.handle();
        handle
            .insert_event(test_event("bookmark-1", 1_000))
            .unwrap();
        let key = workflow::EventKey {
            source_id: "192.0.2.10".to_owned(),
            event_id: "bookmark-1".to_owned(),
        };
        let mut change = workflow::BookmarkChange {
            key: key.clone(),
            expected_revision: 0,
            active: true,
            note: "Check the gate".to_owned(),
        };
        let created = handle
            .mutate_event_bookmark("alice", false, change.clone())
            .unwrap();
        let bookmark = created[0].bookmark.as_ref().unwrap();
        assert_eq!(bookmark.created_by, "alice");
        assert_eq!(bookmark.revision, 1);
        assert!(!created[0].media_available);
        let shared = handle.event_workflow("bob", vec![key.clone()]).unwrap();
        assert_eq!(shared[0].bookmark.as_ref().unwrap().note, "Check the gate");
        change.expected_revision = 1;
        change.note = "Changed note".to_owned();
        assert!(
            handle
                .mutate_event_bookmark("bob", false, change.clone())
                .is_err()
        );
        handle
            .mutate_event_bookmark("admin", true, change.clone())
            .unwrap();
        assert!(
            handle
                .mutate_event_bookmark("alice", false, change.clone())
                .is_err()
        );
        change.expected_revision = 2;
        change.active = false;
        let removed = handle
            .mutate_event_bookmark("alice", false, change)
            .unwrap();
        let bookmark = removed[0].bookmark.as_ref().unwrap();
        assert!(!bookmark.active);
        assert_eq!(bookmark.revision, 3);
        assert_eq!(bookmark.audit.len(), 3);
        assert_eq!(bookmark.audit[1].actor_id, "admin");
        drop(handle);
        catalog.shutdown();
        let reopened = RecordingCatalog::open(&path).unwrap();
        let persisted = reopened
            .handle()
            .event_workflow("alice", vec![key])
            .unwrap();
        assert_eq!(persisted[0].bookmark.as_ref().unwrap().revision, 3);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_workflow_bulk_conflict_rolls_back_and_explicit_undo_preserves_other_events() {
        let root = test_dir("turso-event-workflow-bulk");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let changes = (0..3)
            .map(|index| {
                let event_id = format!("bulk-{index}");
                handle.insert_event(test_event(&event_id, 1_000)).unwrap();
                workflow::ReviewChange {
                    key: workflow::EventKey {
                        source_id: "192.0.2.10".to_owned(),
                        event_id,
                    },
                    expected_revision: 0,
                    reviewed: true,
                    dismissed: false,
                }
            })
            .collect::<Vec<_>>();
        handle
            .mutate_event_reviews("alice", vec![changes[1].clone()])
            .unwrap();
        assert!(
            handle
                .mutate_event_reviews("alice", changes[..2].to_vec())
                .is_err()
        );
        let states = handle
            .event_workflow(
                "alice",
                changes.iter().map(|item| item.key.clone()).collect(),
            )
            .unwrap();
        assert!(!states[0].reviewed);
        assert!(states[1].reviewed);
        assert!(!states[2].reviewed);
        let mut undo = changes[1].clone();
        undo.expected_revision = 1;
        undo.reviewed = false;
        let undone = handle.mutate_event_reviews("alice", vec![undo]).unwrap();
        assert!(!undone[0].reviewed);
        assert_eq!(undone[0].review_revision, 2);
        assert!(
            handle
                .mutate_event_reviews("alice", vec![changes[1].clone()])
                .is_err()
        );
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    pub(super) fn test_keyframe() -> CatalogKeyframe {
        CatalogKeyframe {
            recording_id: "recording-1".to_owned(),
            fragment_sequence: 1,
            byte_offset: 7,
            byte_len: 16,
        }
    }

    #[test]
    #[ignore = "performance benchmark; run explicitly"]
    fn event_workflow_query_latency_measurement() {
        let root = test_dir("turso-event-workflow-latency");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        for index in 0..1_024 {
            let mut event = test_event(&format!("measurement-{index}"), 1_000 + index * 1_000);
            event.camera_id = format!("source-{}", index % 8);
            handle.insert_event(event).unwrap();
        }
        let mut query = EventMetadataQuery::new("main", 0, 2_000_000);
        query.source_ids = vec!["source-0".to_owned(), "source-1".to_owned()];
        query.page_size = 18;
        let mut samples = Vec::with_capacity(30);
        for _ in 0..30 {
            let start = std::time::Instant::now();
            let page = handle.search_event_metadata(query.clone()).unwrap();
            samples.push(start.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(page.hits.len(), 18);
            assert!(page.next_page_token.is_some());
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "workflow_query_baseline events=1024 sources=8 authorized_sources=2 samples=30 page=18 p50_ms={:.3} p95_ms={:.3}",
            samples[15], samples[28]
        );
        assert!(
            samples[28] < 100.0,
            "query p95 exceeded 100 ms: {}",
            samples[28]
        );
        let targets = (0..128)
            .map(|index| workflow::ReviewChange {
                key: workflow::EventKey {
                    source_id: format!("source-{}", index % 8),
                    event_id: format!("measurement-{index}"),
                },
                expected_revision: 0,
                reviewed: true,
                dismissed: false,
            })
            .collect::<Vec<_>>();
        let mut mutation_samples = Vec::with_capacity(30);
        for revision in 0..30 {
            let changes = targets
                .iter()
                .map(|change| workflow::ReviewChange {
                    expected_revision: revision,
                    reviewed: revision % 2 == 0,
                    ..change.clone()
                })
                .collect();
            let start = std::time::Instant::now();
            let changed = handle
                .mutate_event_reviews("benchmark-alice", changes)
                .unwrap();
            mutation_samples.push(start.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(changed.len(), 128);
        }
        handle
            .mutate_event_reviews("benchmark-bob", targets)
            .unwrap();
        query.workflow = Some(workflow::Query::new("benchmark-alice"));
        let mut workflow_samples = Vec::with_capacity(30);
        for _ in 0..30 {
            let start = std::time::Instant::now();
            let page = handle.search_event_metadata(query.clone()).unwrap();
            workflow_samples.push(start.elapsed().as_secs_f64() * 1_000.0);
            assert_eq!(page.workflow_counts.unwrap().total, 256);
            assert_eq!(page.hits.len(), 18);
        }
        mutation_samples.sort_by(f64::total_cmp);
        workflow_samples.sort_by(f64::total_cmp);
        println!(
            "workflow_enabled_query events=1024 principals=2 samples=30 page=18 p50_ms={:.3} p95_ms={:.3}",
            workflow_samples[15], workflow_samples[28]
        );
        println!(
            "workflow_mutation events=128 samples=30 p50_ms={:.3} p95_ms={:.3}",
            mutation_samples[15], mutation_samples[28]
        );
        assert!(
            workflow_samples[28] < 100.0,
            "workflow query p95 exceeded 100 ms: {}",
            workflow_samples[28]
        );
        assert!(
            mutation_samples[28] < 250.0,
            "workflow mutation p95 exceeded 250 ms: {}",
            mutation_samples[28]
        );
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_workflow_query_filters_and_counts_precede_pagination() {
        let root = test_dir("turso-event-workflow-query");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let keys = (0..6)
            .map(|index| {
                let event_id = format!("query-{index}");
                handle
                    .insert_event(test_event(&event_id, 1_000 + index * 1_000))
                    .unwrap();
                workflow::EventKey {
                    source_id: "192.0.2.10".to_owned(),
                    event_id,
                }
            })
            .collect::<Vec<_>>();
        for (actor, index, reviewed, dismissed) in [
            ("alice", 0, true, false),
            ("alice", 1, false, true),
            ("bob", 2, true, false),
        ] {
            handle
                .mutate_event_reviews(
                    actor,
                    vec![workflow::ReviewChange {
                        key: keys[index].clone(),
                        expected_revision: 0,
                        reviewed,
                        dismissed,
                    }],
                )
                .unwrap();
        }
        for (actor, index) in [("alice", 3), ("bob", 4)] {
            handle
                .mutate_event_bookmark(
                    actor,
                    false,
                    workflow::BookmarkChange {
                        key: keys[index].clone(),
                        expected_revision: 0,
                        active: true,
                        note: String::new(),
                    },
                )
                .unwrap();
        }
        let mut query = EventMetadataQuery::new("main", 0, 10_000);
        query.page_size = 1;
        query.workflow = Some(workflow::Query::new("alice"));
        let first = handle.search_event_metadata(query.clone()).unwrap();
        let counts = first.workflow_counts.as_ref().unwrap();
        assert_eq!(
            (
                counts.total,
                counts.unreviewed,
                counts.reviewed,
                counts.dismissed
            ),
            (6, 4, 1, 1)
        );
        assert_eq!((counts.bookmarked, counts.bookmarked_by_me), (2, 1));
        assert_eq!(first.hits.len(), 1);
        assert!(first.hits[0].workflow.is_some());
        query.workflow.as_mut().unwrap().review = workflow::ReviewFilter::Reviewed;
        let reviewed = handle.search_event_metadata(query.clone()).unwrap();
        assert_eq!(reviewed.hits[0].event_id, "query-0");
        assert_eq!(reviewed.workflow_counts.unwrap().total, 1);
        query.workflow.as_mut().unwrap().review = workflow::ReviewFilter::Any;
        query.workflow.as_mut().unwrap().bookmarked = Some(true);
        query.workflow.as_mut().unwrap().bookmarked_by_me = true;
        let mine = handle.search_event_metadata(query.clone()).unwrap();
        assert_eq!(mine.hits[0].event_id, "query-3");
        query.workflow.as_mut().unwrap().actor_id = "bob".to_owned();
        assert_eq!(
            handle.search_event_metadata(query.clone()).unwrap().hits[0].event_id,
            "query-4"
        );
        query.source_ids = vec!["not-authorized-source".to_owned()];
        let empty = handle.search_event_metadata(query).unwrap();
        assert_eq!(empty.workflow_counts.unwrap().total, 0);
        assert!(empty.hits.is_empty());
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_workflow_text_and_semantic_filters_keep_authoritative_counts() {
        let root = test_dir("turso-event-workflow-ranked-query");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let search = crate::storage::EventSearch::new(handle.clone());
        for index in 0..3 {
            let event_id = format!("ranked-{index}");
            handle
                .insert_event(test_event(&event_id, 1_000 + index * 1_000))
                .unwrap();
            search
                .set_embedding(
                    &event_id,
                    EventEmbedding {
                        model_id: "test-model".to_owned(),
                        values: vec![1.0, 0.5],
                    },
                )
                .unwrap();
        }
        handle
            .mutate_event_reviews(
                "alice",
                vec![workflow::ReviewChange {
                    key: workflow::EventKey {
                        source_id: "192.0.2.10".to_owned(),
                        event_id: "ranked-0".to_owned(),
                    },
                    expected_revision: 0,
                    reviewed: true,
                    dismissed: false,
                }],
            )
            .unwrap();
        let mut filter = workflow::Query::new("alice");
        filter.review = workflow::ReviewFilter::Unreviewed;
        let mut text = EventTextSearchQuery::new("motion", "main", 0, 10_000);
        text.workflow = Some(filter.clone());
        text.page_size = 1;
        let first = search.search_text(text.clone()).unwrap();
        assert_eq!(first.workflow_counts.as_ref().unwrap().total, 2);
        assert_eq!(first.hits[0].event_id, "ranked-2");
        text.page_token = first.next_page_token;
        assert_eq!(
            search.search_text(text.clone()).unwrap().hits[0].event_id,
            "ranked-1"
        );
        let mut semantic = EventSemanticSearchQuery::new(
            EventEmbedding {
                model_id: "test-model".to_owned(),
                values: vec![1.0, 0.5],
            },
            "main",
            0,
            10_000,
        );
        semantic.workflow = Some(filter);
        semantic.page_size = 1;
        let ranked = search.search_semantic(semantic).unwrap();
        assert_eq!(ranked.workflow_counts.unwrap().total, 2);
        assert_eq!(ranked.hits[0].event_id, "ranked-2");
        handle
            .mutate_event_reviews(
                "alice",
                vec![workflow::ReviewChange {
                    key: workflow::EventKey {
                        source_id: "192.0.2.10".to_owned(),
                        event_id: "ranked-1".to_owned(),
                    },
                    expected_revision: 0,
                    reviewed: true,
                    dismissed: false,
                }],
            )
            .unwrap();
        assert!(search.search_text(text).is_err());
        drop(search);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    fn write_fragmented_recording(path: &Path) -> (mp4::Mp4ByteRange, Vec<mp4::Mp4FragmentInfo>) {
        let config = mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        };
        let track = mp4::TrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            media_conf: mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
                width: 320,
                height: 240,
                seq_param_set: Vec::new(),
                pic_param_set: Vec::new(),
            }),
        };
        let mut writer = mp4::FragmentedMp4Writer::write_start(
            BufWriter::new(File::create(path).unwrap()),
            &config,
            &[track],
        )
        .unwrap();
        let initialization = writer.initialization();
        let mut fragments = Vec::new();
        for index in 0..2 {
            writer
                .write_sample(
                    1,
                    mp4::Mp4Sample {
                        start_time: index * 90_000,
                        duration: 90_000,
                        rendering_offset: 0,
                        is_sync: true,
                        bytes: Bytes::from_static(&[0, 0, 0, 1, 0x65]),
                    },
                )
                .unwrap();
            fragments.push(writer.flush_fragment().unwrap().unwrap());
        }
        drop(writer.into_writer());
        (initialization, fragments)
    }

    #[test]
    fn startup_and_cleanup_queries_across_named_allocations_use_indexed_lookups() {
        let root = std::env::temp_dir().join(format!("kp-index-perf-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        catalog.shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute_batch("BEGIN IMMEDIATE").await.unwrap();
            conn.execute(
                "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
                 VALUES('v1',1,'/tmp/v1','ntfs','fs1',1,0)",
                (),
            )
            .await
            .unwrap();

            for chunk_start in (0..2_000_i64).step_by(50) {
                let mut rf_vals = Vec::with_capacity(50);
                let mut alloc_vals = Vec::with_capacity(50);
                let mut cov_vals = Vec::with_capacity(50);
                for i in chunk_start..(chunk_start + 50) {
                    let id = format!("rec-{i:05}");
                    let start = i * 1000;
                    let end = start + 900;
                    let p = format!("/tmp/v1/f{i:05}.mp4");
                    rf_vals.push(format!(
                        "('{id}','s1',{start},{end},'{p}',0,100,1,{end},1000)"
                    ));
                    alloc_vals.push(format!(
                        "('op-{i:05}','recording','{id}','v1',1,'f{i:05}.mp4','{p}',1000,1000,'published')"
                    ));
                    cov_vals.push(format!("('{id}','s1',1,1000,900,1)"));
                }
                conn.execute_batch(&format!(
                    "INSERT INTO recording_files(id,stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,finalized_at_ms,file_bytes) VALUES {};
                     INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state) VALUES {};
                     INSERT INTO recording_coverage_files(recording_id,stream_id,fragment_count,fragment_bytes,coverage_ms,committed_at_ms) VALUES {};",
                    rf_vals.join(","),
                    alloc_vals.join(","),
                    cov_vals.join(","),
                ))
                .await
                .unwrap();
            }
            // Simulate a pre-fix catalog that carried the legacy `(kind)`-only partial index.
            conn.execute_batch(
                "DROP INDEX storage_active_recording_allocations;
                 CREATE INDEX storage_active_recording_allocations ON storage_volume_allocations(kind)
                     WHERE kind='recording' AND state!='cancelled';
                 COMMIT;",
            )
            .await
            .unwrap();
        });
        drop(conn);
        drop(lease);

        let reopen_started = std::time::Instant::now();
        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let reopen_elapsed = reopen_started.elapsed();
        assert!(
            reopen_elapsed < std::time::Duration::from_secs(2),
            "reopening catalog across 2000 named allocations took {reopen_elapsed:?}"
        );
        reopened.shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            let query_started = std::time::Instant::now();
            let legacy = legacy_recordings_without_keyframes(&conn).await.unwrap();
            assert!(legacy.is_empty());
            assert!(
                find_cleanup_candidate(&conn, &CleanupFilter::default())
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(pending_cleanup_candidate(&conn).await.unwrap().is_none());
            let query_elapsed = query_started.elapsed();
            assert!(
                query_elapsed < std::time::Duration::from_secs(2),
                "startup/cleanup queries across 2000 named allocations took {query_elapsed:?}"
            );

            async fn explain(conn: &turso::Connection, sql: &str) -> Vec<String> {
                let mut plan_rows = conn.query(sql, ()).await.unwrap();
                let mut plans = Vec::new();
                while let Some(row) = plan_rows.next().await.unwrap() {
                    plans.push(row.get::<String>(3).unwrap_or_default());
                }
                plans
            }
            let keyframe_plans = explain(
                &conn,
                "EXPLAIN QUERY PLAN
                 SELECT r.id FROM recording_files AS r
                 WHERE NOT EXISTS (SELECT 1 FROM storage_volume_allocations WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled')",
            )
            .await;
            assert!(
                keyframe_plans
                    .iter()
                    .any(|detail| detail.contains("object_id=?")),
                "legacy keyframe query plan must seek by object_id: {keyframe_plans:?}"
            );

            let legacy_plans = explain(
                &conn,
                "EXPLAIN QUERY PLAN
                 SELECT r.path, r.file_bytes
                 FROM recording_files AS r
                 WHERE NOT EXISTS (
                     SELECT 1 FROM storage_volume_allocations AS a
                     WHERE a.kind = 'recording' AND a.object_id = r.id AND a.state != 'cancelled'
                 )",
            )
            .await;
            assert!(
                legacy_plans
                    .iter()
                    .any(|detail| detail.contains("object_id=?")),
                "legacy_bytes query plan must seek object_id: {legacy_plans:?}"
            );

            let pending_move_plans = explain(
                &conn,
                "EXPLAIN QUERY PLAN
                 SELECT id FROM (
                     SELECT id FROM storage_volume_moves WHERE phase NOT IN ('complete','cancelled') OR receipt_acknowledged = 0
                     UNION ALL
                     SELECT q.id FROM storage_volume_archives q JOIN storage_volume_allocations a ON a.operation = q.operation
                         WHERE q.done = 0 AND a.state = 'published'
                     UNION ALL
                     SELECT operation FROM storage_image_retirements WHERE acknowledged=0
                     UNION ALL
                     SELECT operation FROM storage_recording_retirements WHERE acknowledged=0
                     UNION ALL
                     SELECT operation FROM storage_recording_recovery WHERE mode='abandon' AND acknowledged=0
                     UNION ALL
                     SELECT a.operation FROM storage_volume_allocations a WHERE a.kind='recording' AND a.state='reserved'
                         AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation=a.operation)
                     UNION ALL
                     SELECT a.operation FROM storage_volume_allocations a WHERE a.kind='thumbnail' AND a.state='reserved'
                         AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation=a.operation)
                         AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r WHERE r.operation=a.operation)
                     UNION
                     SELECT object_id FROM storage_export_cleanup WHERE acknowledged=0
                     UNION
                     SELECT i.object_id FROM storage_event_images i JOIN storage_volume_allocations a ON a.object_id=i.object_id AND a.kind='thumbnail'
                         WHERE i.active=0 AND a.state='published'
                         AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r JOIN storage_volume_allocations retired ON retired.operation=r.operation WHERE retired.object_id=i.object_id AND retired.kind='thumbnail')
                         AND NOT EXISTS(SELECT 1 FROM storage_event_images current WHERE current.object_id=i.object_id AND current.active=1)
                 ) WHERE id > 'op-00000' ORDER BY id LIMIT 64",
            )
            .await;
            assert!(
                !pending_move_plans.iter().any(|detail| {
                    detail.contains("SCAN a")
                        || detail.contains("SCAN i")
                        || detail.contains("SCAN storage_volume_allocations")
                        || detail.contains("SCAN storage_event_images")
                }),
                "PendingMoves query plan must use partial indexes on allocations and event images: {pending_move_plans:?}"
            );
        });
        drop(conn);
        drop(lease);

        let checked = RecordingCatalog::open(&db_path).unwrap();
        let handle = checked.handle();
        let legacy_started = std::time::Instant::now();
        assert_eq!(handle.legacy_recording_bytes().unwrap(), 0);
        let locations::Reply::PendingMoves(pending_moves) = handle
            .volume_location_read_only_retried(
                locations::Request::PendingMoves(locations::moves::Page {
                    after: None,
                    limit: 64,
                    include_terminal: false,
                }),
                None,
            )
            .unwrap()
        else {
            panic!("expected PendingMoves reply");
        };
        assert!(pending_moves.is_empty());
        assert!(
            legacy_started.elapsed() < std::time::Duration::from_secs(2),
            "legacy_recording_bytes and PendingMoves across 2000 allocations took {:?}",
            legacy_started.elapsed()
        );
        drop(handle);
        checked.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_stats_aggregates_files_fragments_and_events_across_concurrent_readers() {
        let root = test_dir("turso-catalog-stats-aggregates");
        let recording_a = root.join("a.mp4");
        let recording_b = root.join("b.mp4");
        let recording_c = root.join("c.mp4");
        std::fs::write(&recording_a, vec![0; 120]).unwrap();
        std::fs::hard_link(&recording_a, &recording_b).unwrap();
        std::fs::write(&recording_c, vec![0; 80]).unwrap();

        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        assert_eq!(
            handle.stats().unwrap(),
            CatalogStats {
                recording_files: 0,
                finalized_files: 0,
                active_files: 0,
                protected_files: 0,
                recording_bytes: 0,
                fragments: 0,
                fragment_bytes: 0,
                events: 0,
                open_events: 0,
                event_thumbnails: 0,
                oldest_recording_at_ms: None,
                newest_recording_at_ms: None,
            }
        );

        for (id, path, finalized) in [
            ("rec-a", &recording_a, true),
            ("rec-b", &recording_b, true),
            ("rec-c", &recording_c, false),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: "front-door/main".to_owned(),
                    source_id: Some("front-door".to_owned()),
                    logical_stream_id: Some("main".to_owned()),
                    started_at_ms: 1_000,
                    ended_at_ms: finalized.then_some(5_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 16,
                    finalized: false,
                })
                .unwrap();
            if finalized {
                handle.update_recording_path(id, path, true).unwrap();
            }
        }
        handle.set_recording_protected("rec-a", true).unwrap();
        handle
            .insert_fragment(CatalogFragment {
                recording_id: "rec-a".to_owned(),
                sequence: 1,
                start_ms: 1_000,
                duration_ms: 2_000,
                byte_offset: 16,
                byte_len: 400,
                random_access: true,
            })
            .unwrap();
        handle
            .insert_fragment(CatalogFragment {
                recording_id: "rec-c".to_owned(),
                sequence: 2,
                start_ms: 3_000,
                duration_ms: 4_000,
                byte_offset: 16,
                byte_len: 600,
                random_access: true,
            })
            .unwrap();

        let mut open_event = test_event("evt-open", 1_500);
        open_event.end_time_ms = None;
        open_event.thumbnail_filename = Some("thumb.jpg".to_owned());
        handle.insert_event(open_event).unwrap();
        handle
            .insert_event(test_event("evt-closed", 2_500))
            .unwrap();

        let expected = CatalogStats {
            recording_files: 3,
            finalized_files: 2,
            active_files: 1,
            protected_files: 1,
            recording_bytes: 120,
            fragments: 2,
            fragment_bytes: 1_000,
            events: 2,
            open_events: 1,
            event_thumbnails: 1,
            oldest_recording_at_ms: Some(1_000),
            newest_recording_at_ms: Some(7_000),
        };
        std::thread::scope(|scope| {
            let reader_a = handle.clone();
            let reader_b = handle.clone();
            let worker_a = scope.spawn(move || reader_a.stats().unwrap());
            let worker_b = scope.spawn(move || reader_b.stats().unwrap());
            assert_eq!(worker_a.join().unwrap(), expected);
            assert_eq!(worker_b.join().unwrap(), expected);
        });

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    // Trailing removed:

    #[test]
    fn configure_page_cache_sets_negative_kib_budget() {
        pollster::block_on(async {
            let database = turso::Builder::new_local(":memory:").build().await.unwrap();
            let connection = database.connect().unwrap();
            configure_connection(&connection, WRITER_CACHE_SIZE_KIB)
                .await
                .unwrap();
            let mut rows = connection.query("PRAGMA cache_size", ()).await.unwrap();
            let actual = rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap();
            assert_eq!(actual, -i64::from(WRITER_CACHE_SIZE_KIB.get()));
            drop(rows);
            let mut temp_rows = connection.query("PRAGMA temp_store", ()).await.unwrap();
            let temp_store = temp_rows
                .next()
                .await
                .unwrap()
                .unwrap()
                .get::<i64>(0)
                .unwrap();
            assert_eq!(temp_store, 2);
        });
    }

    #[test]
    fn open_catalog_configures_writer_reader_and_retention_page_caches() {
        let root = test_dir("turso-open-page-cache");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        catalog.shutdown();

        pollster::block_on(async {
            let (database, lease) = RecordingCatalog::bootstrap_database(&db_path, None).unwrap();
            let writer = connect_configured(&database, WRITER_CACHE_SIZE_KIB).unwrap();
            let reader = connect_configured(&database, READER_CACHE_SIZE_KIB).unwrap();
            let mut w_rows = writer.query("PRAGMA cache_size", ()).await.unwrap();
            assert_eq!(
                w_rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
                -i64::from(WRITER_CACHE_SIZE_KIB.get())
            );
            let mut r_rows = reader.query("PRAGMA cache_size", ()).await.unwrap();
            assert_eq!(
                r_rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
                -i64::from(READER_CACHE_SIZE_KIB.get())
            );
            drop((w_rows, r_rows, writer, reader));
            let retention = retention::connect(&database, Arc::new(lease)).unwrap();
            assert_eq!(
                retention.page_cache_kib().unwrap(),
                -i64::from(READER_CACHE_SIZE_KIB.get())
            );
        });
        std::fs::remove_dir_all(root).unwrap();
    }

    pub(super) async fn query_count(connection: &turso::Connection, sql: &str) -> i64 {
        connection
            .query(sql, ())
            .await
            .unwrap()
            .next()
            .await
            .unwrap()
            .unwrap()
            .get(0)
            .unwrap()
    }
}

#[cfg(test)]
mod turso_profile_tests {
    use super::*;
    use crate::storage::catalog::locations::{
        Allocation, Capacity, Growth, Kind, Materialization, Object, Publication, Reply, Request,
        moves::Page,
    };
    use std::time::Instant;

    fn temp_catalog_dir(prefix: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn value_text(row: &turso::Row, index: usize) -> String {
        match row.get_value(index) {
            Ok(turso::Value::Text(text)) => text,
            Ok(turso::Value::Integer(num)) => num.to_string(),
            _ => String::new(),
        }
    }

    fn inspect_explain_statement(
        conn: &turso::Connection,
        label: &str,
        sql: &str,
    ) -> (usize, Vec<String>) {
        pollster::block_on(async {
            let mut rows = conn.query(&format!("EXPLAIN {sql}"), ()).await.unwrap();
            let mut cursors = std::collections::HashMap::<i64, String>::new();
            let mut findings = Vec::new();
            let mut total_ops = 0_usize;
            while let Some(row) = rows.next().await.unwrap() {
                total_ops += 1;
                let addr: i64 = row.get(0).unwrap_or(-1);
                let opcode: String = row.get(1).unwrap_or_default();
                let p1: i64 = row.get(2).unwrap_or(-1);
                let comment = value_text(&row, 7);
                if opcode == "OpenRead" {
                    cursors.insert(p1, comment);
                } else if opcode == "OpenEphemeral" {
                    cursors.insert(p1, "ephemeral".to_owned());
                } else if opcode == "Rewind" {
                    let target = cursors.get(&p1).map_or("", String::as_str);
                    if !target.contains("ephemeral")
                        && !target.contains("recording_retention_runtime")
                        && !target.contains("recording_event_search_state")
                        && !target.contains("recording_catalog_state")
                    {
                        findings.push(format!("{label} addr={addr} Rewind [{target}]"));
                    }
                }
            }
            (total_ops, findings)
        })
    }

    fn inspect_explain_query_plan(conn: &turso::Connection, label: &str, sql: &str) -> Vec<String> {
        pollster::block_on(async {
            let mut rows = conn
                .query(&format!("EXPLAIN QUERY PLAN {sql}"), ())
                .await
                .unwrap();
            let mut scans = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                let detail: String = row.get(3).unwrap_or_default();
                if detail.contains("SCAN ") || detail.contains("(kind=?)") {
                    scans.push(format!("{label}: {detail}"));
                }
            }
            scans
        })
    }

    #[test]
    fn audit_real_catalog_explain_plans() {
        let root = temp_catalog_dir("turso-explain-audit");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        let dml_cases = [
        (
            "reserve",
            "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,bytes,intent_bytes,state,destination_path)
             VALUES ('op-x','recording','rec-x','v1',1,'k.mp4',1024,1024,'reserved','C:/v1/k.mp4')",
        ),
        (
            "upsert_recording",
            "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
             VALUES ('rec-x','cam-1/main','cam-1','main',1000,NULL,'C:\\v1\\k.mp4',0,100,0)
             ON CONFLICT(id) DO UPDATE SET stream_id=excluded.stream_id, source_id=excluded.source_id,
             logical_stream_id=excluded.logical_stream_id, started_at_ms=excluded.started_at_ms,
             ended_at_ms=excluded.ended_at_ms, path=excluded.path, init_offset=excluded.init_offset,
             init_len=excluded.init_len, finalized=excluded.finalized",
        ),
        (
            "grow_allocation",
            "UPDATE storage_volume_allocations SET bytes = 2048 WHERE operation = 'op-x' AND state = 'reserved'",
        ),
        (
            "materialize_allocation",
            "UPDATE storage_volume_allocations SET materialized_bytes = 512, file_identity = 'fid' WHERE operation = 'op-x'",
        ),
        (
            "insert_fragment",
            "INSERT INTO recording_fragments(recording_id,sequence,start_ms,duration_ms,byte_offset,byte_len,random_access)
             VALUES ('rec-x',1,1000,1000,100,200,1)",
        ),
        (
            "insert_keyframe",
            "INSERT INTO recording_keyframes(recording_id,fragment_sequence,byte_offset,byte_len)
             VALUES ('rec-x',1,100,200)",
        ),
        (
            "finalize_recording",
            "UPDATE recording_files SET finalized = 1, finalized_at_ms = 2000, ended_at_ms = 2000, file_bytes = 1024, file_identity = 'fid' WHERE id = 'rec-x'",
        ),
        (
            "publish_allocation",
            "UPDATE storage_volume_allocations SET state = 'published', bytes = 1024, file_identity = 'fid', digest = X'00', location_revision = 1 WHERE operation = 'op-x' AND state = 'reserved'",
        ),
        (
            "cancel_allocation",
            "UPDATE storage_volume_allocations SET state = 'cancelled' WHERE operation = 'op-x'",
        ),
        ("delete_recording", "DELETE FROM recording_files WHERE id = 'rec-x'"),
    ];
        let query_cases = [
        (
            "reconcile_events",
            "SELECT id FROM recording_events WHERE camera_id = 'cam-1' AND (stream IS NULL OR stream = 'cam-1/main') AND start_time_ms >= 1000 AND start_time_ms < 2000",
        ),
        (
            "pending_moves",
            "SELECT id FROM (
                SELECT id FROM storage_volume_moves WHERE phase NOT IN ('complete','cancelled') OR receipt_acknowledged = 0
                UNION ALL
                SELECT q.id FROM storage_volume_archives q JOIN storage_volume_allocations a ON a.operation = q.operation
                    WHERE q.done = 0 AND a.state = 'published'
                UNION ALL
                SELECT operation FROM storage_image_retirements WHERE acknowledged=0
                UNION ALL
                SELECT operation FROM storage_recording_retirements WHERE acknowledged=0
                UNION ALL
                SELECT operation FROM storage_recording_recovery WHERE mode='abandon' AND acknowledged=0
                UNION ALL
                SELECT a.operation FROM storage_volume_allocations a WHERE a.kind='recording' AND a.state='reserved'
                    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation=a.operation)
                UNION ALL
                SELECT a.operation FROM storage_volume_allocations a WHERE a.kind='thumbnail' AND a.state='reserved'
                    AND NOT EXISTS(SELECT 1 FROM storage_volume_moves m WHERE m.destination_operation=a.operation)
                    AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r WHERE r.operation=a.operation)
                UNION
                SELECT object_id FROM storage_export_cleanup WHERE acknowledged=0
                UNION
                SELECT i.object_id FROM storage_event_images i JOIN storage_volume_allocations a ON a.object_id=i.object_id AND a.kind='thumbnail'
                    WHERE i.active=0 AND a.state='published'
                    AND NOT EXISTS(SELECT 1 FROM storage_image_retirements r JOIN storage_volume_allocations retired ON retired.operation=r.operation WHERE retired.object_id=i.object_id AND retired.kind='thumbnail')
                    AND NOT EXISTS(SELECT 1 FROM storage_event_images current WHERE current.object_id=i.object_id AND current.active=1)
            ) WHERE id > 'op-00000' ORDER BY id LIMIT 64",
        ),
        (
            "usage",
            "SELECT id, allocated_bytes, reserved_bytes, filesystem, draining, operator_draining FROM storage_volume_bindings ORDER BY id LIMIT 17",
        ),
        (
            "unowned_bytes",
            "SELECT total_bytes FROM recording_unowned_byte_total WHERE singleton=1",
        ),
        (
            "lookup",
            "SELECT operation, volume_id, generation, relative_key, location_revision, bytes, file_identity, digest
             FROM storage_volume_allocations WHERE kind='recording' AND object_id='rec-x' AND state='published'",
        ),
        (
            "stats",
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN finalized = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN finalized = 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN protected != 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(file_bytes), 0), MIN(started_at_ms), MAX(COALESCE(ended_at_ms, started_at_ms))
             FROM recording_files",
        ),
    ];

        eprintln!("=== EXPLAIN AUDIT START ===");
        for (label, sql) in dml_cases {
            let (ops, findings) = inspect_explain_statement(&conn, label, sql);
            eprintln!(
                "  DML {label:22}: {ops:4} VDBE ops, {} Rewind findings",
                findings.len()
            );
            for finding in &findings {
                eprintln!("    WARN {finding}");
            }
            assert!(
                findings.is_empty(),
                "unexpected Rewind cursor scan in DML `{label}`: {findings:?}"
            );
        }
        for (label, sql) in query_cases {
            let scans = inspect_explain_query_plan(&conn, label, sql);
            let (ops, _) = inspect_explain_statement(&conn, label, sql);
            eprintln!(
                "  QRY {label:22}: {ops:4} VDBE ops, {} EQP scan findings",
                scans.len()
            );
            for scan in &scans {
                eprintln!("    WARN {scan}");
            }
            if matches!(label, "reconcile_events" | "unowned_bytes" | "lookup") {
                assert!(
                    scans.is_empty(),
                    "unexpected table scan in query `{label}`: {scans:?}"
                );
            }
        }
        eprintln!("=== EXPLAIN AUDIT END ===");
        drop(conn);
        drop(lease);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn seed_benchmark_corpus(db_path: &Path, vol_root: &Path) {
        let mut lease = authority::Lease::acquire(db_path).unwrap();
        let conn = lease.connect().unwrap();
        let vol_root_str = vol_root.to_string_lossy().replace('\\', "/");
        let policy = "{\"tier\":\"default\",\"rule\":\"standard\",\"padding\":\"".to_owned()
            + &"x".repeat(400)
            + "\"}";
        pollster::block_on(async {
            conn.execute_batch("BEGIN IMMEDIATE").await.unwrap();
            conn.execute(
            "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
             VALUES ('v1',1,?1,'ntfs','vol-1',1,0)",
            [vol_root_str.as_str()],
        )
        .await
        .unwrap();
            let mut s_alloc = conn
            .prepare(
                "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state,file_identity,digest,location_revision)
                 VALUES (?1,'recording',?2,'v1',1,?3,?4,1024,1024,'published','fid',?5,1)",
            )
            .await
            .unwrap();
            let mut s_arch = conn
            .prepare(
                "INSERT INTO storage_volume_archives(id,operation,policy,done) VALUES (?1,?2,?3,1)",
            )
            .await
            .unwrap();
            let mut s_rec = conn
            .prepare(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,finalized_at_ms,file_bytes)
                 VALUES (?1,'cam-0/main','cam-0','main',?2,?3,?4,0,100,1,?3,1024)",
            )
            .await
            .unwrap();
            let mut s_cov_f = conn
            .prepare("INSERT INTO recording_coverage_files(recording_id,stream_id,source_id,logical_stream_id,fragment_count,fragment_bytes,coverage_ms,committed_at_ms) VALUES (?1,'cam-0/main','cam-0','main',10,1024,10000,?2)")
            .await
            .unwrap();
            let mut s_cov_r = conn
            .prepare("INSERT INTO recording_coverage_ranges(recording_id,start_ms,end_ms) VALUES (?1,?2,?3)")
            .await
            .unwrap();
            let mut s_frag = conn
            .prepare("INSERT INTO recording_fragments(recording_id,sequence,start_ms,duration_ms,byte_offset,byte_len,random_access) VALUES (?1,?2,?3,1000,?4,100,1)")
            .await
            .unwrap();
            let mut s_kf = conn
            .prepare("INSERT INTO recording_keyframes(recording_id,fragment_sequence,byte_offset,byte_len) VALUES (?1,?2,?3,64)")
            .await
            .unwrap();
            let mut s_recov = conn
            .prepare("INSERT INTO storage_recording_recovery(operation,recording_id,mode,original_bytes,retained_bytes,last_sequence,file_identity,digest,complete,acknowledged) VALUES (?1,?2,'seal',1024,1024,1,'fid',?3,1,1)")
            .await
            .unwrap();
            let digest = vec![7_u8; 32];
            for i in 0..2_000_i64 {
                let op = format!("seed-op-{i:05}");
                let rec = format!("seed-rec-{i:05}");
                let rel = format!("f{i:05}.mp4");
                let dest = format!("{vol_root_str}/{rel}");
                let start = i * 10_000;
                let end = start + 10_000;
                s_alloc
                    .execute(turso::params![
                        op.as_str(),
                        rec.as_str(),
                        rel.as_str(),
                        dest.as_str(),
                        digest.clone()
                    ])
                    .await
                    .unwrap();
                s_arch
                    .execute([
                        format!("arch-{i:05}").as_str(),
                        op.as_str(),
                        policy.as_str(),
                    ])
                    .await
                    .unwrap();
                s_rec
                    .execute(turso::params![rec.as_str(), start, end, dest.as_str()])
                    .await
                    .unwrap();
                s_cov_f
                    .execute(turso::params![rec.as_str(), end])
                    .await
                    .unwrap();
                s_cov_r
                    .execute(turso::params![rec.as_str(), start, end])
                    .await
                    .unwrap();
                for seq in 0..10_i64 {
                    s_frag
                        .execute(turso::params![
                            rec.as_str(),
                            seq,
                            start + seq * 1000,
                            100 + seq * 100
                        ])
                        .await
                        .unwrap();
                    s_kf.execute(turso::params![rec.as_str(), seq, 100 + seq * 100])
                        .await
                        .unwrap();
                }
                if i < 100 {
                    s_recov
                        .execute(turso::params![op.as_str(), rec.as_str(), digest.clone()])
                        .await
                        .unwrap();
                }
            }
            let mut s_evt = conn
            .prepare("INSERT INTO recording_events(id,camera_id,stream,source,kind,start_time_ms,end_time_ms,payload_json) VALUES (?1,'cam-0','cam-0/main','motion','person',?2,?3,'{}')")
            .await
            .unwrap();
            for e in 0..200_i64 {
                s_evt
                    .execute(turso::params![
                        format!("evt-{e:04}"),
                        e * 100_000,
                        e * 100_000 + 5_000
                    ])
                    .await
                    .unwrap();
            }
            conn.execute_batch("COMMIT").await.unwrap();
        });
    }

    fn report_percentiles(name: &str, samples: &mut [Duration]) {
        samples.sort_unstable();
        let total: Duration = samples.iter().sum();
        let p50 = samples[samples.len() / 2];
        let p95 = samples[(samples.len() * 95) / 100];
        eprintln!(
            "  {name:24}: count={:4} total={total:?} p50={p50:?} p95={p95:?}",
            samples.len()
        );
    }

    #[test]
    #[ignore = "profiling benchmark; run explicitly in --release with --ignored --nocapture"]
    fn turso_workload_profile_benchmark() {
        let root = temp_catalog_dir("turso-workload-bench");
        let db_path = root.join("catalog.db");
        let vol_root = root.join("media");
        std::fs::create_dir_all(&vol_root).unwrap();
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        seed_benchmark_corpus(&db_path, &vol_root);

        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        let cap = || Capacity {
            ledger_revision: match handle.volume_location(Request::Revision).unwrap() {
                Reply::Revision(rev) => rev,
                _ => unreachable!(),
            },
            observed_at: Instant::now(),
            available_bytes: 100_000_000_000,
            filesystem: "ntfs".into(),
            root_identity: "vol-1".into(),
        };

        let mut reserve_t = Vec::new();
        let mut upsert_t = Vec::new();
        let mut grow_t = Vec::new();
        let mut mat_t = Vec::new();
        let mut batch_t = Vec::new();
        let mut finalize_t = Vec::new();
        let mut usage_t = Vec::new();
        let mut legacy_t = Vec::new();

        let total_write_started = Instant::now();
        for i in 0..50_u64 {
            let op = format!("bench-op-{i:04}");
            let rec = format!("bench-rec-{i:04}");
            let rel = format!("bench-{i:04}.mp4");
            let path = vol_root.join(&rel);
            let c = cap();

            let t = Instant::now();
            handle
                .volume_location(Request::Reserve(Allocation {
                    operation: op.clone(),
                    object: Object {
                        kind: Kind::Recording,
                        id: rec.clone(),
                    },
                    volume: "v1".into(),
                    generation: 1,
                    relative_key: rel,
                    bytes: 512,
                    capacity: c.clone(),
                }))
                .unwrap();
            reserve_t.push(t.elapsed());

            let t = Instant::now();
            handle
                .upsert_recording(CatalogRecording {
                    id: rec.clone(),
                    stream_id: "cam-0/main".into(),
                    source_id: Some("cam-0".into()),
                    logical_stream_id: Some("main".into()),
                    started_at_ms: 50_000_000 + i64::try_from(i).unwrap() * 20_000,
                    ended_at_ms: None,
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 100,
                    finalized: false,
                })
                .unwrap();
            upsert_t.push(t.elapsed());

            let t = Instant::now();
            handle
                .volume_location(Request::Grow(Growth {
                    operation: op.clone(),
                    bytes: 4096,
                    capacity: cap(),
                }))
                .unwrap();
            grow_t.push(t.elapsed());

            let t = Instant::now();
            handle
                .volume_location(Request::Materialize(Materialization {
                    operation: op.clone(),
                    bytes: 2048,
                    file_identity: format!("fid-{i}"),
                }))
                .unwrap();
            mat_t.push(t.elapsed());

            for b in 0..10_u64 {
                let items = (0..2_u64)
                    .map(|k| {
                        let seq = b * 2 + k;
                        let start = 50_000_000
                            + i64::try_from(i).unwrap() * 20_000
                            + i64::try_from(seq).unwrap() * 1000;
                        (
                            CatalogFragment {
                                recording_id: rec.clone(),
                                sequence: seq,
                                start_ms: start,
                                duration_ms: 1000,
                                byte_offset: 100 + seq * 100,
                                byte_len: 100,
                                random_access: true,
                            },
                            CatalogKeyframe {
                                recording_id: rec.clone(),
                                fragment_sequence: seq,
                                byte_offset: 100 + seq * 100,
                                byte_len: 64,
                            },
                        )
                    })
                    .collect();
                let t = Instant::now();
                handle.insert_fragments_with_keyframes(items).unwrap();
                batch_t.push(t.elapsed());
            }

            let t = Instant::now();
            handle
                .volume_location(Request::Finalize(Publication {
                    operation: op,
                    bytes: 2048,
                    file_identity: format!("fid-{i}"),
                    digest: [9_u8; 32],
                }))
                .unwrap();
            finalize_t.push(t.elapsed());

            let t = Instant::now();
            handle
                .volume_location_read_only_retried(Request::Usage, None)
                .unwrap();
            usage_t.push(t.elapsed());

            let t = Instant::now();
            assert_eq!(handle.legacy_recording_bytes().unwrap(), 0);
            legacy_t.push(t.elapsed());
        }
        let write_wall = total_write_started.elapsed();

        let mut pending_t = Vec::new();
        let mut stats_t = Vec::new();
        let mut lookup_t = Vec::new();
        for _ in 0..20 {
            let t = Instant::now();
            handle
                .volume_location_read_only_retried(
                    Request::PendingMoves(Page {
                        after: None,
                        limit: 64,
                        include_terminal: false,
                    }),
                    None,
                )
                .unwrap();
            pending_t.push(t.elapsed());

            let t = Instant::now();
            handle.stats().unwrap();
            stats_t.push(t.elapsed());
        }
        for i in 0..100 {
            let t = Instant::now();
            handle
                .volume_location_read_only_retried(
                    Request::Lookup(Object {
                        kind: Kind::Recording,
                        id: format!("seed-rec-{:05}", i % 100),
                    }),
                    None,
                )
                .unwrap();
            lookup_t.push(t.elapsed());
        }

        // Concurrent mix: reader thread hammers PendingMoves/Usage/Lookup while writer runs batches.
        let reader_handle = handle.clone();
        let stop_reader = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_reader);
        let reader_join = std::thread::spawn(move || {
            let mut ops = 0_u64;
            while !stop_clone.load(Ordering::Relaxed) {
                let _ = reader_handle.volume_location_read_only_retried(
                    Request::PendingMoves(Page {
                        after: None,
                        limit: 64,
                        include_terminal: false,
                    }),
                    None,
                );
                let _ = reader_handle.volume_location_read_only_retried(Request::Usage, None);
                let _ = reader_handle.volume_location_read_only_retried(
                    Request::Lookup(Object {
                        kind: Kind::Recording,
                        id: "seed-rec-00001".into(),
                    }),
                    None,
                );
                ops += 3;
            }
            ops
        });
        let concurrent_started = Instant::now();
        let mut concurrent_batch_t = Vec::new();
        for b in 0..200_u64 {
            let items = vec![
                (
                    CatalogFragment {
                        recording_id: "bench-rec-0000".into(),
                        sequence: 100 + b * 2,
                        start_ms: 90_000_000 + i64::try_from(b).unwrap() * 2000,
                        duration_ms: 1000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "bench-rec-0000".into(),
                        fragment_sequence: 100 + b * 2,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                ),
                (
                    CatalogFragment {
                        recording_id: "bench-rec-0000".into(),
                        sequence: 101 + b * 2,
                        start_ms: 90_001_000 + i64::try_from(b).unwrap() * 2000,
                        duration_ms: 1000,
                        byte_offset: 200,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "bench-rec-0000".into(),
                        fragment_sequence: 101 + b * 2,
                        byte_offset: 200,
                        byte_len: 64,
                    },
                ),
            ];
            let t = Instant::now();
            handle.insert_fragments_with_keyframes(items).unwrap();
            concurrent_batch_t.push(t.elapsed());
        }
        let concurrent_wall = concurrent_started.elapsed();
        stop_reader.store(true, Ordering::Relaxed);
        let reader_ops = reader_join.join().unwrap();

        eprintln!("=== WORKLOAD PROFILE REPORT (2000 seed recs, 20000 frags, 2000 archives) ===");
        eprintln!("  lifecycle_wall (50 recs): {write_wall:?}");
        report_percentiles("Reserve", &mut reserve_t);
        report_percentiles("UpsertRecording", &mut upsert_t);
        report_percentiles("Grow", &mut grow_t);
        report_percentiles("Materialize", &mut mat_t);
        report_percentiles("InsertFragBatch(2)", &mut batch_t);
        report_percentiles("Finalize", &mut finalize_t);
        report_percentiles("Usage", &mut usage_t);
        report_percentiles("LegacyRecordingBytes", &mut legacy_t);
        report_percentiles("PendingMoves(64)", &mut pending_t);
        report_percentiles("Stats", &mut stats_t);
        report_percentiles("Lookup", &mut lookup_t);
        eprintln!(
            "  concurrent_200_batches: wall={concurrent_wall:?}, concurrent_reader_ops={reader_ops}"
        );
        report_percentiles("ConcurrentFragBatch(2)", &mut concurrent_batch_t);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    fn current_capacity(handle: &RecordingCatalogHandle) -> Capacity {
        let Reply::Revision(ledger_revision) = handle.volume_location(Request::Revision).unwrap()
        else {
            panic!("expected revision reply");
        };
        Capacity {
            ledger_revision,
            observed_at: Instant::now(),
            available_bytes: 100_000_000,
            filesystem: "ntfs".into(),
            root_identity: "vol-1".into(),
        }
    }

    fn bind_test_volume(handle: &RecordingCatalogHandle, vol_root: &Path) {
        use crate::storage::catalog::locations::Binding;

        handle
            .volume_location(Request::Bind(Binding {
                id: "v1".into(),
                generation: 1,
                root: vol_root.to_path_buf(),
                filesystem: "ntfs".into(),
                root_identity: "vol-1".into(),
                writable: true,
                draining: false,
                limit_bytes: None,
                minimum_free_bytes: 0,
            }))
            .unwrap();
    }

    fn reserve_and_finalize_test_recording(handle: &RecordingCatalogHandle, vol_root: &Path) {
        let rec_path = vol_root.join("rec-1.mp4");
        handle
            .volume_location(Request::Reserve(Allocation {
                operation: "op-1".into(),
                object: Object {
                    kind: Kind::Recording,
                    id: "rec-1".into(),
                },
                volume: "v1".into(),
                generation: 1,
                relative_key: "rec-1.mp4".into(),
                bytes: 1024,
                capacity: current_capacity(handle),
            }))
            .unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-1".into(),
                stream_id: "cam-1/main".into(),
                source_id: Some("cam-1".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 1_000,
                ended_at_ms: None,
                path: rec_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 100,
                finalized: false,
            })
            .unwrap();
        handle
            .volume_location(Request::Finalize(Publication {
                operation: "op-1".into(),
                bytes: 1024,
                file_identity: "fid-1".into(),
                digest: [7_u8; 32],
            }))
            .unwrap();
    }

    #[test]
    fn read_only_volume_location_observes_committed_writes_and_falls_back_when_uncached() {
        let root = temp_catalog_dir("turso-read-only-routing");
        let db_path = root.join("catalog.db");
        let vol_root = root.join("vol");
        std::fs::create_dir_all(&vol_root).unwrap();
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        bind_test_volume(&handle, &vol_root);
        reserve_and_finalize_test_recording(&handle, &vol_root);

        let Reply::Location(Some(loc)) = handle
            .volume_location(Request::Lookup(Object {
                kind: Kind::Recording,
                id: "rec-1".into(),
            }))
            .unwrap()
        else {
            panic!("expected Lookup via search connection to see Finalize commit immediately");
        };
        assert_eq!(loc.bytes, 1024);
        let Reply::Usage(usage) = handle.volume_location(Request::Usage).unwrap() else {
            panic!("expected usage reply");
        };
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].allocated_bytes, 1024);

        // Pre-inserting a recording before reserving its allocation sets unowned total to NULL,
        // exercising LegacyRecordingBytes fallback from search_tx back to tx.
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-adopt".into(),
                stream_id: "cam-1/main".into(),
                source_id: Some("cam-1".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 2_000,
                ended_at_ms: None,
                path: vol_root.join("adopt.mp4").to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 0,
                finalized: false,
            })
            .unwrap();
        handle
            .volume_location(Request::Reserve(Allocation {
                operation: "op-adopt".into(),
                object: Object {
                    kind: Kind::Recording,
                    id: "rec-adopt".into(),
                },
                volume: "v1".into(),
                generation: 1,
                relative_key: "adopt.mp4".into(),
                bytes: 512,
                capacity: current_capacity(&handle),
            }))
            .unwrap();
        assert_eq!(handle.legacy_recording_bytes().unwrap(), 0);
        assert_eq!(handle.legacy_recording_bytes().unwrap(), 0);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
