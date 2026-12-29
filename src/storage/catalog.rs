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
pub mod event_deletion;
mod event_write;
pub mod locations;
pub mod maintenance;
mod native_close;
mod read_cache;
pub(crate) mod readers;
pub(crate) mod relocation;
pub mod retention;
pub mod retention_bookmarks;
pub mod workflow;

// ponytail: Turso caches immutable Arc<PreparedProgram> per connection and mints a fresh
// Statement per call (resetting on Drop). Static SQL literals bound the internal cache.
async fn execute_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
) -> anyhow::Result<u64> {
    let mut stmt = connection.prepare_cached(sql).await?;
    Ok(stmt.execute(params).await?)
}

async fn query_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
) -> anyhow::Result<turso::Rows> {
    let mut stmt = connection.prepare_cached(sql).await?;
    Ok(stmt.query(params).await?)
}

async fn query_optional_row_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
) -> anyhow::Result<Option<turso::Row>> {
    let mut stmt = connection.prepare_cached(sql).await?;
    let mut rows = stmt.query(params).await?;
    let first = rows.next().await?;
    if first.is_some() {
        // Drain remaining rows so Turso finalizes the VM state cleanly before Drop.
        while rows.next().await?.is_some() {}
    }
    Ok(first)
}

use read_cache::CatalogReadCache;

const COMMAND_CAPACITY: usize = 256;
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const WRITER_CACHE_SIZE_KIB: std::num::NonZeroU32 = std::num::NonZeroU32::new(32_768).unwrap();
const READER_CACHE_SIZE_KIB: std::num::NonZeroU32 = std::num::NonZeroU32::new(16_384).unwrap();
const LOCATION_READER_CACHE_SIZE_KIB: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(8_192).unwrap();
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
        #[serde(default)]
        global_search_mutation_revision: i64,
        last_start_time_ms: i64,
        last_event_id: String,
    },
    Text {
        fingerprint: String,
        event_snapshot_rowid: i64,
        search_revision: i64,
        #[serde(default)]
        global_search_mutation_revision: i64,
        last_start_time_ms: i64,
        last_event_id: String,
    },
    Semantic {
        fingerprint: String,
        event_snapshot_rowid: i64,
        embedding_snapshot_rowid: i64,
        search_revision: i64,
        #[serde(default)]
        global_search_mutation_revision: i64,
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
    location_read_tx: SyncSender<LocationReadCommand>,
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
    location_read_thread: Option<JoinHandle<()>>,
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
    UpsertRecordings {
        recordings: Vec<CatalogRecording>,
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
        event: Box<TimelineEvent>,
        publication: Option<EventPublicationIdentity>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    InsertEvents {
        events: Vec<TimelineEvent>,
        reply: SyncSender<anyhow::Result<()>>,
    },
    InsertEventPreservingAttachments {
        event: Box<TimelineEvent>,
        reply: SyncSender<anyhow::Result<TimelineEvent>>,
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
    RetentionBookmark {
        command: retention_bookmarks::Command,
    },
    CountRetentionHeldRecordings {
        reply: SyncSender<anyhow::Result<u64>>,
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
    PreviewEventDeletion {
        actor_id: String,
        filter: event_deletion::EventDeletionFilter,
        reply: SyncSender<anyhow::Result<event_deletion::EventDeletionPreview>>,
    },
    ConfirmEventDeletion {
        request: event_deletion::EventDeletionConfirmRequest,
        reply: SyncSender<anyhow::Result<event_deletion::EventDeletionConfirmResult>>,
    },
    #[cfg(test)]
    Snapshot {
        destination: PathBuf,
        maximum_bytes: u64,
        reply: SyncSender<anyhow::Result<u64>>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct RecordingSegmentQuery {
    pub source_id: String,
    pub logical_stream_id: Option<String>,
    pub stream_ids: Vec<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub after_started_at_ms: Option<i64>,
    pub after_id: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct RecordingSegmentRecord {
    pub recording_id: String,
    pub stream_id: String,
    pub source_id: Option<String>,
    pub logical_stream_id: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub path: String,
    pub init_offset: u64,
    pub init_len: u64,
    pub file_bytes: u64,
    pub finalized: bool,
    pub protected: bool,
    pub pinned: bool,
    pub cleanup_pending: bool,
    pub archive_state: Option<String>,
    pub archive_target_id: Option<String>,
    pub local_evicted: bool,
}

#[derive(Debug, Clone)]
pub struct RecordingSegmentPage {
    pub segments: Vec<RecordingSegmentRecord>,
    pub next_cursor: Option<(i64, String)>,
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
    RetentionBookmarks {
        query: retention_bookmarks::RetentionBookmarkQuery,
        reply: SyncSender<anyhow::Result<retention_bookmarks::RetentionBookmarkPage>>,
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
    ListRecordingSegments {
        query: RecordingSegmentQuery,
        reply: SyncSender<anyhow::Result<RecordingSegmentPage>>,
    },
    Shutdown,
}

enum LocationReadCommand {
    Execute {
        request: Box<locations::Request>,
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

fn connect_location_reader(database: &turso::Database) -> anyhow::Result<turso::Connection> {
    let connection = connect_configured(database, LOCATION_READER_CACHE_SIZE_KIB)?;
    pollster::block_on(connection.execute_batch("PRAGMA query_only = 1"))?;
    Ok(connection)
}

fn spawn_location_reader(
    database: &turso::Database,
    rx: Receiver<LocationReadCommand>,
    lease: Arc<authority::Lease>,
) -> anyhow::Result<JoinHandle<()>> {
    let connection = connect_location_reader(database)?;
    Ok(std::thread::Builder::new()
        .name("recording-catalog-locations".to_owned())
        .spawn(move || {
            let _lease = lease;
            run_location_read_catalog(connection, rx);
        })?)
}

fn spawn_writer_thread(
    connection: turso::Connection,
    rx: Receiver<Command>,
    readers: Arc<readers::Registry>,
    read_cache: Arc<CatalogReadCache>,
    lease: Arc<authority::Lease>,
    semantic_available: Arc<AtomicBool>,
) -> anyhow::Result<JoinHandle<()>> {
    Ok(std::thread::Builder::new()
        .name("recording-catalog".to_owned())
        .spawn(move || {
            run_catalog(
                connection,
                rx,
                readers,
                &read_cache,
                &lease,
                &semantic_available,
            );
        })?)
}

fn spawn_search_thread(
    connection: turso::Connection,
    rx: Receiver<SearchCommand>,
    read_cache: Arc<CatalogReadCache>,
    semantic_available: Arc<AtomicBool>,
    lease: Arc<authority::Lease>,
) -> anyhow::Result<JoinHandle<()>> {
    Ok(std::thread::Builder::new()
        .name("recording-catalog-search".to_owned())
        .spawn(move || {
            let _lease = lease;
            run_search_catalog(connection, rx, &read_cache, &semantic_available);
        })?)
}

fn spawn_backfill_thread(
    handle: &RecordingCatalogHandle,
    legacy_recordings: Vec<LegacyRecording>,
    maintenance_shutdown: &Arc<AtomicBool>,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    (!legacy_recordings.is_empty())
        .then(|| {
            let (h, s) = (handle.clone(), Arc::clone(maintenance_shutdown));
            std::thread::Builder::new()
                .name("recording-catalog-backfill".to_owned())
                .spawn(move || backfill_legacy_recordings(h, legacy_recordings, s))
        })
        .transpose()
        .map_err(Into::into)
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
        // ponytail: Authority lease verifies durability with FULL. WAL schema init and runtime
        // batches stay crash-safe and idempotent under NORMAL without per-DDL fsyncs.
        pollster::block_on(connection.execute("PRAGMA synchronous = NORMAL", ()))?;
        let (legacy_recordings, semantic_ok) = pollster::block_on(prepare_catalog(&connection))?;

        let (tx, rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (search_tx, search_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (location_read_tx, location_read_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let readers = Arc::new(readers::Registry::new(&lease));
        let read_cache = Arc::new(CatalogReadCache::new());
        let maintenance_shutdown = Arc::new(AtomicBool::new(false));
        let semantic_available = Arc::new(AtomicBool::new(semantic_ok));
        let retention_connection = retention::connect(&database, Arc::clone(&lease))?;
        let handle = RecordingCatalogHandle {
            legacy_cleanup: Arc::default(),
            tx,
            search_tx,
            location_read_tx,
            readers: Arc::clone(&readers),
            read_cache: Arc::clone(&read_cache),
            retention: Arc::downgrade(&retention_connection),
            retention_shutdown: maintenance_shutdown.clone(),
            semantic_available: Arc::clone(&semantic_available),
        };
        // Construct Self before spawning so Drop joins any already-started workers if a later spawn fails.
        let mut catalog = Self {
            handle,
            thread: None,
            maintenance_shutdown,
            retention_connection: Some(retention_connection),
            maintenance: None,
            search_thread: None,
            location_read_thread: None,
        };
        catalog.location_read_thread = Some(spawn_location_reader(
            &database,
            location_read_rx,
            Arc::clone(&lease),
        )?);
        catalog.thread = Some(spawn_writer_thread(
            connection,
            rx,
            readers,
            Arc::clone(&read_cache),
            Arc::clone(&lease),
            Arc::clone(&semantic_available),
        )?);
        catalog.search_thread = Some(spawn_search_thread(
            search_connection,
            search_rx,
            read_cache,
            semantic_available,
            lease,
        )?);
        catalog.maintenance = spawn_backfill_thread(
            &catalog.handle,
            legacy_recordings,
            &catalog.maintenance_shutdown,
        )?;
        Ok(catalog)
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
        let _ = self
            .handle
            .location_read_tx
            .send(LocationReadCommand::Shutdown);
        if let Some(location_read_thread) = self.location_read_thread.take()
            && location_read_thread.join().is_err()
        {
            tracing::error!("recording catalog location reader thread panicked");
        }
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
        let (location_read_tx, _) = mpsc::sync_channel(1);
        Self::test_handle_with_location_reader(tx, search_tx, location_read_tx)
    }

    #[cfg(test)]
    fn test_handle_with_location_reader(
        tx: SyncSender<Command>,
        search_tx: SyncSender<SearchCommand>,
        location_read_tx: SyncSender<LocationReadCommand>,
    ) -> Self {
        Self {
            legacy_cleanup: Arc::default(),
            readers: Arc::new(readers::Registry::default()),
            read_cache: Arc::new(CatalogReadCache::new()),
            tx,
            search_tx,
            location_read_tx,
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

    /// Upserts a bounded batch of recordings in one catalog transaction.
    #[tracing::instrument(level = "trace", skip_all)]
    pub fn upsert_recordings(&self, recordings: Vec<CatalogRecording>) -> anyhow::Result<()> {
        if recordings.is_empty() {
            return Ok(());
        }
        anyhow::ensure!(
            recordings.len() <= 4_096,
            "recording batch exceeds bounded limit"
        );
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::UpsertRecordings { recordings, reply })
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

    pub fn list_recording_segments(
        &self,
        query: RecordingSegmentQuery,
    ) -> anyhow::Result<RecordingSegmentPage> {
        anyhow::ensure!(
            query.start_ms < query.end_ms,
            "segment query start_ms must precede end_ms"
        );
        anyhow::ensure!(
            (1..=100).contains(&query.limit),
            "segment query limit must be between 1 and 100"
        );
        let (reply, response) = mpsc::sync_channel(1);
        self.search_tx
            .send(SearchCommand::ListRecordingSegments { query, reply })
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
                event: Box::new(event),
                publication: None,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    /// Inserts a bounded batch of events in one catalog transaction.
    pub fn insert_events(&self, events: Vec<TimelineEvent>) -> anyhow::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        anyhow::ensure!(events.len() <= 4_096, "event batch exceeds bounded limit");
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertEvents { events, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    pub fn insert_event_preserving_attachments(
        &self,
        event: TimelineEvent,
    ) -> anyhow::Result<TimelineEvent> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::InsertEventPreservingAttachments {
                event: Box::new(event),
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
                event: Box::new(event),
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

    #[tracing::instrument(level = "trace", skip_all)]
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

    pub(crate) fn count_retention_held_recordings(&self) -> anyhow::Result<u64> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::CountRetentionHeldRecordings { reply })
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

    /// Snapshots up to 1,000 eligible events into a durable plan for permanent deletion.
    pub fn preview_event_deletion(
        &self,
        actor_id: &str,
        filter: event_deletion::EventDeletionFilter,
    ) -> anyhow::Result<event_deletion::EventDeletionPreview> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::PreviewEventDeletion {
                actor_id: actor_id.to_owned(),
                filter,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv()
            .map_err(|_| anyhow::anyhow!("recording catalog stopped before replying"))?
    }

    /// Executes a previously previewed event deletion plan in bounded transactions.
    pub fn confirm_event_deletion(
        &self,
        request: event_deletion::EventDeletionConfirmRequest,
    ) -> anyhow::Result<event_deletion::EventDeletionConfirmResult> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .send(Command::ConfirmEventDeletion { request, reply })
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
                    locations::execute(&connection, request, deadline).await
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
                    upsert_recording(&connection, recording).await
                });
                if result.is_ok() {
                    read_cache.on_upsert_recording(&snapshot);
                }
                let _ = reply.send(result);
            }
            Command::UpsertRecordings { recordings, reply } => {
                let snapshots = recordings.clone();
                let result = pollster::block_on(async {
                    connection.execute_batch("BEGIN IMMEDIATE").await?;
                    let outcome = async {
                        for recording in recordings {
                            readers::ensure_path_change_idle(
                                &connection,
                                &readers,
                                &recording.id,
                                &recording.path,
                            )
                            .await?;
                            upsert_recording(&connection, recording).await?;
                        }
                        anyhow::Ok(())
                    }
                    .await;
                    match outcome {
                        Ok(()) => connection.execute_batch("COMMIT").await.map_err(Into::into),
                        Err(error) => {
                            let _ = connection.execute_batch("ROLLBACK").await;
                            Err(error)
                        }
                    }
                });
                if result.is_ok() {
                    for snapshot in &snapshots {
                        read_cache.on_upsert_recording(snapshot);
                    }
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
                let result = pollster::block_on(insert_fragment_and_record(&connection, fragment));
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
                let result =
                    pollster::block_on(insert_fragments_with_keyframes(&connection, items));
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
                    let mut rows = query_cached(
                        &connection,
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
                let result = pollster::block_on(insert_event(&connection, *event, publication));
                if result.is_ok() {
                    read_cache.invalidate_event_stats();
                }
                let _ = reply.send(result);
            }
            Command::InsertEvents { events, reply } => {
                let result = pollster::block_on(event_write::insert_batch(&connection, events));
                if result.is_ok() {
                    read_cache.invalidate_event_stats();
                }
                let _ = reply.send(result);
            }
            Command::InsertEventPreservingAttachments { event, reply } => {
                let result = pollster::block_on(event_write::insert_preserving_attachments(
                    &connection,
                    *event,
                ));
                if result.is_ok() {
                    read_cache.invalidate_event_stats();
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
                    read_cache.invalidate_event_stats();
                }
                let _ = reply.send(result);
            }
            Command::CloseNativeEvents { endings, reply } => {
                let result = pollster::block_on(close_native_events(&connection, &endings));
                if result.is_ok() {
                    read_cache.invalidate_event_stats();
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
                    read_cache.invalidate_event_stats();
                }
                let _ = reply.send(result);
            }
            Command::DetachEventThumbnail { id, reply } => {
                let result = pollster::block_on(detach_event_thumbnail(&connection, &id));
                if result.is_ok() {
                    read_cache.invalidate_event_stats();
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
                    read_cache.invalidate_event_stats();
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
                    read_cache.invalidate_file_stats();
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
                    read_cache.invalidate_file_stats();
                }
                let _ = reply.send(result);
            }
            Command::RetentionBookmark { command } => {
                let _ = pollster::block_on(retention_bookmarks::execute(
                    &connection,
                    command,
                    read_cache,
                ));
            }
            Command::CountRetentionHeldRecordings { reply } => {
                let _ = reply.send(pollster::block_on(count_retention_held_recordings(
                    &connection,
                )));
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
                if pollster::block_on(analytics::execute_write(&connection, command)) {
                    read_cache.invalidate_event_stats();
                }
            }
            Command::PreviewEventDeletion {
                actor_id,
                filter,
                reply,
            } => {
                let outcome = pollster::block_on(event_write::preview_event_deletion(
                    &connection,
                    &actor_id,
                    intent_epoch.id(),
                    filter,
                ));
                let _ = reply.send(outcome);
            }
            Command::ConfirmEventDeletion { request, reply } => {
                let outcome = pollster::block_on(event_write::confirm_event_deletion(
                    &connection,
                    intent_epoch.id(),
                    request,
                ));
                if outcome.is_ok() {
                    read_cache.invalidate_event_stats();
                }
                let _ = reply.send(outcome);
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
    while let Ok(command) = rx.recv() {
        match command {
            SearchCommand::Maintenance(request) => maintenance::read(&connection, request),
            SearchCommand::Analytics(command) => {
                pollster::block_on(analytics::execute_read(&connection, command));
            }
            SearchCommand::Bookmarks { query, reply } => {
                let _ = reply.send(pollster::block_on(workflow::list_bookmarks(
                    &connection,
                    &query,
                )));
            }
            SearchCommand::RetentionBookmarks { query, reply } => {
                let _ = reply.send(pollster::block_on(retention_bookmarks::list(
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
            SearchCommand::ListRecordingSegments { query, reply } => {
                let _ = reply.send(pollster::block_on(query_recording_segments(
                    &connection,
                    &query,
                )));
            }
            SearchCommand::Stats { reply } => {
                let result = pollster::block_on(load_catalog_stats(&connection, read_cache));
                let _ = reply.send(result);
            }
            SearchCommand::Shutdown => break,
        }
    }
}

fn run_location_read_catalog(connection: turso::Connection, rx: Receiver<LocationReadCommand>) {
    while let Ok(command) = rx.recv() {
        match command {
            LocationReadCommand::Execute {
                request,
                deadline,
                reply,
            } => {
                let _ = reply.send(pollster::block_on(locations::execute_read_only(
                    &connection,
                    *request,
                    deadline,
                )));
            }
            LocationReadCommand::Shutdown => break,
        }
    }
}

const LEGACY_UNFINALIZED_BACKFILL_SQL: &str = "SELECT r.id, r.path, r.finalized, r.cleanup_pending,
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
            OR r.file_identity IS NULL,
        r.started_at_ms
    FROM recording_files AS r INDEXED BY recording_files_unfinalized_active
    WHERE r.finalized = 0
      AND r.cleanup_pending = 0
      AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
      AND NOT EXISTS (SELECT 1 FROM legacy_recording_relocations m WHERE m.id = r.id)
      AND NOT EXISTS (SELECT 1 FROM archive_replicas a WHERE a.kind = 'recording' AND a.recording_id = r.id AND (a.state IN ('ready', 'deleting') OR a.local_evicted != 0))
      AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled')";

const LEGACY_INCOMPLETE_METADATA_BACKFILL_SQL: &str = "SELECT r.id, r.path, r.finalized, r.cleanup_pending,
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
            OR r.file_identity IS NULL,
        r.started_at_ms
    FROM recording_files AS r INDEXED BY recording_files_incomplete_metadata
    WHERE r.finalized = 1
      AND r.cleanup_pending = 0
      AND (
          r.finalized_at_ms IS NULL
          OR r.ended_at_ms IS NULL
          OR r.file_bytes IS NULL
          OR r.file_bytes <= 0
          OR r.file_identity IS NULL
      )
      AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
      AND NOT EXISTS (SELECT 1 FROM legacy_recording_relocations m WHERE m.id = r.id)
      AND NOT EXISTS (SELECT 1 FROM archive_replicas a WHERE a.kind = 'recording' AND a.recording_id = r.id AND (a.state IN ('ready', 'deleting') OR a.local_evicted != 0))
      AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled')";

const LEGACY_KEYFRAME_BACKFILL_SQL: &str = "SELECT r.id, r.path, r.finalized, r.cleanup_pending,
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
            OR r.file_identity IS NULL,
        r.started_at_ms
    FROM recording_keyframe_backfill_pending AS p
    CROSS JOIN recording_files AS r ON r.id = p.recording_id
    WHERE p.recording_id >= ''
      AND r.finalized = 1
      AND r.cleanup_pending = 0
      AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
      AND NOT EXISTS (SELECT 1 FROM legacy_recording_relocations m WHERE m.id = r.id)
      AND NOT EXISTS (SELECT 1 FROM archive_replicas a WHERE a.kind = 'recording' AND a.recording_id = r.id AND (a.state IN ('ready', 'deleting') OR a.local_evicted != 0))
      AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled')";

async fn collect_legacy_backfill_arm(
    connection: &turso::Connection,
    sql: &'static str,
    seen: &mut std::collections::HashSet<String>,
    recordings: &mut Vec<(i64, LegacyRecording)>,
) -> anyhow::Result<()> {
    let mut rows = query_cached(connection, sql, ()).await?;
    while let Some(row) = rows.next().await? {
        let id = row.get::<String>(0)?;
        if !seen.insert(id.clone()) {
            continue;
        }
        recordings.push((
            row.get::<i64>(7)?,
            LegacyRecording {
                id,
                path: PathBuf::from(row.get::<String>(1)?),
                finalized: row.get::<i64>(2)? != 0,
                cleanup_pending: row.get::<i64>(3)? != 0,
                needs_keyframe_backfill: row.get::<i64>(4)? != 0,
                needs_finalization_refresh: row.get::<i64>(5)? != 0,
                needs_file_metadata_refresh: row.get::<i64>(6)? != 0,
            },
        ));
    }
    Ok(())
}

async fn legacy_recordings_without_keyframes(
    connection: &turso::Connection,
) -> anyhow::Result<Vec<LegacyRecording>> {
    let mut seen = std::collections::HashSet::new();
    let mut recordings = Vec::new();
    for sql in [
        LEGACY_UNFINALIZED_BACKFILL_SQL,
        LEGACY_INCOMPLETE_METADATA_BACKFILL_SQL,
        LEGACY_KEYFRAME_BACKFILL_SQL,
    ] {
        collect_legacy_backfill_arm(connection, sql, &mut seen, &mut recordings).await?;
    }
    recordings.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.id.cmp(&right.1.id))
    });
    Ok(recordings.into_iter().map(|(_, item)| item).collect())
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
        if !recording.finalized && !recover_unfinalized_legacy_recording(&catalog, &mut recording) {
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

fn recover_unfinalized_legacy_recording(
    catalog: &RecordingCatalogHandle,
    recording: &mut LegacyRecording,
) -> bool {
    let Some(final_path) = finalized_sibling(&recording.path) else {
        return false;
    };
    let Ok(metadata) = std::fs::metadata(&recording.path) else {
        return false;
    };
    if metadata.len() == 0 {
        let _ = std::fs::remove_file(&recording.path);
        if let Err(error) = catalog.delete_recording(&recording.id) {
            tracing::warn!(recording_id = recording.id, %error, "unable to remove empty unfinalized recording row");
        }
        return false;
    }
    if !final_path.exists()
        && let Err(error) = std::fs::rename(&recording.path, &final_path)
    {
        tracing::warn!(recording_id = recording.id, %error, "unable to rename unfinalized recording sibling");
        return false;
    }
    if let Err(error) = catalog.update_recording_path(&recording.id, &final_path, true) {
        tracing::warn!(recording_id = recording.id, %error, "unable to promote unfinalized legacy recording");
        return false;
    }
    recording.path = final_path;
    recording.finalized = true;
    recording.needs_finalization_refresh = false;
    true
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
    // Backfill refreshed file size and identity before the maintenance thread started.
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
            execute_cached(
                connection,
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
            inserted |= execute_cached(
                connection,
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
        execute_cached(
            connection,
            "DELETE FROM recording_keyframe_backfill_pending
             WHERE recording_id = ?1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_fragments AS f
                   LEFT JOIN recording_keyframes AS k
                     ON k.recording_id = f.recording_id
                    AND k.fragment_sequence = f.sequence
                   WHERE f.recording_id = ?1 AND k.recording_id IS NULL
               )",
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

const BUMP_CATALOG_REVISION_SQL: &str = "UPDATE recording_catalog_state
     SET revision = revision + 1,
         updated_at_ms = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE id = 1";

async fn bump_catalog_revision(connection: &turso::Connection) -> anyhow::Result<()> {
    execute_cached(connection, BUMP_CATALOG_REVISION_SQL, ()).await?;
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
        let changed = execute_cached(
            connection,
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
        let mut rows = query_cached(
            connection,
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
        let protected = query_optional_row_cached(
            connection,
            "SELECT protected FROM recording_files WHERE id=?1",
            [recording_id],
        )
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?
        .unwrap_or(0);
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
        execute_cached(
            connection,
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
        execute_cached(
            connection,
            "UPDATE recording_files SET cleanup_pending=1,cleanup_retention_expiry=?2 WHERE id=?1",
            turso::params![
                candidate.recording_id.as_str(),
                i64::from(candidate.retention_expiry)
            ],
        )
        .await?;
    }
    Ok(candidate)
}

const STALE_UNFINALIZED_CLEANUP_AGE_MS: i64 = 6 * 3_600_000;

async fn find_cleanup_candidate(
    connection: &turso::Connection,
    filter: &CleanupFilter,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    let now_ms = retention::now_ms()?;
    if let Some(candidate) = query_cleanup_candidate(connection, filter, now_ms, false).await? {
        return Ok(Some(candidate));
    }
    if filter.recording_id.is_some() {
        return Ok(None);
    }
    query_cleanup_candidate(connection, filter, now_ms, true).await
}

macro_rules! cleanup_candidate_sql_literal {
    ($from:literal, $state:literal, $id:literal, $stale:literal, $col:literal, $coll:literal) => {
        concat!(
            "SELECT id, path, file_bytes, cleanup_pending, stream_id ",
            $from,
            " WHERE ",
            $state,
            " AND NOT EXISTS(SELECT 1 FROM legacy_recording_relocations m WHERE m.id=recording_files.id)",
            " AND (?2 IS NULL OR substr(", $col, ",1,length(?2))=?2 COLLATE ", $coll, ")",
            " AND (?4 IS NULL OR substr(", $col, ",1,length(?4))!=?4 COLLATE ", $coll,
            " OR (substr(", $col, ",1,length(?2 || stream_id || '/'))=(?2 || stream_id || '/') COLLATE ", $coll,
            " AND substr(", $col, ",length(?2 || stream_id || '/')+1) GLOB ?5))",
            " AND (?3 IS NULL OR (EXISTS(SELECT 1 FROM recording_retention_policies p WHERE p.camera_id=recording_files.source_id OR p.camera_id='')",
            " AND retention_generation=(SELECT generation FROM recording_retention_runtime WHERE singleton=1)",
            " AND EXISTS(SELECT 1 FROM recording_retention_decisions d WHERE d.recording_id=recording_files.id)))",
            " AND NOT EXISTS (SELECT 1 FROM recording_retention_camera_work w WHERE w.camera_id=recording_files.source_id)",
            " AND NOT EXISTS (SELECT 1 FROM recording_retention_decisions d WHERE d.recording_id=recording_files.id AND d.deadline_ms>?1)",
            " AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.kind='recording' AND a.object_id=recording_files.id AND a.state!='cancelled')",
            " AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.destination_path=replace(recording_files.path,char(92),'/') COLLATE NOCASE AND a.kind='recording' AND a.state NOT IN ('cancelled'))",
            " AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = recording_files.id AND active = 1)",
            " AND NOT EXISTS (SELECT 1 FROM archive_replicas a WHERE a.kind='recording' AND a.recording_id=recording_files.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0)) ",
            $id,
            " ",
            $stale,
            " ORDER BY cleanup_pending DESC, started_at_ms, id LIMIT 1"
        )
    };
}

#[cfg(windows)]
macro_rules! platform_cleanup_candidate_sql {
    ($from:literal, $state:literal, $id:literal, $stale:literal) => {
        cleanup_candidate_sql_literal!(
            $from,
            $state,
            $id,
            $stale,
            "replace(path,char(92),'/')",
            "NOCASE"
        )
    };
}

#[cfg(not(windows))]
macro_rules! platform_cleanup_candidate_sql {
    ($from:literal, $state:literal, $id:literal, $stale:literal) => {
        cleanup_candidate_sql_literal!($from, $state, $id, $stale, "path", "BINARY")
    };
}

const fn cleanup_candidate_sql(stale_unfinalized: bool, has_recording_id: bool) -> &'static str {
    // ponytail: Split object_id vs destination_path probes so Turso seeks indexes without scanning allocations.
    const FINALIZED_ANY_SQL: &str = platform_cleanup_candidate_sql!(
        "FROM recording_files",
        "finalized = 1 AND protected = 0 AND retention_pending = 0",
        "AND ?3 IS NULL",
        ""
    );
    const FINALIZED_BY_ID_SQL: &str = platform_cleanup_candidate_sql!(
        "FROM recording_files",
        "finalized = 1 AND protected = 0 AND retention_pending = 0",
        "AND id=?3",
        ""
    );
    const STALE_ANY_SQL: &str = platform_cleanup_candidate_sql!(
        "FROM recording_files INDEXED BY recording_files_unfinalized_active",
        "finalized = 0 AND cleanup_pending = 0 AND protected = 0 AND retention_pending = 0",
        "AND ?3 IS NULL",
        "AND COALESCE(ended_at_ms, (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments f WHERE f.recording_id = recording_files.id), started_at_ms) <= ?6"
    );
    const STALE_BY_ID_SQL: &str = platform_cleanup_candidate_sql!(
        "FROM recording_files INDEXED BY recording_files_unfinalized_active",
        "finalized = 0 AND cleanup_pending = 0 AND protected = 0 AND retention_pending = 0",
        "AND id=?3",
        "AND COALESCE(ended_at_ms, (SELECT MAX(f.start_ms + f.duration_ms) FROM recording_fragments f WHERE f.recording_id = recording_files.id), started_at_ms) <= ?6"
    );

    match (stale_unfinalized, has_recording_id) {
        (false, false) => FINALIZED_ANY_SQL,
        (false, true) => FINALIZED_BY_ID_SQL,
        (true, false) => STALE_ANY_SQL,
        (true, true) => STALE_BY_ID_SQL,
    }
}

async fn query_cleanup_candidate(
    connection: &turso::Connection,
    filter: &CleanupFilter,
    now_ms: i64,
    stale_unfinalized: bool,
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
    // Keep this exceptional nested-root match identical to long_term::legacy_stream.
    let legacy_tail = concat!(
        "[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]/",
        "[0-9][0-9]/[0-9][0-9][0-9][0-9][0-9][0-9][0-9].mp4"
    );
    let sql = cleanup_candidate_sql(stale_unfinalized, filter.recording_id.is_some());
    let row = if stale_unfinalized {
        let cutoff_ms = now_ms.saturating_sub(STALE_UNFINALIZED_CLEANUP_AGE_MS);
        query_optional_row_cached(
            connection,
            sql,
            turso::params![
                now_ms,
                root.as_deref(),
                filter.recording_id.as_deref(),
                source.as_deref(),
                legacy_tail,
                cutoff_ms
            ],
        )
        .await?
    } else {
        query_optional_row_cached(
            connection,
            sql,
            turso::params![
                now_ms,
                root.as_deref(),
                filter.recording_id.as_deref(),
                source.as_deref(),
                legacy_tail
            ],
        )
        .await?
    };
    row.map(|row| {
        anyhow::Ok(CatalogCleanupCandidate {
            recording_id: row.get(0)?,
            stream_id: row.get(4)?,
            path: PathBuf::from(row.get::<String>(1)?),
            file_bytes: to_u64(row.get(2)?, "cleanup candidate file bytes")?,
            pending: row.get::<i64>(3)? != 0,
            retention_expiry: filter.recording_id.is_some(),
        })
    })
    .transpose()
}

async fn pending_cleanup_candidate(
    connection: &turso::Connection,
) -> anyhow::Result<Option<CatalogCleanupCandidate>> {
    let row = query_optional_row_cached(
        connection,
        "SELECT id, path, file_bytes, cleanup_retention_expiry, stream_id
         FROM recording_files
         WHERE protected = 0 AND cleanup_pending = 1
           AND NOT EXISTS (SELECT 1 FROM archive_replicas a
                           WHERE a.kind='recording' AND a.recording_id=recording_files.id AND (a.state IN('ready','deleting') OR a.local_evicted!=0))
           AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.kind='recording' AND a.object_id=recording_files.id AND a.state!='cancelled')
           AND NOT EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.destination_path=replace(recording_files.path,char(92),'/') COLLATE NOCASE AND a.kind='recording' AND a.state NOT IN ('cancelled'))
         ORDER BY started_at_ms, id
         LIMIT 1",
        (),
    )
    .await?;
    row.map(|row| {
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
        let pending = query_optional_row_cached(
            connection,
            "SELECT cleanup_retention_expiry FROM recording_files WHERE id = ?1 AND cleanup_pending = 1",
            turso::params![recording_id],
        )
        .await?
        .map(|row| row.get::<i64>(0))
        .transpose()?;
        if let Some(expiry) = pending {
            archive_playback::ensure_index_deletable(connection, recording_id).await?;
            let reason = if expiry != 0 {
                CatalogDeletionReason::RetentionExpiry
            } else {
                reason
            };
            record_deletion(connection, recording_id, reason).await?;
            execute_cached(
                connection,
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
    execute_cached(
        connection,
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
    execute_cached(
        connection,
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
    execute_cached(
        connection,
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
    let keep_protected = if protected {
        true
    } else {
        retention_bookmarks::has_overlapping_pin(connection, recording_id).await?
    };
    execute_cached(
        connection,
        "UPDATE recording_files
         SET manual_protected = ?1,
             protected = ?2,
             cleanup_pending = CASE WHEN ?2 = 1 THEN 0 ELSE cleanup_pending END
         WHERE id = ?3",
        (
            i64::from(protected),
            i64::from(keep_protected),
            recording_id,
        ),
    )
    .await?;
    Ok(())
}

const COUNT_RETENTION_HELD_SQL: &str = "SELECT COUNT(*)
    FROM recording_retention_decisions AS d INDEXED BY recording_retention_deadline
    CROSS JOIN recording_files AS r ON r.id = d.recording_id
    WHERE d.deadline_ms > ?1
      AND r.finalized = 1
      AND r.protected = 0
      AND r.cleanup_pending = 0";

async fn count_retention_held_recordings(connection: &turso::Connection) -> anyhow::Result<u64> {
    let now_ms = retention::now_ms()?;
    let count =
        query_optional_row_cached(connection, COUNT_RETENTION_HELD_SQL, turso::params![now_ms])
            .await?
            .map(|row| row.get::<i64>(0))
            .transpose()?
            .unwrap_or(0);
    to_u64(count, "retention held recordings")
}

async fn initialize_core_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .await?;
    let icon_key_added = initialize_core_ddl_transaction(connection).await?;
    backfill_max_event_span(connection).await?;
    initialize_fragment_totals(connection).await?;
    initialize_file_totals(connection).await?;
    backfill_event_presentation(connection, icon_key_added).await?;
    apply_event_search_backfill(connection).await?;
    apply_event_text_token_backfill(connection).await?;
    backfill_recording_coverage(connection).await?;
    initialize_operational_schema(connection).await?;
    archive::initialize(connection).await?;
    relocation::initialize(connection).await?;
    seed_keyframe_backfill_pending(connection).await?;
    analytics::initialize(connection).await?;
    Ok(())
}

async fn initialize_core_ddl_transaction(connection: &turso::Connection) -> anyhow::Result<bool> {
    let manage_tx = connection.is_autocommit()?;
    if manage_tx {
        connection.execute_batch("BEGIN IMMEDIATE").await?;
    }
    let result = initialize_core_ddl(connection).await;
    if manage_tx {
        match result {
            Ok(icon_key_added) => {
                connection.execute_batch("COMMIT").await?;
                Ok(icon_key_added)
            }
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                Err(error)
            }
        }
    } else {
        result
    }
}

async fn initialize_core_ddl(connection: &turso::Connection) -> anyhow::Result<bool> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS catalog_schema_migrations (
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
                 object_json TEXT,
                 related_objects_json TEXT,
                 scene_json TEXT,
                 search_revision INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS recording_events_camera_time
                 ON recording_events(camera_id, start_time_ms, end_time_ms);
             CREATE INDEX IF NOT EXISTS recording_events_time
                 ON recording_events(start_time_ms, id);
             CREATE INDEX IF NOT EXISTS recording_events_time_desc
                 ON recording_events(start_time_ms DESC, id ASC);
             CREATE INDEX IF NOT EXISTS recording_events_camera_time_desc
                 ON recording_events(camera_id, start_time_ms DESC, id ASC);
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
             CREATE INDEX IF NOT EXISTS recording_event_keyframes_recording
                 ON recording_event_keyframes(recording_id, fragment_sequence);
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
    ensure_columns(
        connection,
        "recording_files",
        &[
            ("source_id", "TEXT"),
            ("logical_stream_id", "TEXT"),
            ("finalized_at_ms", "INTEGER"),
            ("file_identity", "TEXT"),
            ("file_bytes", "INTEGER NOT NULL DEFAULT 0"),
            ("protected", "INTEGER NOT NULL DEFAULT 0"),
            ("cleanup_pending", "INTEGER NOT NULL DEFAULT 0"),
        ],
    )
    .await?;
    ensure_column(
        connection,
        "recording_coverage_files",
        "committed_at_ms",
        "INTEGER NOT NULL DEFAULT 0",
    )
    .await?;
    ensure_column(
        connection,
        "recording_event_embeddings",
        "event_revision",
        "INTEGER",
    )
    .await?;
    let event_columns = ensure_columns(
        connection,
        "recording_events",
        &[
            ("revision", "INTEGER NOT NULL DEFAULT 1"),
            ("publication_id", "TEXT"),
            ("publication_fingerprint", "TEXT"),
            ("bbox_attachment_id", "TEXT"),
            ("attachments_json", "TEXT NOT NULL DEFAULT '[]'"),
            ("canonical_attachment_id", "TEXT"),
            ("icon_key", "TEXT NOT NULL DEFAULT 'event'"),
            ("rejected_icon_key", "TEXT"),
            ("text", "TEXT"),
            ("payload_json", "TEXT"),
            ("object_json", "TEXT"),
            ("related_objects_json", "TEXT"),
            ("scene_json", "TEXT"),
            ("search_revision", "INTEGER NOT NULL DEFAULT 0"),
        ],
    )
    .await?;
    let icon_key_added = event_columns.contains("icon_key");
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
    ensure_columns(
        connection,
        "recording_event_search_state",
        &[
            ("max_event_span_ms", "INTEGER NOT NULL DEFAULT -1"),
            (
                "global_search_mutation_revision",
                "INTEGER NOT NULL DEFAULT 0",
            ),
        ],
    )
    .await?;
    connection
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS recording_event_search_event_delete
             AFTER DELETE ON recording_events BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_event_update
             AFTER UPDATE OF start_time_ms, end_time_ms, camera_id ON recording_events
             WHEN NEW.start_time_ms <> OLD.start_time_ms
               OR NEW.camera_id <> OLD.camera_id
               OR (OLD.end_time_ms IS NOT NULL
                   AND (NEW.end_time_ms IS NULL OR NEW.end_time_ms < OLD.end_time_ms))
             BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;",
        )
        .await?;
    connection
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS recording_events_search_revision
                 ON recording_events(search_revision, start_time_ms, id);
             CREATE INDEX IF NOT EXISTS recording_files_source_stream_time
                 ON recording_files(source_id, logical_stream_id, started_at_ms);
             CREATE INDEX IF NOT EXISTS recording_files_stream_finalized_end
                 ON recording_files(stream_id, finalized, ended_at_ms, started_at_ms);
             CREATE INDEX IF NOT EXISTS recording_files_source_stream_finalized_end
                 ON recording_files(source_id, logical_stream_id, finalized, ended_at_ms, started_at_ms);
             CREATE INDEX IF NOT EXISTS recording_files_source_finalized_end
                 ON recording_files(source_id, finalized, ended_at_ms, started_at_ms, logical_stream_id);
             CREATE INDEX IF NOT EXISTS recording_files_cleanup
                 ON recording_files(finalized, protected, cleanup_pending, started_at_ms);
             CREATE INDEX IF NOT EXISTS recording_files_finalized_identity
                 ON recording_files(COALESCE(file_identity, 'path:' || path), file_bytes)
                 WHERE finalized = 1;
             CREATE INDEX IF NOT EXISTS recording_files_unfinalized_active
                 ON recording_files(finalized, cleanup_pending, started_at_ms, id)
                 WHERE finalized = 0 AND cleanup_pending = 0;
             CREATE INDEX IF NOT EXISTS recording_files_incomplete_metadata
                 ON recording_files(finalized, cleanup_pending, started_at_ms, id)
                 WHERE finalized = 1 AND cleanup_pending = 0
                   AND (
                       finalized_at_ms IS NULL
                       OR ended_at_ms IS NULL
                       OR file_bytes IS NULL
                       OR file_bytes <= 0
                       OR file_identity IS NULL
                   );
             CREATE TABLE IF NOT EXISTS recording_keyframe_backfill_pending (
                 recording_id TEXT PRIMARY KEY REFERENCES recording_files(id) ON DELETE CASCADE
             );
             CREATE TRIGGER IF NOT EXISTS recording_keyframe_backfill_pending_delete
             AFTER DELETE ON recording_files
             BEGIN
                 DELETE FROM recording_keyframe_backfill_pending WHERE recording_id = OLD.id;
             END;",
        )
        .await?;
    Ok(icon_key_added)
}

pub(super) async fn initialize_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    initialize_core_schema(connection).await?;
    migrate_embedding_provenance(connection).await?;
    event_write::initialize_event_deletion_plans(connection).await?;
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

async fn seed_keyframe_backfill_pending(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let applied = connection
            .query(
                "SELECT 1 FROM catalog_schema_migrations WHERE version = 6",
                (),
            )
            .await?
            .next()
            .await?
            .is_some();
        if !applied {
            connection
                .execute(
                    "INSERT OR IGNORE INTO recording_keyframe_backfill_pending (recording_id)
                     SELECT r.id
                     FROM recording_files AS r
                     WHERE r.finalized = 1 AND r.cleanup_pending = 0
                       AND NOT EXISTS (
                           SELECT 1 FROM storage_volume_allocations
                           WHERE kind = 'recording' AND object_id = r.id AND state != 'cancelled'
                       )
                       AND EXISTS (
                           SELECT 1 FROM recording_fragments AS f
                           LEFT JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                           WHERE f.recording_id = r.id AND k.recording_id IS NULL
                       )",
                    (),
                )
                .await?;
            connection
                .execute(
                    "INSERT INTO catalog_schema_migrations (version, applied_at_ms)
                     VALUES (6, CAST(unixepoch('subsec') * 1000 AS INTEGER))",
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

async fn prepare_legacy_backfill(
    connection: &turso::Connection,
) -> anyhow::Result<Vec<LegacyRecording>> {
    let recordings = legacy_recordings_without_keyframes(connection).await?;
    backfill_recording_file_sizes(connection, &recordings).await?;
    Ok(recordings)
}

async fn initialize_operational_schema(connection: &turso::Connection) -> anyhow::Result<()> {
    workflow::initialize(connection).await?;
    connection
        .execute_batch(
            "CREATE TRIGGER IF NOT EXISTS recording_event_search_review_insert
             AFTER INSERT ON event_reviews BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_review_update
             AFTER UPDATE ON event_reviews BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_review_delete
             AFTER DELETE ON event_reviews BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_bookmark_insert
             AFTER INSERT ON event_bookmarks BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_bookmark_update
             AFTER UPDATE ON event_bookmarks BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;
             CREATE TRIGGER IF NOT EXISTS recording_event_search_bookmark_delete
             AFTER DELETE ON event_bookmarks BEGIN
                 UPDATE recording_event_search_state
                 SET global_search_mutation_revision = global_search_mutation_revision + 1
                 WHERE id = 1;
             END;",
        )
        .await?;
    maintenance::jobs::initialize(connection).await?;
    locations::initialize(connection).await?;
    retention::initialize(connection).await?;
    retention_bookmarks::initialize(connection).await?;
    event_write::initialize_event_deletion_plans(connection).await?;
    Ok(())
}

async fn ensure_column(
    connection: &turso::Connection,
    table: &str,
    column: &str,
    declaration: &str,
) -> anyhow::Result<bool> {
    Ok(ensure_columns(connection, table, &[(column, declaration)])
        .await?
        .contains(column))
}

async fn ensure_columns<'a>(
    connection: &turso::Connection,
    table: &str,
    columns: &[(&'a str, &str)],
) -> anyhow::Result<std::collections::HashSet<&'a str>> {
    let mut existing = std::collections::HashSet::new();
    let mut rows = connection
        .query(format!("PRAGMA table_info({table})"), ())
        .await?;
    while let Some(row) = rows.next().await? {
        existing.insert(row.get::<String>(1)?);
    }
    drop(rows);
    let mut added = std::collections::HashSet::new();
    for &(column, declaration) in columns {
        if !existing.contains(column) {
            connection
                .execute(
                    format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
                    (),
                )
                .await?;
            added.insert(column);
        }
    }
    Ok(added)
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

async fn backfill_max_event_span(connection: &turso::Connection) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_event_search_state
             SET max_event_span_ms = COALESCE(
                 (SELECT MAX(end_time_ms - start_time_ms)
                  FROM recording_events
                  WHERE end_time_ms IS NOT NULL AND end_time_ms >= start_time_ms),
                 0
             )
             WHERE id = 1 AND max_event_span_ms < 0",
            (),
        )
        .await?;
    Ok(())
}

pub(super) async fn update_max_event_span(
    connection: &turso::Connection,
    start_time_ms: i64,
    end_time_ms: Option<i64>,
) -> anyhow::Result<()> {
    let Some(span_ms) = end_time_ms.map(|end| end.saturating_sub(start_time_ms)) else {
        return Ok(());
    };
    if span_ms <= 0 {
        return Ok(());
    }
    execute_cached(
        connection,
        "UPDATE recording_event_search_state
         SET max_event_span_ms = MAX(max_event_span_ms, ?1)
         WHERE id = 1 AND max_event_span_ms < ?1",
        turso::params![span_ms],
    )
    .await?;
    Ok(())
}

async fn read_search_state(connection: &turso::Connection) -> anyhow::Result<(i64, i64, i64)> {
    let row = query_optional_row_cached(
        connection,
        "SELECT revision, max_event_span_ms, global_search_mutation_revision
         FROM recording_event_search_state
         WHERE id = 1",
        (),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("event search revision query returned no row"))?;
    let revision = row.get::<i64>(0)?;
    let max_span_ms = row.get::<i64>(1)?.max(0);
    let global_mutation_revision = row.get::<i64>(2)?;
    Ok((revision, max_span_ms, global_mutation_revision))
}

const EVENT_TEXT_BACKFILL_BATCH_SIZE: i64 = 1_000;

async fn apply_event_text_token_backfill(connection: &turso::Connection) -> anyhow::Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let applied = connection
            .query(
                "SELECT 1 FROM catalog_schema_migrations WHERE version = 5",
                (),
            )
            .await?
            .next()
            .await?
            .is_some();
        if !applied {
            let mut last_rowid = 0_i64;
            loop {
                let mut rows = connection
                    .query(
                        "SELECT rowid, id, text FROM recording_events
                         WHERE rowid > ?1
                           AND text IS NOT NULL
                           AND trim(text) <> ''
                         ORDER BY rowid ASC
                         LIMIT ?2",
                        turso::params![last_rowid, EVENT_TEXT_BACKFILL_BATCH_SIZE],
                    )
                    .await?;
                let mut events = Vec::new();
                while let Some(row) = rows.next().await? {
                    last_rowid = row.get::<i64>(0)?;
                    events.push((row.get::<String>(1)?, row.get::<String>(2)?));
                }
                drop(rows);
                if events.is_empty() {
                    break;
                }
                for (event_id, text) in events {
                    insert_event_text_terms(connection, &event_id, &text).await?;
                }
            }
            connection
                .execute(
                    "INSERT INTO catalog_schema_migrations (version, applied_at_ms)
                     VALUES (5, unixepoch('subsec') * 1000)",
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

struct PlayableCoverage {
    stream_id: String,
    source_id: Option<String>,
    logical_stream_id: Option<String>,
    fragment_count: u64,
    fragment_bytes: u64,
    duration_ms: u64,
    ranges: Vec<(i64, i64)>,
}

async fn load_playable_coverage(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<Option<PlayableCoverage>> {
    let Some(recording) = query_optional_row_cached(
        connection,
        "SELECT stream_id, source_id, logical_stream_id
         FROM recording_files
         WHERE id = ?1 AND finalized = 1",
        turso::params![recording_id],
    )
    .await?
    else {
        return Ok(None);
    };
    let stream_id = recording.get::<String>(0)?;
    let source_id = recording.get::<Option<String>>(1)?;
    let logical_stream_id = recording.get::<Option<String>>(2)?;
    let mut fragment_rows = query_cached(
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
    let summary = accumulator.finish();
    Ok(Some(PlayableCoverage {
        stream_id,
        source_id,
        logical_stream_id,
        fragment_count,
        fragment_bytes,
        duration_ms: summary.duration_ms,
        ranges: summary.ranges,
    }))
}

async fn rebuild_recording_coverage(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<()> {
    let committed_at_ms = current_unix_time_ms();
    execute_cached(
        connection,
        "DELETE FROM recording_coverage_ranges WHERE recording_id = ?1",
        turso::params![recording_id],
    )
    .await?;
    execute_cached(
        connection,
        "DELETE FROM recording_coverage_files WHERE recording_id = ?1",
        turso::params![recording_id],
    )
    .await?;
    let Some(coverage) = load_playable_coverage(connection, recording_id).await? else {
        return Ok(());
    };
    execute_cached(
        connection,
        "INSERT INTO recording_coverage_files (
             recording_id, stream_id, source_id, logical_stream_id,
             fragment_count, fragment_bytes, coverage_ms, committed_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        turso::params![
            recording_id,
            coverage.stream_id,
            coverage.source_id,
            coverage.logical_stream_id,
            to_i64(coverage.fragment_count, "coverage fragment count")?,
            to_i64(coverage.fragment_bytes, "coverage fragment bytes")?,
            to_i64(coverage.duration_ms, "recording coverage duration")?,
            committed_at_ms,
        ],
    )
    .await?;
    for (start_ms, end_ms) in coverage.ranges {
        execute_cached(
            connection,
            "INSERT INTO recording_coverage_ranges (recording_id, start_ms, end_ms)
             VALUES (?1, ?2, ?3)",
            turso::params![recording_id, start_ms, end_ms],
        )
        .await?;
    }
    Ok(())
}

const UPSERT_RECORDING_SQL: &str = "INSERT INTO recording_files (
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
     finalized = excluded.finalized";

async fn upsert_recording(
    connection: &turso::Connection,
    recording: CatalogRecording,
) -> anyhow::Result<()> {
    let recording_id = recording.id.clone();
    let finalized = recording.finalized;
    execute_cached(
        connection,
        UPSERT_RECORDING_SQL,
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
    if finalized {
        retention_bookmarks::protect_matching_recording(connection, &recording_id).await?;
    }
    Ok(())
}

const INSERT_FRAGMENT_SQL: &str = "INSERT INTO recording_fragments (
     recording_id, sequence, start_ms, duration_ms,
     byte_offset, byte_len, random_access
 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

const INSERT_KEYFRAME_SQL: &str = "INSERT INTO recording_keyframes (
     recording_id, fragment_sequence, byte_offset, byte_len
 ) VALUES (?1, ?2, ?3, ?4)";

async fn insert_fragment_row(
    connection: &turso::Connection,
    fragment: CatalogFragment,
) -> anyhow::Result<()> {
    execute_cached(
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

async fn insert_fragment(
    connection: &turso::Connection,
    fragment: CatalogFragment,
) -> anyhow::Result<()> {
    let recording_id = fragment.recording_id.clone();
    insert_fragment_row(connection, fragment).await?;
    execute_cached(
        connection,
        "INSERT OR IGNORE INTO recording_keyframe_backfill_pending (recording_id)
         SELECT ?1
         WHERE NOT EXISTS (
             SELECT 1 FROM storage_volume_allocations
             WHERE kind = 'recording' AND object_id = ?1 AND state != 'cancelled'
         )",
        [recording_id],
    )
    .await?;
    Ok(())
}

async fn insert_fragment_and_record(
    connection: &turso::Connection,
    fragment: CatalogFragment,
) -> anyhow::Result<(Option<String>, bool)> {
    let recording_id = fragment.recording_id.clone();
    insert_fragment(connection, fragment).await?;
    let row = query_optional_row_cached(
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
    read_cache: &CatalogReadCache,
    recording_id: &str,
) {
    let Ok(row) = query_optional_row_cached(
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
    fragment: CatalogFragment,
    keyframe: CatalogKeyframe,
) -> anyhow::Result<(Option<String>, bool)> {
    insert_fragments_with_keyframes(connection, vec![(fragment, keyframe)]).await
}

async fn insert_fragments_with_keyframes(
    connection: &turso::Connection,
    items: Vec<(CatalogFragment, CatalogKeyframe)>,
) -> anyhow::Result<(Option<String>, bool)> {
    let Some((first, _)) = items.first() else {
        return Ok((None, false));
    };
    let recording_id = first.recording_id.clone();
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = insert_batch_items(connection, &recording_id, items).await;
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

async fn load_batch_recording_meta(
    connection: &turso::Connection,
    recording_id: &str,
) -> anyhow::Result<(Option<String>, Option<(String, String)>, bool)> {
    let Some(row) = query_optional_row_cached(
        connection,
        "SELECT stream_id, source_id, logical_stream_id, finalized FROM recording_files WHERE id = ?1",
        turso::params![recording_id],
    )
    .await?
    else {
        return Ok((None, None, false));
    };
    let stream_id = row.get::<String>(0)?;
    let source_id = row.get::<Option<String>>(1)?;
    let logical_stream_id = row.get::<Option<String>>(2)?;
    let finalized = row.get::<i64>(3)? != 0;
    Ok((Some(stream_id), source_id.zip(logical_stream_id), finalized))
}

async fn insert_batch_items(
    connection: &turso::Connection,
    recording_id: &str,
    items: Vec<(CatalogFragment, CatalogKeyframe)>,
) -> anyhow::Result<(Option<String>, bool)> {
    for (fragment, keyframe) in &items {
        anyhow::ensure!(
            fragment.recording_id == recording_id && keyframe.recording_id == recording_id,
            "fragment batch contains mismatched recording id"
        );
    }
    let (stream_id, event_identity, finalized) =
        load_batch_recording_meta(connection, recording_id).await?;
    let mut windows = Vec::with_capacity(items.len());
    let mut insert_fragment = connection.prepare_cached(INSERT_FRAGMENT_SQL).await?;
    let mut insert_keyframe = connection.prepare_cached(INSERT_KEYFRAME_SQL).await?;
    for (fragment, keyframe) in items {
        let sequence = fragment.sequence;
        let start_ms = fragment.start_ms;
        let duration_ms = to_i64(fragment.duration_ms, "fragment duration")?;
        insert_fragment
            .execute(turso::params![
                fragment.recording_id,
                to_i64(sequence, "fragment sequence")?,
                start_ms,
                duration_ms,
                to_i64(fragment.byte_offset, "fragment byte offset")?,
                to_i64(fragment.byte_len, "fragment byte length")?,
                i64::from(fragment.random_access),
            ])
            .await?;
        insert_keyframe
            .execute(turso::params![
                keyframe.recording_id,
                to_i64(keyframe.fragment_sequence, "keyframe fragment sequence")?,
                to_i64(keyframe.byte_offset, "keyframe byte offset")?,
                to_i64(keyframe.byte_len, "keyframe byte length")?,
            ])
            .await?;
        if event_identity.is_some() && duration_ms > 0 {
            let end_ms = start_ms
                .checked_add(duration_ms)
                .ok_or_else(|| anyhow::anyhow!("fragment batch window overflow"))?;
            windows.push((sequence, start_ms, end_ms));
        }
    }
    drop(insert_fragment);
    drop(insert_keyframe);
    if let Some((source_id, stream_id)) = &event_identity
        && !windows.is_empty()
    {
        reconcile_events_batch(connection, source_id, stream_id, recording_id, &windows).await?;
    }
    if finalized {
        rebuild_recording_coverage(connection, recording_id).await?;
        bump_catalog_revision(connection).await?;
    }
    Ok((stream_id, finalized))
}

const MAX_RECONCILE_BATCH_WINDOWS: usize = 64;
const MAX_RECONCILE_BATCH_SPAN_MS: i64 = 600_000;

const RECONCILE_EVENTS_SQL: &str = "SELECT id, start_time_ms
 FROM recording_events
 WHERE camera_id = ?1
   AND (stream IS NULL OR stream = ?2)
   AND start_time_ms >= ?3
   AND start_time_ms < ?4";

const UPSERT_EVENT_KEYFRAME_SQL: &str = "INSERT INTO recording_event_keyframes (
     event_id, stream_id, recording_id, fragment_sequence
 ) VALUES (?1, ?2, ?3, ?4)
 ON CONFLICT(event_id, stream_id) DO UPDATE SET
     recording_id = excluded.recording_id,
     fragment_sequence = excluded.fragment_sequence";

const FIRST_KEYFRAME_FRAGMENT_SQL: &str = "SELECT f.sequence, f.start_ms, r.started_at_ms
 FROM recording_fragments AS f
 JOIN recording_keyframes AS k
   ON k.recording_id = f.recording_id
  AND k.fragment_sequence = f.sequence
 JOIN recording_files AS r
   ON r.id = f.recording_id
 WHERE f.recording_id = ?1
   AND f.duration_ms > 0
   AND NOT EXISTS (
       SELECT 1 FROM recording_maintenance_claims
       WHERE recording_id = f.recording_id AND active = 1
   )
 ORDER BY f.start_ms ASC, f.sequence ASC
 LIMIT 1";

const RECONCILE_LOOKAHEAD_EVENTS_SQL: &str = "SELECT e.id,
        e.start_time_ms,
        cur_f.start_ms,
        cur_r.started_at_ms
 FROM recording_events AS e
 LEFT JOIN recording_event_keyframes AS k
   ON k.event_id = e.id
  AND k.stream_id = ?2
 LEFT JOIN recording_fragments AS cur_f
   ON cur_f.recording_id = k.recording_id
  AND cur_f.sequence = k.fragment_sequence
 LEFT JOIN recording_files AS cur_r
   ON cur_r.id = k.recording_id
 WHERE e.camera_id = ?1
   AND (e.stream IS NULL OR e.stream = ?2)
   AND e.start_time_ms >= ?3
   AND e.start_time_ms < ?4";

async fn reconcile_events_batch(
    connection: &turso::Connection,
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
    // ponytail: One bounded range query beats N per-fragment queries. Fall back to exact
    // windows if sparse or huge.
    if windows.len() > MAX_RECONCILE_BATCH_WINDOWS
        || max_end
            .checked_sub(min_start)
            .is_none_or(|span| span > MAX_RECONCILE_BATCH_SPAN_MS)
    {
        for &(sequence, start_ms, end_ms) in windows {
            let duration_ms = end_ms
                .checked_sub(start_ms)
                .ok_or_else(|| anyhow::anyhow!("event reconciliation window overflow"))?;
            reconcile_events_for_window(
                connection,
                source_id,
                stream_id,
                recording_id,
                sequence,
                start_ms,
                duration_ms,
            )
            .await?;
        }
    } else {
        let mut events = query_cached(
            connection,
            RECONCILE_EVENTS_SQL,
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
        upsert_event_keyframes(connection, stream_id, recording_id, matches).await?;
    }

    reconcile_first_fragment_lookahead(
        connection,
        source_id,
        stream_id,
        recording_id,
        Some(windows),
    )
    .await
}

async fn reconcile_first_fragment_lookahead(
    connection: &turso::Connection,
    source_id: &str,
    stream_id: &str,
    recording_id: &str,
    inserted_windows: Option<&[(u64, i64, i64)]>,
) -> anyhow::Result<()> {
    let Some(first_row) =
        query_optional_row_cached(connection, FIRST_KEYFRAME_FRAGMENT_SQL, [recording_id]).await?
    else {
        return Ok(());
    };
    let first_seq = first_row.get::<i64>(0)?;
    // Skip the 4-way lookahead JOIN when this batch did not insert/replace the first keyframe fragment.
    if let Some(windows) = inserted_windows
        && !windows
            .iter()
            .any(|&(seq, _, _)| i64::try_from(seq).ok() == Some(first_seq))
    {
        return Ok(());
    }
    let first_start_ms = first_row.get::<i64>(1)?;
    let rec_started_at_ms = first_row.get::<i64>(2)?;
    let lookahead_start_ms = first_start_ms.saturating_sub(EVENT_KEYFRAME_LOOKAHEAD_MS);
    if lookahead_start_ms >= first_start_ms {
        return Ok(());
    }
    let mut events = query_cached(
        connection,
        RECONCILE_LOOKAHEAD_EVENTS_SQL,
        turso::params![source_id, stream_id, lookahead_start_ms, first_start_ms],
    )
    .await?;
    let mut upserts = Vec::new();
    while let Some(event) = events.next().await? {
        let event_id = event.get::<String>(0)?;
        let event_start_ms = event.get::<i64>(1)?;
        let existing_frag_start_ms = event.get::<Option<i64>>(2)?;
        let existing_rec_started_at_ms = event.get::<Option<i64>>(3)?;
        // Keep any in-window match. Replace only a farther lookahead link.
        let should_link = existing_frag_start_ms.is_none_or(|cur_frag_start_ms| {
            cur_frag_start_ms > event_start_ms
                && (first_start_ms < cur_frag_start_ms
                    || (first_start_ms == cur_frag_start_ms
                        && rec_started_at_ms < existing_rec_started_at_ms.unwrap_or(i64::MAX)))
        });
        if should_link {
            upserts.push((event_id, first_seq));
        }
    }
    drop(events);
    upsert_event_keyframes(connection, stream_id, recording_id, upserts).await
}

async fn upsert_event_keyframes(
    connection: &turso::Connection,
    stream_id: &str,
    recording_id: &str,
    matches: Vec<(String, i64)>,
) -> anyhow::Result<()> {
    for (event_id, fragment_sequence) in matches {
        execute_cached(
            connection,
            UPSERT_EVENT_KEYFRAME_SQL,
            turso::params![event_id, stream_id, recording_id, fragment_sequence],
        )
        .await?;
    }
    Ok(())
}

const UPDATE_RECORDING_PATH_SQL: &str = "UPDATE recording_files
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
                             )";

const DELETE_COVERAGE_RANGES_SQL: &str =
    "DELETE FROM recording_coverage_ranges WHERE recording_id = ?1";
const DELETE_COVERAGE_FILES_SQL: &str =
    "DELETE FROM recording_coverage_files WHERE recording_id = ?1";

const FRAGMENTS_IN_RANGE_SQL: &str = "SELECT f.recording_id, f.sequence, f.start_ms, f.duration_ms,
                    f.byte_offset, f.byte_len, f.random_access
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             WHERE r.stream_id = ?1
               AND r.started_at_ms < ?3
               AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
               AND f.start_ms < ?3
               AND f.start_ms + f.duration_ms > ?2
             ORDER BY f.start_ms, f.sequence";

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
        let changed = execute_cached(
            connection,
            UPDATE_RECORDING_PATH_SQL,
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
            retention_bookmarks::protect_matching_recording(connection, recording_id).await?;
        } else {
            execute_cached(
                connection,
                DELETE_COVERAGE_RANGES_SQL,
                turso::params![recording_id],
            )
            .await?;
            execute_cached(
                connection,
                DELETE_COVERAGE_FILES_SQL,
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
    let mut rows = query_cached(
        connection,
        FRAGMENTS_IN_RANGE_SQL,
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

const MEDIA_FRAGMENTS_RANGE_RECORDINGS_SQL: &str = "SELECT r.id, r.started_at_ms, r.path, r.init_offset, r.init_len
             FROM recording_files AS r
             WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms > ?2 AND r.started_at_ms < ?3
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
             UNION ALL
             SELECT r.id, r.started_at_ms, r.path, r.init_offset, r.init_len
             FROM recording_files AS r
             WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms IS NULL AND r.started_at_ms < ?3
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
             UNION ALL
             SELECT r.id, r.started_at_ms, r.path, r.init_offset, r.init_len
             FROM recording_files AS r
             WHERE r.stream_id = ?1 AND r.finalized = 0 AND r.started_at_ms < ?3 AND COALESCE(r.ended_at_ms, ?3) > ?2
               AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)";

const MEDIA_FRAGMENTS_RANGE_FRAGMENTS_SQL: &str =
    "SELECT sequence, start_ms, duration_ms, byte_offset, byte_len
             FROM recording_fragments
             WHERE recording_id = ?1 AND start_ms < ?3 AND start_ms + duration_ms > ?2";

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

const HAS_EVICTED_RECORDING_ARCHIVE_SQL: &str =
    "SELECT 1 FROM archive_replicas WHERE kind='recording' AND local_evicted != 0 LIMIT 1";

async fn populate_fragment_archives(
    connection: &turso::Connection,
    fragments: &mut [CatalogMediaFragment],
) -> anyhow::Result<()> {
    if fragments.is_empty() {
        return Ok(());
    }
    let first_id = &fragments[0].recording_id;
    let multiple_recordings = fragments
        .iter()
        .skip(1)
        .any(|f| f.recording_id != *first_id);
    if multiple_recordings
        && query_optional_row_cached(connection, HAS_EVICTED_RECORDING_ARCHIVE_SQL, ())
            .await?
            .is_none()
    {
        return Ok(());
    }
    let mut last_idx = 0usize;
    let mut last_archive = archive_playback::read(connection, &fragments[0].recording_id).await?;
    fragments[0].archive = last_archive.clone();
    let mut archives: Option<BTreeMap<String, Option<archive_playback::ArchiveRead>>> = None;

    for idx in 1..fragments.len() {
        if fragments[idx].recording_id == fragments[last_idx].recording_id {
            fragments[idx].archive = last_archive.clone();
            continue;
        }
        let cache = archives.get_or_insert_with(|| {
            let mut map = BTreeMap::new();
            map.insert(
                fragments[last_idx].recording_id.clone(),
                last_archive.clone(),
            );
            map
        });
        let archive = if let Some(cached) = cache.get(&fragments[idx].recording_id) {
            cached.clone()
        } else {
            let read = archive_playback::read(connection, &fragments[idx].recording_id).await?;
            cache.insert(fragments[idx].recording_id.clone(), read.clone());
            read
        };
        last_idx = idx;
        last_archive = archive.clone();
        fragments[idx].archive = archive;
    }
    Ok(())
}

async fn query_media_fragments_cached(
    connection: &turso::Connection,
    sql: &'static str,
    params: impl turso::IntoParams,
    initial_capacity: usize,
) -> anyhow::Result<Vec<CatalogMediaFragment>> {
    let mut rows = query_cached(connection, sql, params).await?;
    let mut fragments = Vec::with_capacity(initial_capacity);
    while let Some(row) = rows.next().await? {
        fragments.push(catalog_media_fragment_from_row(&row)?);
    }
    Ok(fragments)
}

const FRAME_STEP_COVERING_SQL: &str = "SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms > ?2 AND r.started_at_ms <= ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms > ?2
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms IS NULL AND r.started_at_ms <= ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms > ?2
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 0 AND r.started_at_ms <= ?2 AND COALESCE(r.ended_at_ms, ?3) > ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms > ?2
         ORDER BY 7, 6 LIMIT ?4";

const FRAME_STEP_PREVIOUS_SQL: &str = "SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len, f.start_ms + f.duration_ms
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms > ?4 AND r.started_at_ms <= ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms <= ?2 AND f.start_ms + f.duration_ms > ?4
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len, f.start_ms + f.duration_ms
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms IS NULL AND r.started_at_ms <= ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms <= ?2 AND f.start_ms + f.duration_ms > ?4
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len, f.start_ms + f.duration_ms
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 0 AND r.started_at_ms <= ?2 AND COALESCE(r.ended_at_ms, ?3) > ?4
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms <= ?2 AND f.start_ms + f.duration_ms <= ?2 AND f.start_ms + f.duration_ms > ?4
         ORDER BY 11 DESC, 7 DESC, 6 DESC LIMIT 1";

const FRAME_STEP_NEXT_SQL: &str = "SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms > ?2 AND r.started_at_ms < ?3
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms > ?2 AND f.start_ms < ?3
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms IS NULL AND r.started_at_ms < ?3
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms > ?2 AND f.start_ms < ?3
         UNION ALL
         SELECT f.recording_id, r.started_at_ms, r.path, r.init_offset, r.init_len,
                f.sequence, f.start_ms, f.duration_ms, f.byte_offset, f.byte_len
         FROM recording_files AS r
         JOIN recording_fragments AS f ON f.recording_id = r.id
         WHERE r.stream_id = ?1 AND r.finalized = 0 AND r.started_at_ms < ?3 AND COALESCE(r.ended_at_ms, ?3) > ?2
           AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
           AND f.start_ms > ?2 AND f.start_ms < ?3
         ORDER BY 7 ASC, 6 ASC LIMIT 1";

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
    let covering = query_media_fragments_cached(
        connection,
        FRAME_STEP_COVERING_SQL,
        (stream_id, anchor_ms, end_ms, covering_limit),
        MAX_FRAME_STEP_OVERLAPPING_FRAGMENTS + 1,
    )
    .await?;
    if covering.len() > MAX_FRAME_STEP_OVERLAPPING_FRAGMENTS {
        return Err(FragmentWindowLimit.into());
    }

    let mut fragments = query_media_fragments_cached(
        connection,
        FRAME_STEP_PREVIOUS_SQL,
        (stream_id, anchor_ms, end_ms, start_ms),
        covering.len().saturating_add(2),
    )
    .await?;
    fragments.extend(covering);

    fragments.extend(
        query_media_fragments_cached(
            connection,
            FRAME_STEP_NEXT_SQL,
            (stream_id, anchor_ms, end_ms),
            1,
        )
        .await?,
    );
    populate_fragment_archives(connection, &mut fragments).await?;
    Ok(fragments)
}

struct MediaRangeRecording {
    id: String,
    started_at_ms: i64,
    path: String,
    init_offset: u64,
    init_len: u64,
}

async fn load_media_range_recordings(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<MediaRangeRecording>> {
    let mut rows = query_cached(
        connection,
        MEDIA_FRAGMENTS_RANGE_RECORDINGS_SQL,
        (stream_id, start_ms, end_ms),
    )
    .await?;
    let mut recordings = Vec::new();
    while let Some(row) = rows.next().await? {
        recordings.push(MediaRangeRecording {
            id: row.get(0)?,
            started_at_ms: row.get(1)?,
            path: row.get(2)?,
            init_offset: to_u64(row.get(3)?, "initialization offset")?,
            init_len: to_u64(row.get(4)?, "initialization length")?,
        });
    }
    recordings.sort_unstable_by(|left, right| {
        left.started_at_ms
            .cmp(&right.started_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(recordings)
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
    // ponytail: Split recording lookup from per-recording integer fragment scan so Turso
    // uses existing indexes directly without a wide UNION ALL VDBE Sorter.
    let recordings = load_media_range_recordings(connection, stream_id, start_ms, end_ms).await?;
    if recordings.is_empty() {
        return Ok(Vec::new());
    }
    const DEFAULT_FRAGMENTS_PER_RECORDING_ESTIMATE: usize = 128;
    const MAX_INITIAL_FRAGMENT_CAPACITY: usize = 65_536;
    let capacity = maximum.map_or_else(
        || {
            recordings
                .len()
                .saturating_mul(DEFAULT_FRAGMENTS_PER_RECORDING_ESTIMATE)
                .clamp(256, MAX_INITIAL_FRAGMENT_CAPACITY)
        },
        |limit| limit as usize + 1,
    );
    let mut fragments = Vec::with_capacity(capacity);
    let mut prev_order: Option<(i64, u64)> = None;
    let mut sorted = true;
    for recording in &recordings {
        let mut rows = query_cached(
            connection,
            MEDIA_FRAGMENTS_RANGE_FRAGMENTS_SQL,
            (recording.id.as_str(), start_ms, end_ms),
        )
        .await?;
        while let Some(row) = rows.next().await? {
            let sequence = to_u64(row.get(0)?, "fragment sequence")?;
            let frag_start_ms = row.get::<i64>(1)?;
            let order = (frag_start_ms, sequence);
            if prev_order.is_some_and(|prev| order < prev) {
                sorted = false;
            }
            prev_order = Some(order);
            fragments.push(CatalogMediaFragment {
                recording_id: recording.id.clone(),
                recording_started_at_ms: recording.started_at_ms,
                path: recording.path.clone(),
                init_offset: recording.init_offset,
                init_len: recording.init_len,
                sequence,
                start_ms: frag_start_ms,
                duration_ms: to_u64(row.get(2)?, "fragment duration")?,
                byte_offset: to_u64(row.get(3)?, "fragment byte offset")?,
                byte_len: to_u64(row.get(4)?, "fragment byte length")?,
                archive: None,
            });
            if maximum.is_some_and(|limit| fragments.len() > limit as usize) {
                return Err(FragmentWindowLimit.into());
            }
        }
    }
    if !sorted {
        fragments.sort_unstable_by_key(|fragment| (fragment.start_ms, fragment.sequence));
    }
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
    let mut rows = query_cached(
        connection,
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
    let mut rows = query_cached(
        connection,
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
    sql: &'static str,
    params: impl turso::IntoParams,
) -> anyhow::Result<Option<SeekFragmentRow>> {
    let Some(row) = query_optional_row_cached(connection, sql, params).await? else {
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

async fn query_recording_segments(
    connection: &turso::Connection,
    query: &RecordingSegmentQuery,
) -> anyhow::Result<RecordingSegmentPage> {
    let mut sql = String::from(
        "SELECT r.id, r.stream_id, r.source_id, r.logical_stream_id,
                r.started_at_ms, r.ended_at_ms, r.path, r.init_offset, r.init_len,
                r.file_bytes, r.finalized, r.protected, r.cleanup_pending,
                EXISTS (
                    SELECT 1 FROM retention_bookmarks AS b
                    WHERE b.source_id = COALESCE(r.source_id, ?1)
                      AND (b.stream_id IS NULL OR b.stream_id = '' OR b.stream_id = r.logical_stream_id)
                      AND b.start_ms < COALESCE(r.ended_at_ms, r.started_at_ms + 1)
                      AND b.end_ms > r.started_at_ms
                ) AS pinned,
                (SELECT ar.state FROM archive_replicas AS ar
                 WHERE ar.kind = 'recording' AND ar.recording_id = r.id
                 ORDER BY ar.rowid DESC LIMIT 1) AS archive_state,
                (SELECT ar.target_id FROM archive_replicas AS ar
                 WHERE ar.kind = 'recording' AND ar.recording_id = r.id
                 ORDER BY ar.rowid DESC LIMIT 1) AS archive_target_id,
                EXISTS (
                    SELECT 1 FROM archive_replicas AS ar
                    WHERE ar.kind = 'recording' AND ar.recording_id = r.id AND ar.local_evicted != 0
                ) AS local_evicted
         FROM recording_files AS r
         WHERE r.started_at_ms < ?2
           AND COALESCE(r.ended_at_ms, r.started_at_ms + 1) >= ?3",
    );
    let mut params = vec![
        turso::Value::Text(query.source_id.clone()),
        turso::Value::Integer(query.end_ms),
        turso::Value::Integer(query.start_ms),
    ];
    append_segment_scope_filter(&mut sql, &mut params, query);
    if let (Some(after_ms), Some(after_id)) = (query.after_started_at_ms, query.after_id.as_deref())
    {
        let p_ms = params.len() + 1;
        let p_id = params.len() + 2;
        sql.push_str(&format!(
            " AND (r.started_at_ms > ?{p_ms} OR (r.started_at_ms = ?{p_ms} AND r.id > ?{p_id}))"
        ));
        params.push(turso::Value::Integer(after_ms));
        params.push(turso::Value::Text(after_id.to_owned()));
    }
    let fetch_limit = i64::try_from(query.limit.saturating_add(1)).unwrap_or(101);
    let p_limit = params.len() + 1;
    sql.push_str(&format!(
        " ORDER BY r.started_at_ms ASC, r.id ASC LIMIT ?{p_limit}"
    ));
    params.push(turso::Value::Integer(fetch_limit));
    let mut rows = connection
        .query(&sql, turso::params_from_iter(params))
        .await?;
    let mut segments = Vec::with_capacity(query.limit.saturating_add(1));
    while let Some(row) = rows.next().await? {
        segments.push(recording_segment_from_row(&row)?);
    }
    let has_more = segments.len() > query.limit;
    if has_more {
        segments.truncate(query.limit);
    }
    let next_cursor = has_more
        .then(|| {
            segments
                .last()
                .map(|seg| (seg.started_at_ms, seg.recording_id.clone()))
        })
        .flatten();
    Ok(RecordingSegmentPage {
        segments,
        next_cursor,
    })
}

fn append_segment_scope_filter(
    sql: &mut String,
    params: &mut Vec<turso::Value>,
    query: &RecordingSegmentQuery,
) {
    let mut clauses = Vec::new();
    if !query.stream_ids.is_empty() {
        let mut placeholders = Vec::with_capacity(query.stream_ids.len());
        for stream_id in &query.stream_ids {
            placeholders.push(format!("?{}", params.len() + 1));
            params.push(turso::Value::Text(stream_id.clone()));
        }
        clauses.push(format!("r.stream_id IN ({})", placeholders.join(", ")));
    }
    let p_src = params.len() + 1;
    params.push(turso::Value::Text(query.source_id.clone()));
    if let Some(logical) = query.logical_stream_id.as_deref() {
        let p_log = params.len() + 1;
        params.push(turso::Value::Text(logical.to_owned()));
        clauses.push(format!(
            "(r.source_id = ?{p_src} AND r.logical_stream_id = ?{p_log})"
        ));
    } else {
        clauses.push(format!("r.source_id = ?{p_src}"));
    }
    sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
}

fn recording_segment_from_row(row: &turso::Row) -> anyhow::Result<RecordingSegmentRecord> {
    Ok(RecordingSegmentRecord {
        recording_id: row.get(0)?,
        stream_id: row.get(1)?,
        source_id: row.get(2)?,
        logical_stream_id: row.get(3)?,
        started_at_ms: row.get(4)?,
        ended_at_ms: row.get(5)?,
        path: row.get(6)?,
        init_offset: u64::try_from(row.get::<i64>(7)?.max(0)).unwrap_or(0),
        init_len: u64::try_from(row.get::<i64>(8)?.max(0)).unwrap_or(0),
        file_bytes: u64::try_from(row.get::<i64>(9)?.max(0)).unwrap_or(0),
        finalized: row.get::<i64>(10)? != 0,
        protected: row.get::<i64>(11)? != 0,
        cleanup_pending: row.get::<i64>(12)? != 0,
        pinned: row.get::<i64>(13)? != 0,
        archive_state: row.get(14)?,
        archive_target_id: row.get(15)?,
        local_evicted: row.get::<i64>(16)? != 0,
    })
}

async fn timelapse_lookup_candidates(
    connection: &turso::Connection,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
    targets_ms: &[i64],
    tolerance_ms: i64,
) -> anyhow::Result<CatalogTimelapseLookup> {
    let catalog_revision = match query_optional_row_cached(
        connection,
        "SELECT revision FROM recording_catalog_state WHERE id = 1",
        (),
    )
    .await?
    {
        Some(row) => to_u64(row.get(0)?, "catalog revision")?,
        None => 0,
    };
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
             SELECT MAX(?2, r.started_at_ms - (r.started_at_ms % ?4) - CASE WHEN r.started_at_ms % ?4 < 0 THEN ?4 ELSE 0 END) AS bucket_start,
                    MIN(?3, CASE
                        WHEN MIN(?3, COALESCE(r.ended_at_ms, ?3)) % ?4 = 0
                            THEN MIN(?3, COALESCE(r.ended_at_ms, ?3))
                        WHEN MIN(?3, COALESCE(r.ended_at_ms, ?3)) % ?4 < 0
                            THEN MIN(?3, COALESCE(r.ended_at_ms, ?3)) - (MIN(?3, COALESCE(r.ended_at_ms, ?3)) % ?4)
                        WHEN 9223372036854775807 - MIN(?3, COALESCE(r.ended_at_ms, ?3)) < (?4 - (MIN(?3, COALESCE(r.ended_at_ms, ?3)) % ?4))
                            THEN ?3
                        ELSE MIN(?3, COALESCE(r.ended_at_ms, ?3)) + (?4 - (MIN(?3, COALESCE(r.ended_at_ms, ?3)) % ?4))
                    END) AS bucket_end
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
             SELECT MAX(?2, f.start_ms - (f.start_ms % ?4) - CASE WHEN f.start_ms % ?4 < 0 THEN ?4 ELSE 0 END) AS bucket_start,
                    MIN(?3, CASE
                        WHEN MIN(?3, f.start_ms + f.duration_ms) % ?4 = 0
                            THEN MIN(?3, f.start_ms + f.duration_ms)
                        WHEN MIN(?3, f.start_ms + f.duration_ms) % ?4 < 0
                            THEN MIN(?3, f.start_ms + f.duration_ms) - (MIN(?3, f.start_ms + f.duration_ms) % ?4)
                        WHEN 9223372036854775807 - MIN(?3, f.start_ms + f.duration_ms) < (?4 - (MIN(?3, f.start_ms + f.duration_ms) % ?4))
                            THEN ?3
                        ELSE MIN(?3, f.start_ms + f.duration_ms) + (?4 - (MIN(?3, f.start_ms + f.duration_ms) % ?4))
                    END) AS bucket_end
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
    let mut rows = query_cached(connection, sql, (stream_id, start_ms, end_ms, bucket_ms)).await?;
    let mut ranges = Vec::new();
    while let Some(row) = rows.next().await? {
        ranges.push((row.get(0)?, row.get(1)?));
    }
    Ok(ranges)
}

async fn warm_read_cache(connection: &turso::Connection, cache: &CatalogReadCache) {
    let timeline_epoch = cache.timeline_warm_epoch();
    if let Ok(Some(streams)) = load_all_stream_timelines(connection).await {
        cache.store_warm_timelines(&timeline_epoch, streams);
    }
    let _ = load_catalog_stats(connection, cache).await;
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
        return Ok(read_cache::day_availability_from_timeline(
            &timeline, start_ms, end_ms,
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
    for _ in 0..3 {
        let epoch_before = cache.timeline_stream_epoch(stream_id);
        let Some(timeline) = load_stream_timeline(connection, stream_id).await? else {
            return Ok(None);
        };
        if cache.store_stream_timeline(epoch_before, stream_id.to_owned(), timeline.clone()) {
            return Ok(Some(timeline));
        }
    }
    Ok(None)
}

async fn load_all_stream_timelines(
    connection: &turso::Connection,
) -> anyhow::Result<Option<std::collections::HashMap<String, read_cache::CachedStreamTimeline>>> {
    if connection.is_autocommit()? {
        workflow::snapshot(connection, load_all_stream_timelines_inner(connection)).await
    } else {
        load_all_stream_timelines_inner(connection).await
    }
}

async fn load_all_stream_timelines_inner(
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
    let mut rows = query_cached(
        connection,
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
    let mut pending_rows = query_cached(
        connection,
        "SELECT r.id, r.stream_id
         FROM recording_files AS r
         WHERE r.finalized = 0
           AND NOT EXISTS (
               SELECT 1 FROM recording_maintenance_claims
               WHERE recording_id = r.id AND active = 1
           )
         UNION ALL
         SELECT r.id, r.stream_id
         FROM recording_files AS r
         LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
         WHERE r.finalized = 1
           AND (cf.recording_id IS NULL OR cf.fragment_count = 0)
           AND NOT EXISTS (
               SELECT 1 FROM recording_maintenance_claims
               WHERE recording_id = r.id AND active = 1
           )
         ORDER BY 2, 1",
        (),
    )
    .await?;
    let mut pending_files = Vec::new();
    while let Some(row) = pending_rows.next().await? {
        pending_files.push((row.get::<String>(0)?, row.get::<String>(1)?));
    }
    drop(pending_rows);

    for (recording_id, stream_id) in pending_files {
        let mut rows = query_cached(
            connection,
            "SELECT start_ms, start_ms + duration_ms
             FROM recording_fragments
             WHERE recording_id = ?1
             ORDER BY start_ms, sequence",
            [recording_id.as_str()],
        )
        .await?;
        while let Some(row) = rows.next().await? {
            if !read_cache::record_warm_range(
                streams,
                oversized,
                stream_id.clone(),
                row.get(0)?,
                row.get(1)?,
            ) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

async fn load_all_file_spans(
    connection: &turso::Connection,
    streams: &mut std::collections::HashMap<String, read_cache::CachedStreamTimeline>,
    oversized: &mut std::collections::HashSet<String>,
) -> anyhow::Result<bool> {
    let mut rows = query_cached(
        connection,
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
            oversized.insert(stream_id);
            continue;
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
    if connection.is_autocommit()? {
        workflow::snapshot(
            connection,
            load_stream_timeline_inner(connection, stream_id),
        )
        .await
    } else {
        load_stream_timeline_inner(connection, stream_id).await
    }
}

async fn load_stream_timeline_inner(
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
    let mut rows = query_cached(
        connection,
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
    let mut pending_rows = query_cached(
        connection,
        "SELECT r.id
         FROM recording_files AS r
         WHERE r.stream_id = ?1
           AND r.finalized = 0
           AND NOT EXISTS (
               SELECT 1 FROM recording_maintenance_claims
               WHERE recording_id = r.id AND active = 1
           )
         UNION ALL
         SELECT r.id
         FROM recording_files AS r
         LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
         WHERE r.stream_id = ?1
           AND r.finalized = 1
           AND (cf.recording_id IS NULL OR cf.fragment_count = 0)
           AND NOT EXISTS (
               SELECT 1 FROM recording_maintenance_claims
               WHERE recording_id = r.id AND active = 1
           )",
        [stream_id],
    )
    .await?;
    let mut recording_ids = Vec::new();
    while let Some(row) = pending_rows.next().await? {
        recording_ids.push(row.get::<String>(0)?);
    }
    drop(pending_rows);

    for recording_id in recording_ids {
        let mut rows = query_cached(
            connection,
            "SELECT start_ms, start_ms + duration_ms
             FROM recording_fragments
             WHERE recording_id = ?1
             ORDER BY start_ms, sequence",
            [recording_id.as_str()],
        )
        .await?;
        while let Some(row) = rows.next().await? {
            read_cache::insert_coalesced_range(ranges, row.get(0)?, row.get(1)?);
            if ranges.len() > read_cache::READ_CACHE_MAX_RANGES_PER_STREAM {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

async fn load_stream_file_spans(
    connection: &turso::Connection,
    stream_id: &str,
    entry: &mut read_cache::CachedStreamTimeline,
) -> anyhow::Result<bool> {
    let mut rows = query_cached(
        connection,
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
    let mut coverage_rows = query_cached(
        connection,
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

    let mut pending_rows = query_cached(
        connection,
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

struct OwnershipGroup {
    physical_bytes: u64,
    owners: u64,
    remainder_owner_idx: usize,
}

struct FinalizedRecord {
    id: String,
    stream_idx: usize,
    group_idx: usize,
}

const fn empty_stream_coverage(
    stream_id: String,
    source_id: Option<String>,
    logical_stream_id: Option<String>,
    bucket_ms: u64,
) -> CatalogStreamCoverage {
    CatalogStreamCoverage {
        stream_id,
        source_id,
        logical_stream_id,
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
        bucket_ms,
        buckets: Vec::new(),
        deletions: Vec::new(),
    }
}

fn update_max_opt_text(slot: &mut Option<String>, candidate: Option<String>) {
    if let Some(candidate) = candidate
        && slot.as_ref().is_none_or(|existing| candidate > *existing)
    {
        *slot = Some(candidate);
    }
}

async fn load_stream_coverage_and_bytes(
    connection: &turso::Connection,
    bucket_ms: u64,
) -> anyhow::Result<(
    Vec<CatalogStreamCoverage>,
    std::collections::HashMap<String, usize>,
    std::collections::HashMap<String, u64>,
)> {
    // Compute hard-link byte attribution in Rust in O(N) time instead of joining unindexed CTEs.
    let mut streams = Vec::<CatalogStreamCoverage>::new();
    let mut stream_index = std::collections::HashMap::<String, usize>::new();
    let mut ownership_groups = Vec::<OwnershipGroup>::new();
    let mut ownership_index = std::collections::HashMap::<String, usize>::new();
    let mut finalized_records = Vec::<FinalizedRecord>::new();
    let mut file_rows = query_cached(
        connection,
        "SELECT id, stream_id, source_id, logical_stream_id, finalized,
                    file_bytes, COALESCE(file_identity, 'path:' || path),
                    COALESCE(finalized_at_ms, ended_at_ms, started_at_ms)
             FROM recording_files",
        (),
    )
    .await?;
    while let Some(row) = file_rows.next().await? {
        let id = row.get::<String>(0)?;
        let stream_id = row.get::<String>(1)?;
        let source_id = row.get::<Option<String>>(2)?;
        let logical_stream_id = row.get::<Option<String>>(3)?;
        let finalized = row.get::<i64>(4)?;
        let file_bytes = to_u64(row.get(5)?, "recording bytes")?;
        let attribution_key = row.get::<String>(6)?;
        let finalized_at_candidate = row.get::<i64>(7)?;

        let stream_idx = stream_index.get(&stream_id).copied().unwrap_or_else(|| {
            let idx = streams.len();
            stream_index.insert(stream_id.clone(), idx);
            streams.push(empty_stream_coverage(stream_id, None, None, bucket_ms));
            idx
        });
        let stream = &mut streams[stream_idx];
        update_max_opt_text(&mut stream.source_id, source_id);
        update_max_opt_text(&mut stream.logical_stream_id, logical_stream_id);
        if finalized == 1 {
            stream.finalized_files = stream.finalized_files.saturating_add(1);
            if stream
                .last_finalized_at_ms
                .is_none_or(|existing| finalized_at_candidate > existing)
            {
                stream.last_finalized_at_ms = Some(finalized_at_candidate);
            }
            let record_idx = finalized_records.len();
            let group_idx = match ownership_index.get(&attribution_key).copied() {
                Some(idx) => {
                    let group = &mut ownership_groups[idx];
                    group.physical_bytes = group.physical_bytes.max(file_bytes);
                    group.owners = group.owners.saturating_add(1);
                    if id < finalized_records[group.remainder_owner_idx].id {
                        group.remainder_owner_idx = record_idx;
                    }
                    idx
                }
                None => {
                    let idx = ownership_groups.len();
                    ownership_index.insert(attribution_key, idx);
                    ownership_groups.push(OwnershipGroup {
                        physical_bytes: file_bytes,
                        owners: 1,
                        remainder_owner_idx: record_idx,
                    });
                    idx
                }
            };
            finalized_records.push(FinalizedRecord {
                id,
                stream_idx,
                group_idx,
            });
        } else if finalized == 0 {
            stream.active_files = stream.active_files.saturating_add(1);
        }
    }
    drop(file_rows);
    drop(ownership_index);

    let mut attributed_by_recording =
        std::collections::HashMap::with_capacity(finalized_records.len());
    for (record_idx, record) in finalized_records.into_iter().enumerate() {
        let group = &ownership_groups[record.group_idx];
        let attributed = group.physical_bytes / group.owners
            + if record_idx == group.remainder_owner_idx {
                group.physical_bytes % group.owners
            } else {
                0
            };
        streams[record.stream_idx].recording_bytes = streams[record.stream_idx]
            .recording_bytes
            .saturating_add(attributed);
        attributed_by_recording.insert(record.id, attributed);
    }
    Ok((streams, stream_index, attributed_by_recording))
}

struct CoverageFileMeta {
    stream_idx: usize,
    attributed_bytes: Option<u64>,
    coverage_ms: u64,
    selected_ms: u64,
}

async fn load_coverage_file_metadata(
    connection: &turso::Connection,
    streams: &mut [CatalogStreamCoverage],
    stream_index: &std::collections::HashMap<String, usize>,
    attributed_by_recording: &std::collections::HashMap<String, u64>,
) -> anyhow::Result<std::collections::HashMap<String, CoverageFileMeta>> {
    let mut coverage_files =
        std::collections::HashMap::with_capacity(attributed_by_recording.len());
    let mut rows = query_cached(
        connection,
        "SELECT recording_id, stream_id, fragment_count, fragment_bytes, coverage_ms, committed_at_ms
             FROM recording_coverage_files",
        (),
    )
    .await?;
    while let Some(row) = rows.next().await? {
        let recording_id = row.get::<String>(0)?;
        let stream_id = row.get::<String>(1)?;
        let Some(&stream_idx) = stream_index.get(&stream_id) else {
            continue;
        };
        let fragment_count = to_u64(row.get(2)?, "playable fragment count")?;
        let fragment_bytes = to_u64(row.get(3)?, "playable fragment bytes")?;
        let coverage_ms = to_u64(row.get(4)?, "recording coverage duration")?;
        let committed_at_ms = row.get::<i64>(5)?;
        let stream = &mut streams[stream_idx];
        stream.playable_fragments = stream.playable_fragments.saturating_add(fragment_count);
        stream.fragment_bytes = stream.fragment_bytes.saturating_add(fragment_bytes);
        if stream
            .last_catalog_commit_at_ms
            .is_none_or(|prev| committed_at_ms > prev)
        {
            stream.last_catalog_commit_at_ms = Some(committed_at_ms);
        }
        let attributed_bytes = attributed_by_recording.get(&recording_id).copied();
        coverage_files.insert(
            recording_id,
            CoverageFileMeta {
                stream_idx,
                attributed_bytes,
                coverage_ms,
                selected_ms: 0,
            },
        );
    }
    Ok(coverage_files)
}

async fn collect_coverage_ranges(
    connection: &turso::Connection,
    window: &std::ops::Range<i64>,
    streams: &mut [CatalogStreamCoverage],
    mut coverage_files: std::collections::HashMap<String, CoverageFileMeta>,
) -> anyhow::Result<(Vec<Vec<(i64, i64)>>, Vec<Vec<(i64, i64)>>)> {
    // ponytail: Scan recording_coverage_ranges once without SQL JOIN or temp sort, then sort per
    // stream in memory. This avoids 16 MiB Turso page-cache thrashing at 250k+ files.
    let mut retained_by_stream = vec![Vec::new(); streams.len()];
    let mut selected_by_stream = vec![Vec::new(); streams.len()];
    let mut range_rows = query_cached(
        connection,
        "SELECT recording_id, start_ms, end_ms FROM recording_coverage_ranges",
        (),
    )
    .await?;
    while let Some(row) = range_rows.next().await? {
        let recording_id = row.get::<String>(0)?;
        let Some(meta) = coverage_files.get_mut(&recording_id) else {
            continue;
        };
        let start_ms = row.get::<i64>(1)?;
        let end_ms = row.get::<i64>(2)?;
        retained_by_stream[meta.stream_idx].push((start_ms, end_ms));
        if start_ms < window.end && end_ms > window.start && meta.attributed_bytes.is_some() {
            let clamped_start = start_ms.max(window.start);
            let clamped_end = end_ms.min(window.end);
            let selected_ms = u64::try_from(clamped_end.saturating_sub(clamped_start)).unwrap_or(0);
            meta.selected_ms = meta.selected_ms.saturating_add(selected_ms);
            selected_by_stream[meta.stream_idx].push((clamped_start, clamped_end));
        }
    }
    drop(range_rows);
    for meta in coverage_files.into_values() {
        if meta.selected_ms == 0 {
            continue;
        }
        let Some(file_bytes) = meta.attributed_bytes else {
            continue;
        };
        let stream = &mut streams[meta.stream_idx];
        let selected_bytes = u128::from(file_bytes)
            .saturating_mul(u128::from(meta.selected_ms))
            .checked_div(u128::from(meta.coverage_ms))
            .unwrap_or(0)
            .try_into()
            .unwrap_or(u64::MAX);
        stream.selected_fragment_bytes = stream
            .selected_fragment_bytes
            .saturating_add(selected_bytes);
    }
    Ok((retained_by_stream, selected_by_stream))
}

fn finalize_stream_range_summaries(
    window: &std::ops::Range<i64>,
    streams: &mut [CatalogStreamCoverage],
    mut retained_by_stream: Vec<Vec<(i64, i64)>>,
    mut selected_by_stream: Vec<Vec<(i64, i64)>>,
) {
    let bucket_ms = i64::try_from(coverage_bucket_ms(window)).unwrap_or(i64::MAX);
    for (stream_idx, stream) in streams.iter_mut().enumerate() {
        let retained = &mut retained_by_stream[stream_idx];
        if !retained.is_empty() {
            retained.sort_unstable();
            let mut accumulator = CoverageAccumulator::with_limit(0);
            for &(start_ms, end_ms) in retained.iter() {
                accumulator.push((start_ms, end_ms));
            }
            let summary = accumulator.finish();
            stream.oldest_recording_at_ms = summary.first_start_ms;
            stream.newest_recording_at_ms = summary.last_end_ms;
            stream.retained_coverage_ms = summary.duration_ms;
        }
        let selected = &mut selected_by_stream[stream_idx];
        if !selected.is_empty() {
            selected.sort_unstable();
            let mut accumulator = CoverageAccumulator::default();
            let mut bucket_sweep = BucketCoverageSweep::new(window, bucket_ms);
            for &(start_ms, end_ms) in selected.iter() {
                accumulator.push((start_ms, end_ms));
                bucket_sweep.push_sorted(start_ms, end_ms);
            }
            let summary = accumulator.finish();
            stream.selected_coverage_ms = summary.duration_ms;
            stream.selected_first_start_ms = summary.first_start_ms;
            stream.selected_last_end_ms = summary.last_end_ms;
            stream.largest_gap_ms = summary.largest_gap_ms;
            stream.ranges = summary.ranges;
            stream.range_count = summary.range_count;
            stream.buckets = bucket_sweep.finish();
        }
    }
}

async fn load_coverage_deletions(
    connection: &turso::Connection,
    window: &std::ops::Range<i64>,
    streams: &mut Vec<CatalogStreamCoverage>,
    stream_index: &mut std::collections::HashMap<String, usize>,
) -> anyhow::Result<()> {
    let bucket_ms = coverage_bucket_ms(window);
    let mut deletion_rows = query_cached(
        connection,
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
        let stream_idx = stream_index.get(&stream_id).copied().unwrap_or_else(|| {
            let idx = streams.len();
            stream_index.insert(stream_id.clone(), idx);
            streams.push(empty_stream_coverage(
                stream_id,
                row.get(1).ok().flatten(),
                row.get(2).ok().flatten(),
                bucket_ms,
            ));
            idx
        });
        let stream = &mut streams[stream_idx];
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
    Ok(())
}

async fn catalog_coverage_in_transaction(
    connection: &turso::Connection,
    window: std::ops::Range<i64>,
) -> anyhow::Result<CatalogCoverageSnapshot> {
    let state = query_optional_row_cached(
        connection,
        "SELECT revision, updated_at_ms FROM recording_catalog_state WHERE id = 1",
        (),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("recording catalog state is unavailable"))?;
    let revision = to_u64(state.get(0)?, "recording catalog revision")?;
    let updated_at_ms = state.get(1)?;

    let (mut stream_list, mut stream_index, attributed_by_recording) =
        load_stream_coverage_and_bytes(connection, coverage_bucket_ms(&window)).await?;
    let coverage_files = load_coverage_file_metadata(
        connection,
        &mut stream_list,
        &stream_index,
        &attributed_by_recording,
    )
    .await?;
    let (retained_by_stream, selected_by_stream) =
        collect_coverage_ranges(connection, &window, &mut stream_list, coverage_files).await?;
    finalize_stream_range_summaries(
        &window,
        &mut stream_list,
        retained_by_stream,
        selected_by_stream,
    );
    load_coverage_deletions(connection, &window, &mut stream_list, &mut stream_index).await?;
    stream_list.sort_unstable_by(|left, right| left.stream_id.cmp(&right.stream_id));

    Ok(CatalogCoverageSnapshot {
        revision,
        updated_at_ms,
        streams: stream_list,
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

struct BucketCoverageSweep {
    window_start: i64,
    window_end: i64,
    bucket_ms: i64,
    high_water_ms: Option<i64>,
    current_bucket_start_ms: Option<i64>,
    current_bucket: CoverageAccumulator,
    buckets: Vec<CatalogCoverageBucket>,
}

impl BucketCoverageSweep {
    fn new(window: &std::ops::Range<i64>, bucket_ms: i64) -> Self {
        assert!(
            bucket_ms > 0,
            "coverage bucket duration must be positive, got {bucket_ms}"
        );
        let estimated = u64::try_from(window.end.saturating_sub(window.start))
            .ok()
            .and_then(|span| u64::try_from(bucket_ms).ok().map(|b| span / b + 2))
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(0)
            .min(512);
        Self {
            window_start: window.start,
            window_end: window.end,
            bucket_ms,
            high_water_ms: None,
            current_bucket_start_ms: None,
            current_bucket: CoverageAccumulator::with_limit(0),
            buckets: Vec::with_capacity(estimated),
        }
    }

    fn push_sorted(&mut self, start_ms: i64, end_ms: i64) {
        if start_ms >= end_ms {
            return;
        }
        let effective_start_ms = match self.high_water_ms {
            Some(high_water) if end_ms <= high_water => return,
            Some(high_water) => start_ms.max(high_water),
            None => start_ms,
        };
        self.high_water_ms = Some(end_ms);
        let mut cursor_ms = effective_start_ms;
        while cursor_ms < end_ms {
            let bucket_start_ms = cursor_ms
                .div_euclid(self.bucket_ms)
                .saturating_mul(self.bucket_ms);
            let chunk_end_ms = end_ms.min(bucket_start_ms.saturating_add(self.bucket_ms));
            if self.current_bucket_start_ms != Some(bucket_start_ms) {
                if let Some(current_start) = self.current_bucket_start_ms {
                    assert!(
                        bucket_start_ms > current_start,
                        "coverage bucket sweep received out-of-order bucket {bucket_start_ms} <= {current_start}"
                    );
                }
                self.flush_current_bucket();
                self.current_bucket_start_ms = Some(bucket_start_ms);
            }
            self.current_bucket.push((cursor_ms, chunk_end_ms));
            cursor_ms = chunk_end_ms;
        }
    }

    fn flush_current_bucket(&mut self) {
        let Some(bucket_start_ms) = self.current_bucket_start_ms.take() else {
            return;
        };
        let bucket =
            std::mem::replace(&mut self.current_bucket, CoverageAccumulator::with_limit(0));
        self.buckets.push(CatalogCoverageBucket {
            start_ms: bucket_start_ms.max(self.window_start),
            end_ms: bucket_start_ms
                .saturating_add(self.bucket_ms)
                .min(self.window_end),
            coverage_ms: bucket.finish().duration_ms,
        });
    }

    fn finish(mut self) -> Vec<CatalogCoverageBucket> {
        self.flush_current_bucket();
        self.buckets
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
        if self.range_limit > 0 {
            self.recent.push_back(range);
            if self.recent.len() > self.range_limit {
                self.recent.pop_front();
            }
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

    fn reference_coverage_buckets(
        ranges: &[(i64, i64)],
        window: &std::ops::Range<i64>,
        bucket_ms: i64,
    ) -> Vec<CatalogCoverageBucket> {
        let mut buckets = BTreeMap::<i64, CoverageAccumulator>::new();
        for &(start_ms, end_ms) in ranges {
            let mut cursor_ms = start_ms;
            while cursor_ms < end_ms {
                let bucket_start_ms = cursor_ms.div_euclid(bucket_ms).saturating_mul(bucket_ms);
                let chunk_end_ms = end_ms.min(bucket_start_ms.saturating_add(bucket_ms));
                buckets
                    .entry(bucket_start_ms)
                    .or_insert_with(|| CoverageAccumulator::with_limit(0))
                    .push((cursor_ms, chunk_end_ms));
                cursor_ms = chunk_end_ms;
            }
        }
        buckets
            .into_iter()
            .map(|(bucket_start_ms, bucket)| CatalogCoverageBucket {
                start_ms: bucket_start_ms.max(window.start),
                end_ms: bucket_start_ms.saturating_add(bucket_ms).min(window.end),
                coverage_ms: bucket.finish().duration_ms,
            })
            .collect()
    }

    #[test]
    fn linear_bucket_sweep_matches_btree_reference_on_edge_cases() {
        type BucketSweepCase<'a> = (&'a str, std::ops::Range<i64>, i64, &'a [(i64, i64)]);
        let cases: &[BucketSweepCase<'_>] = &[
            ("empty", 0..10_000, 1_000, &[]),
            (
                "inverted_and_zero",
                0..10_000,
                1_000,
                &[(500, 500), (800, 400)],
            ),
            (
                "overlapping_and_contained",
                50..3_200,
                1_000,
                &[
                    (100, 2_500),
                    (200, 300),
                    (200, 2_700),
                    (2_701, 2_800),
                    (2_802, 3_150),
                ],
            ),
            (
                "boundary_tolerance_not_bridged",
                0..3_000,
                1_000,
                &[(100, 999), (1_000, 1_999), (2_000, 2_500)],
            ),
            (
                "exact_boundary_overlap",
                0..3_000,
                1_000,
                &[(100, 2_000), (200, 2_000), (200, 2_500)],
            ),
            (
                "negative_timestamps",
                -2_500..1_500,
                1_000,
                &[(-2_400, -1_200), (-1_500, -500), (-499, 250), (800, 1_400)],
            ),
        ];

        for (label, window, bucket_ms, input) in cases {
            let mut sorted = input.to_vec();
            sorted.sort_unstable();
            let mut sweep = BucketCoverageSweep::new(window, *bucket_ms);
            for &(start_ms, end_ms) in &sorted {
                sweep.push_sorted(start_ms, end_ms);
            }
            assert_eq!(
                sweep.finish(),
                reference_coverage_buckets(&sorted, window, *bucket_ms),
                "bucket sweep diverged for case {label}"
            );
        }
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

    #[test]
    fn coverage_attributes_hard_linked_remainder_to_min_id_and_skips_active_selected_bytes() {
        let root = coverage_dir("turso-recording-hard-links-active");
        let a_path = root.join("cam_a.mp4");
        let b_path = root.join("cam_b.mp4");
        let c_path = root.join("cam_c.mp4");
        let active_path = root.join("active.mp4");
        std::fs::write(&a_path, vec![0; 65]).unwrap();
        std::fs::hard_link(&a_path, &b_path).unwrap();
        std::fs::hard_link(&a_path, &c_path).unwrap();
        std::fs::write(&active_path, vec![0; 100]).unwrap();

        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        for (recording_id, stream_id, path, finalized) in [
            ("rec-1", "cam/a", &b_path, true),
            ("rec-2", "cam/b", &a_path, true),
            ("rec-3", "cam/c", &c_path, true),
            ("rec-4", "cam/d", &active_path, false),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: recording_id.to_owned(),
                    stream_id: stream_id.to_owned(),
                    source_id: Some("cam".to_owned()),
                    logical_stream_id: stream_id.rsplit('/').next().map(str::to_owned),
                    started_at_ms: 1_000,
                    ended_at_ms: finalized.then_some(2_000),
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
            if finalized {
                handle
                    .update_recording_path(recording_id, path, true)
                    .unwrap();
            }
        }

        let coverage = handle.coverage(1_000..2_000).unwrap();
        assert_eq!(coverage.streams.len(), 4);
        assert_eq!(coverage.streams[0].recording_bytes, 23);
        assert_eq!(coverage.streams[0].selected_fragment_bytes, 23);
        assert_eq!(coverage.streams[1].recording_bytes, 21);
        assert_eq!(coverage.streams[1].selected_fragment_bytes, 21);
        assert_eq!(coverage.streams[2].recording_bytes, 21);
        assert_eq!(coverage.streams[2].selected_fragment_bytes, 21);
        assert_eq!(coverage.streams[3].active_files, 1);
        assert_eq!(coverage.streams[3].finalized_files, 0);
        assert_eq!(coverage.streams[3].recording_bytes, 0);
        assert_eq!(coverage.streams[3].selected_fragment_bytes, 0);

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

async fn insert_event_text_terms(
    connection: &turso::Connection,
    event_id: &str,
    text: &str,
) -> anyhow::Result<()> {
    const MAX_EVENT_TEXT_TOKENS: usize = 32;
    const MAX_SEARCH_DISPLAY_CHARS: usize = 256;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let display: String = trimmed.chars().take(MAX_SEARCH_DISPLAY_CHARS).collect();
    if normalized.len() <= crate::storage::search::MAX_TERM_BYTES {
        execute_cached(
            connection,
            "INSERT OR IGNORE INTO recording_event_search_terms (
                 event_id, field, normalized_value, display_value
             ) VALUES (?1, 'event_text', ?2, ?3)",
            turso::params![event_id, normalized.clone(), display.as_str()],
        )
        .await?;
    }
    let mut seen_tokens = std::collections::HashSet::new();
    for token in normalized
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| {
            token.len() >= 2
                && token.len() <= crate::storage::search::MAX_TERM_BYTES
                && *token != normalized
        })
    {
        if seen_tokens.len() >= MAX_EVENT_TEXT_TOKENS {
            break;
        }
        if !seen_tokens.insert(token) {
            continue;
        }
        execute_cached(
            connection,
            "INSERT OR IGNORE INTO recording_event_search_terms (
                 event_id, field, normalized_value, display_value
             ) VALUES (?1, 'event_text', ?2, ?3)",
            turso::params![event_id, token, display.as_str()],
        )
        .await?;
    }
    Ok(())
}

async fn replace_intrinsic_event_terms(
    connection: &turso::Connection,
    event: &TimelineEvent,
) -> anyhow::Result<()> {
    let event_id = event.id.as_str();
    execute_cached(
        connection,
        "DELETE FROM recording_event_search_terms
         WHERE event_id = ?1
           AND field IN ('event_type', 'event_text', 'event_object_class', 'event_face_name')",
        turso::params![event_id],
    )
    .await?;
    execute_cached(
        connection,
        "INSERT INTO recording_event_search_terms (
             event_id, field, normalized_value, display_value
         ) VALUES (?1, 'event_type', lower(trim(?2)), ?3)",
        turso::params![event_id, event.kind.as_str(), event.kind.as_str()],
    )
    .await?;
    if let Some(text) = event.text.as_deref() {
        insert_event_text_terms(connection, event_id, text).await?;
    }
    if let Some(scene) = &event.scene {
        insert_event_text_terms(connection, event_id, &scene.summary).await?;
        if let Some(detail) = scene.detail.as_deref() {
            insert_event_text_terms(connection, event_id, detail).await?;
        }
        for tag in &scene.tags {
            insert_event_text_terms(connection, event_id, tag).await?;
        }
    }
    for obj in event.object.iter().chain(&event.related_objects) {
        if let Ok(normalized) = normalize_search_text(&obj.class_name) {
            execute_cached(
                connection,
                "INSERT OR IGNORE INTO recording_event_search_terms (
                     event_id, field, normalized_value, display_value
                 ) VALUES (?1, 'event_object_class', ?2, ?3)",
                turso::params![event_id, normalized, obj.class_name.as_str()],
            )
            .await?;
        }
        if let Some(crate::storage::metadata::EventObjectDetails::Person(person)) = &obj.details {
            let face_label = match person.identity_status {
                crate::storage::metadata::PersonIdentityStatus::Known => person.name.as_deref(),
                crate::storage::metadata::PersonIdentityStatus::Unknown => Some("unknown"),
                crate::storage::metadata::PersonIdentityStatus::NotEvaluated => None,
            };
            if let Some(label) = face_label
                && let Ok(normalized) = normalize_search_text(label)
            {
                execute_cached(
                    connection,
                    "INSERT OR IGNORE INTO recording_event_search_terms (
                         event_id, field, normalized_value, display_value
                     ) VALUES (?1, 'event_face_name', ?2, ?3)",
                    turso::params![event_id, normalized, label],
                )
                .await?;
            }
        }
    }
    Ok(())
}

const RECONCILE_KEYFRAMES_FOR_EVENT_SQL: &str = "SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     JOIN recording_fragments AS f ON f.recording_id = r.id
     JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 1
       AND r.ended_at_ms > ?4
       AND r.started_at_ms <= ?4
       AND f.start_ms <= ?4
       AND f.start_ms + f.duration_ms > ?4
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     UNION ALL
     SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     JOIN recording_fragments AS f ON f.recording_id = r.id
     JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 1
       AND r.ended_at_ms IS NULL
       AND r.started_at_ms <= ?4
       AND f.start_ms <= ?4
       AND f.start_ms + f.duration_ms > ?4
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     UNION ALL
     SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     JOIN recording_fragments AS f ON f.recording_id = r.id
     JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 0
       AND r.started_at_ms <= ?4
       AND COALESCE(r.ended_at_ms, ?4 + 1) > ?4
       AND f.start_ms <= ?4
       AND f.start_ms + f.duration_ms > ?4
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     ORDER BY 1, 4 DESC, 5 DESC, 3 DESC";

const EVENT_KEYFRAME_LOOKAHEAD_MS: i64 = 10_000;

const RECONCILE_KEYFRAMES_LOOKAHEAD_SQL: &str = "SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 1
       AND r.ended_at_ms >= ?4
       AND r.started_at_ms <= ?5
       AND f.start_ms >= ?4
       AND f.start_ms <= ?5
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     UNION ALL
     SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 1
       AND r.ended_at_ms IS NULL
       AND r.started_at_ms <= ?5
       AND f.start_ms >= ?4
       AND f.start_ms <= ?5
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     UNION ALL
     SELECT r.logical_stream_id,
            f.recording_id,
            f.sequence,
            f.start_ms,
            r.started_at_ms
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id
      AND k.fragment_sequence = f.sequence
     WHERE r.source_id = ?1
       AND r.logical_stream_id IS NOT NULL
       AND (?2 IS NULL OR r.logical_stream_id = ?3)
       AND r.finalized = 0
       AND COALESCE(r.ended_at_ms, ?4) >= ?4
       AND r.started_at_ms <= ?5
       AND f.start_ms >= ?4
       AND f.start_ms <= ?5
       AND NOT EXISTS (
           SELECT 1 FROM recording_maintenance_claims
           WHERE recording_id = r.id AND active = 1
       )
     ORDER BY 4 ASC, 5 ASC, 3 ASC";

async fn upsert_event_keyframe(
    connection: &turso::Connection,
    event_id: &str,
    stream_id: &str,
    recording_id: &str,
    fragment_sequence: i64,
) -> anyhow::Result<()> {
    connection
        .execute(
            UPSERT_EVENT_KEYFRAME_SQL,
            turso::params![event_id, stream_id, recording_id, fragment_sequence],
        )
        .await?;
    Ok(())
}

async fn reconcile_keyframes_for_event(
    connection: &turso::Connection,
    event_id: &str,
    source_id: &str,
    stream_id: Option<&str>,
    event_time_ms: i64,
) -> anyhow::Result<()> {
    let mut rows = query_cached(
        connection,
        RECONCILE_KEYFRAMES_FOR_EVENT_SQL,
        turso::params![source_id, stream_id, stream_id, event_time_ms],
    )
    .await?;
    let mut linked_streams = std::collections::HashSet::new();
    while let Some(row) = rows.next().await? {
        let logical_stream_id = row.get::<String>(0)?;
        if !linked_streams.insert(logical_stream_id.clone()) {
            continue;
        }
        upsert_event_keyframe(
            connection,
            event_id,
            &logical_stream_id,
            &row.get::<String>(1)?,
            row.get::<i64>(2)?,
        )
        .await?;
    }
    drop(rows);
    if stream_id.is_some_and(|target| linked_streams.contains(target))
        || (stream_id.is_none()
            && linked_streams.contains("main")
            && linked_streams.contains("sub"))
    {
        return Ok(());
    }
    let lookahead_end_ms = event_time_ms.saturating_add(EVENT_KEYFRAME_LOOKAHEAD_MS);
    let mut lookahead_rows = query_cached(
        connection,
        RECONCILE_KEYFRAMES_LOOKAHEAD_SQL,
        turso::params![
            source_id,
            stream_id,
            stream_id,
            event_time_ms,
            lookahead_end_ms,
        ],
    )
    .await?;
    while let Some(row) = lookahead_rows.next().await? {
        let logical_stream_id = row.get::<String>(0)?;
        if !linked_streams.insert(logical_stream_id.clone()) {
            continue;
        }
        upsert_event_keyframe(
            connection,
            event_id,
            &logical_stream_id,
            &row.get::<String>(1)?,
            row.get::<i64>(2)?,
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
    .await?;
    if duration_ms > 0 {
        let single_window = [(
            fragment_sequence,
            start_ms,
            start_ms.saturating_add(duration_ms),
        )];
        reconcile_first_fragment_lookahead(
            connection,
            &source_id,
            &stream_id,
            recording_id,
            Some(&single_window),
        )
        .await?;
    }
    Ok(())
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
    if duration_ms <= 0 {
        return Ok(());
    }
    let end_ms = start_ms
        .checked_add(duration_ms)
        .ok_or_else(|| anyhow::anyhow!("event reconciliation window overflow"))?;
    let mut events = query_cached(
        connection,
        RECONCILE_EVENTS_SQL,
        turso::params![source_id, stream_id, start_ms, end_ms],
    )
    .await?;
    let fragment_sequence = to_i64(fragment_sequence, "fragment sequence")?;
    let mut matches = Vec::new();
    while let Some(event) = events.next().await? {
        matches.push((event.get::<String>(0)?, fragment_sequence));
    }
    drop(events);
    upsert_event_keyframes(connection, stream_id, recording_id, matches).await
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
    let mut rows = connection
        .query(
            "SELECT start_time_ms FROM recording_events WHERE id = ?1",
            turso::params![id],
        )
        .await?;
    if let Some(row) = rows.next().await? {
        let start_time_ms: i64 = row.get(0)?;
        update_max_event_span(connection, start_time_ms, Some(end_time_ms)).await?;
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
             WHERE (thumbnail_filename IS NOT NULL
                 OR (source = 'camera' AND (attachments_json LIKE '%isapi-%' OR attachments_json LIKE '%ingest-%')))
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
                if attachment.id.starts_with("isapi-") || attachment.id.starts_with("ingest-") {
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
    let (_, max_event_span_ms, _) = read_search_state(connection).await?;
    let lower_start_ms = start_ms.saturating_sub(max_event_span_ms);
    let mut rows = connection
        .query(
            "SELECT id, camera_id, stream, source, kind, start_time_ms,
                    end_time_ms, confidence, bbox_json, zone, thumbnail_filename,
                    revision, bbox_attachment_id, attachments_json,
                    canonical_attachment_id, icon_key, rejected_icon_key,
                    text, payload_json, object_json, related_objects_json, scene_json
             FROM recording_events
             WHERE camera_id = ?1
               AND start_time_ms >= ?4
               AND start_time_ms < ?3
               AND CASE WHEN end_time_ms > start_time_ms THEN end_time_ms ELSE start_time_ms + 1 END > ?2
             ORDER BY start_time_ms, id",
            turso::params![camera_id, start_ms, end_ms, lower_start_ms],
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
                    text, payload_json, object_json, related_objects_json, scene_json";

const EVENT_BY_ID_SQL: &str = "SELECT id, camera_id, stream, source, kind, start_time_ms,
                    end_time_ms, confidence, bbox_json, zone, thumbnail_filename,
                    revision, bbox_attachment_id, attachments_json,
                    canonical_attachment_id, icon_key, rejected_icon_key,
                    text, payload_json, object_json, related_objects_json, scene_json
                    FROM recording_events WHERE id = ?1";

async fn event_by_id(
    connection: &turso::Connection,
    id: &str,
) -> anyhow::Result<Option<TimelineEvent>> {
    query_optional_row_cached(connection, EVENT_BY_ID_SQL, turso::params![id])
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
                 WHERE event_id = ?1
                   AND field NOT IN ('event_type', 'event_text', 'event_object_class', 'event_face_name')",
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

async fn record_global_search_mutation(connection: &turso::Connection) -> anyhow::Result<()> {
    connection
        .execute(
            "UPDATE recording_event_search_state
             SET global_search_mutation_revision = global_search_mutation_revision + 1
             WHERE id = 1",
            (),
        )
        .await?;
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
    let (search_revision, max_event_span_ms, global_search_mutation_revision) =
        read_search_state(connection).await?;
    let (
        event_snapshot_rowid,
        search_revision,
        global_search_mutation_revision,
        last_start_time_ms,
        last_event_id,
    ) = match cursor {
        Some(EventSearchCursor::Metadata {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the metadata query"),
        None => (
            maximum_rowid(connection, "recording_events").await?,
            search_revision,
            global_search_mutation_revision,
            None,
            None,
        ),
    };
    let snapshot_scope = SearchSnapshotScope {
        start_time_ms: query.start_time_ms,
        end_time_ms: query.end_time_ms,
        max_event_span_ms,
        cursor_start_time_ms: last_start_time_ms,
        global_search_mutation_revision,
        source_ids: &query.source_ids,
    };
    if last_start_time_ms.is_some() {
        ensure_search_snapshot_current(
            connection,
            search_revision,
            event_snapshot_rowid,
            &snapshot_scope,
        )
        .await?;
    }

    let lower_start_ms = query.start_time_ms.saturating_sub(max_event_span_ms);
    let mut sql = String::from(
        "FROM recording_events AS e
                 WHERE (e.stream IS NULL OR e.stream = ?1)
                     AND e.start_time_ms >= ?5
                     AND e.start_time_ms < ?2
                     AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?3
                     AND e.rowid <= ?4",
    );
    let mut params = vec![
        turso::Value::Text(query.stream_id.clone()),
        turso::Value::Integer(query.end_time_ms),
        turso::Value::Integer(query.start_time_ms),
        turso::Value::Integer(event_snapshot_rowid),
        turso::Value::Integer(lower_start_ms),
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
            " AND e.start_time_ms <= ?{}
              AND (
                  e.start_time_ms < ?{}
                  OR (e.start_time_ms = ?{} AND e.id > ?{})
              )",
            params.len() + 1,
            params.len() + 2,
            params.len() + 3,
            params.len() + 4,
        ));
        params.push(turso::Value::Integer(last_start_time_ms));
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
    drop(rows);
    workflow::hydrate(connection, query.workflow.as_ref(), &mut hits).await?;
    if query.include_preview_keyframes {
        attach_default_previews(connection, &mut hits, &query.stream_id).await?;
    }
    ensure_search_snapshot_current(
        connection,
        search_revision,
        event_snapshot_rowid,
        &snapshot_scope,
    )
    .await?;
    let next_page_token = has_more
        .then(|| {
            let last = hits
                .last()
                .ok_or_else(|| anyhow::anyhow!("event search page has no cursor row"))?;
            encode_search_cursor(&EventSearchCursor::Metadata {
                fingerprint,
                event_snapshot_rowid,
                search_revision,
                global_search_mutation_revision,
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
    let (current_revision, max_event_span_ms, current_global_revision) =
        read_search_state(connection).await?;
    let (
        event_snapshot_rowid,
        search_revision,
        global_search_mutation_revision,
        last_start_time_ms,
        last_event_id,
    ) = match cursor {
        Some(EventSearchCursor::Text {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the text query"),
        None => (
            maximum_rowid(connection, "recording_events").await?,
            current_revision,
            current_global_revision,
            None,
            None,
        ),
    };
    let scoped_sources = query.source_id.iter().cloned().collect::<Vec<_>>();
    let snapshot_scope = SearchSnapshotScope {
        start_time_ms: query.start_time_ms,
        end_time_ms: query.end_time_ms,
        max_event_span_ms,
        cursor_start_time_ms: last_start_time_ms,
        global_search_mutation_revision,
        source_ids: &scoped_sources,
    };
    if last_start_time_ms.is_some() {
        ensure_search_snapshot_current(
            connection,
            search_revision,
            event_snapshot_rowid,
            &snapshot_scope,
        )
        .await?;
    }
    let prefix_end = format!("{}\u{10ffff}", query.query);
    let field = query.field.map(|field| field.as_str().to_owned());
    let include_event_text = i64::from(query.field == Some(crate::storage::EventSearchField::Text));
    let source_id = query.source_id;
    let lower_start_ms = query.start_time_ms.saturating_sub(max_event_span_ms);
    let mut sql = String::from(
        "FROM recording_events AS e
             WHERE EXISTS (SELECT 1 FROM recording_event_search_terms AS t
               WHERE t.event_id = e.id AND t.normalized_value >= ?1 AND t.normalized_value < ?2
               AND (?3 IS NULL OR t.field = ?4
                    OR (?5 = 1 AND t.field = 'event_text')
                    OR (?4 = 'object_class' AND t.field = 'event_object_class')
                    OR (?4 = 'face_name' AND t.field = 'event_face_name'))
             )
               AND (?6 IS NULL OR e.camera_id = ?7)
                   AND (e.stream IS NULL OR e.stream = ?8)
                   AND e.start_time_ms >= ?12
                   AND e.start_time_ms < ?10
                   AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?9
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
        lower_start_ms,
    ]
    .into_iter()
    .collect::<Result<Vec<_>, _>>()?;
    workflow::append_filter(query.workflow.as_ref(), &mut sql, &mut params)?;
    let workflow_counts =
        workflow::counts(connection, query.workflow.as_ref(), &sql, &params).await?;
    if let (Some(last_start_time_ms), Some(last_event_id)) = (last_start_time_ms, last_event_id) {
        sql.push_str(&format!(
            " AND e.start_time_ms <= ?{}
              AND (e.start_time_ms < ?{}
                OR (e.start_time_ms = ?{} AND e.id > ?{}))",
            params.len() + 1,
            params.len() + 2,
            params.len() + 3,
            params.len() + 4,
        ));
        params.extend([
            turso::Value::Integer(last_start_time_ms),
            turso::Value::Integer(last_start_time_ms),
            turso::Value::Integer(last_start_time_ms),
            turso::Value::Text(last_event_id),
        ]);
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
    drop(rows);
    attach_default_previews(connection, &mut hits, &query.stream_id).await?;
    workflow::hydrate(connection, query.workflow.as_ref(), &mut hits).await?;
    ensure_search_snapshot_current(
        connection,
        search_revision,
        event_snapshot_rowid,
        &snapshot_scope,
    )
    .await?;
    let next_page_token = has_more
        .then(|| {
            let last = hits
                .last()
                .ok_or_else(|| anyhow::anyhow!("event search page has no cursor row"))?;
            encode_search_cursor(&EventSearchCursor::Text {
                fingerprint,
                event_snapshot_rowid,
                search_revision,
                global_search_mutation_revision,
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
    let (current_revision, max_event_span_ms, current_global_revision) =
        read_search_state(connection).await?;
    let (
        event_snapshot_rowid,
        embedding_snapshot_rowid,
        search_revision,
        global_search_mutation_revision,
        last_distance,
        last_start_time_ms,
        last_event_id,
    ) = match cursor {
        Some(EventSearchCursor::Semantic {
            fingerprint: token_fingerprint,
            event_snapshot_rowid,
            embedding_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            last_distance_bits,
            last_start_time_ms,
            last_event_id,
        }) if token_fingerprint == fingerprint => (
            event_snapshot_rowid,
            embedding_snapshot_rowid,
            search_revision,
            global_search_mutation_revision,
            Some(f64::from_bits(last_distance_bits)),
            Some(last_start_time_ms),
            Some(last_event_id),
        ),
        Some(_) => anyhow::bail!("event search page token does not match the semantic query"),
        None => (
            maximum_rowid(connection, "recording_events").await?,
            maximum_rowid(connection, "recording_event_embeddings").await?,
            current_revision,
            current_global_revision,
            None,
            None,
            None,
        ),
    };
    let scoped_sources = query.source_id.iter().cloned().collect::<Vec<_>>();
    let snapshot_scope = SearchSnapshotScope {
        start_time_ms: query.start_time_ms,
        end_time_ms: query.end_time_ms,
        max_event_span_ms,
        cursor_start_time_ms: None,
        global_search_mutation_revision,
        source_ids: &scoped_sources,
    };
    ensure_search_snapshot_current(
        connection,
        search_revision,
        event_snapshot_rowid,
        &snapshot_scope,
    )
    .await?;
    let dimensions = i64::try_from(query.embedding.values.len())?;
    let encoded = serde_json::to_string(&query.embedding.values)?;
    let source_id = query.source_id;
    let lower_start_ms = query.start_time_ms.saturating_sub(max_event_span_ms);
    // A legacy embedding without a revision is valid only for an event that has never changed.
    let mut from_sql = String::from(
        "FROM recording_event_embeddings AS s JOIN recording_events AS e ON e.id = s.event_id
         WHERE COALESCE(s.event_revision, 1) = e.revision
             AND s.model_id = ?2 AND s.model_version = '' AND s.dimensions = ?3 AND (?4 IS NULL OR e.camera_id = ?5)
             AND (e.stream IS NULL OR e.stream = ?6) AND e.start_time_ms >= ?11 AND e.start_time_ms < ?8
             AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?7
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
        lower_start_ms,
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
    ensure_search_snapshot_current(
        connection,
        search_revision,
        event_snapshot_rowid,
        &snapshot_scope,
    )
    .await?;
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
                global_search_mutation_revision,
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
    query_optional_row_cached(connection, sql, ())
        .await?
        .ok_or_else(|| anyhow::anyhow!("event search snapshot query returned no row"))?
        .get(0)
        .map_err(Into::into)
}

async fn maximum_search_revision(connection: &turso::Connection) -> anyhow::Result<i64> {
    query_optional_row_cached(
        connection,
        "SELECT revision FROM recording_event_search_state WHERE id = 1",
        (),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("event search revision query returned no row"))?
    .get(0)
    .map_err(Into::into)
}

struct SearchSnapshotScope<'a> {
    start_time_ms: i64,
    end_time_ms: i64,
    max_event_span_ms: i64,
    cursor_start_time_ms: Option<i64>,
    global_search_mutation_revision: i64,
    source_ids: &'a [String],
}

async fn ensure_search_snapshot_current(
    connection: &turso::Connection,
    search_revision: i64,
    event_snapshot_rowid: i64,
    scope: &SearchSnapshotScope<'_>,
) -> anyhow::Result<()> {
    let (_, _, current_global_revision) = read_search_state(connection).await?;
    if current_global_revision != scope.global_search_mutation_revision {
        anyhow::bail!("event search snapshot changed; restart the query");
    }
    let lower_start_ms = scope.start_time_ms.saturating_sub(scope.max_event_span_ms);
    let mut sql = String::from(
        "SELECT 1 FROM recording_events AS e
         WHERE e.search_revision > ?1
           AND e.rowid <= ?2
           AND e.start_time_ms >= ?3
           AND e.start_time_ms < ?4
           AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?5",
    );
    let mut params = vec![
        turso::Value::Integer(search_revision),
        turso::Value::Integer(event_snapshot_rowid),
        turso::Value::Integer(lower_start_ms),
        turso::Value::Integer(scope.end_time_ms),
        turso::Value::Integer(scope.start_time_ms),
    ];
    if let Some(cursor_start_time_ms) = scope.cursor_start_time_ms {
        sql.push_str(&format!(" AND e.start_time_ms <= ?{}", params.len() + 1));
        params.push(turso::Value::Integer(cursor_start_time_ms));
    }
    append_text_filter(&mut sql, "e.camera_id", scope.source_ids, &mut params);
    sql.push_str(" LIMIT 1");
    let mut rows = connection
        .query(sql, turso::params_from_iter(params))
        .await?;
    let changed = rows.next().await?.is_some();
    drop(rows);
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
                         CROSS JOIN recording_files AS r
                             ON r.source_id = q.source_id
                            AND r.logical_stream_id = q.stream_id
                         CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
                         CROSS JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                         WHERE r.finalized = 1
                             AND r.ended_at_ms > q.start_time_ms
                             AND r.started_at_ms < q.end_time_ms
                             AND f.start_ms < q.end_time_ms
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
                             AND f.start_ms + f.duration_ms > q.start_time_ms
                         UNION ALL
                         SELECT q.request_index, q.event_id, q.stream_id, q.event_time_ms,
                                        r.id AS recording_id, f.sequence, f.start_ms, r.path,
                                        k.byte_offset, k.byte_len
                         FROM requested AS q
                         CROSS JOIN recording_files AS r
                             ON r.source_id = q.source_id
                            AND r.logical_stream_id = q.stream_id
                         CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
                         CROSS JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                         WHERE ((r.finalized = 1 AND r.ended_at_ms IS NULL)
                                OR (r.finalized = 0 AND COALESCE(r.ended_at_ms, q.end_time_ms) > q.start_time_ms))
                             AND r.started_at_ms < q.end_time_ms
                             AND f.start_ms < q.end_time_ms
                             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
                             AND f.start_ms + f.duration_ms > q.start_time_ms
                         UNION ALL
                         SELECT q.request_index, q.event_id, q.stream_id, q.event_time_ms,
                                        r.id AS recording_id, f.sequence, f.start_ms, r.path,
                                        k.byte_offset, k.byte_len
                         FROM requested AS q
                         CROSS JOIN recording_files AS r
                             ON r.source_id IS NULL
                            AND r.stream_id = q.recording_stream_id
                         CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
                         CROSS JOIN recording_keyframes AS k
                             ON k.recording_id = f.recording_id
                            AND k.fragment_sequence = f.sequence
                         WHERE r.started_at_ms < q.end_time_ms
                             AND COALESCE(r.ended_at_ms, q.end_time_ms) > q.start_time_ms
                             AND f.start_ms < q.end_time_ms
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

const RESOLVE_SCRUB_KEYFRAME_SQL: &str = "SELECT r.id, f.sequence, f.start_ms, r.finalized,
            r.path, r.init_offset, r.init_len,
            f.byte_offset, f.byte_len,
            k.byte_offset, k.byte_len
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id AND k.fragment_sequence = f.sequence
     WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms > ?2 AND r.started_at_ms < ?3
       AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
       AND f.start_ms < ?3 AND f.start_ms + f.duration_ms > ?2
       AND ((r.source_id = ?4 AND r.logical_stream_id = ?5)
            OR (r.source_id IS NULL AND (r.logical_stream_id IS NULL OR r.logical_stream_id = ?5)))
     UNION ALL
     SELECT r.id, f.sequence, f.start_ms, r.finalized,
            r.path, r.init_offset, r.init_len,
            f.byte_offset, f.byte_len,
            k.byte_offset, k.byte_len
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id AND k.fragment_sequence = f.sequence
     WHERE r.stream_id = ?1 AND r.finalized = 1 AND r.ended_at_ms IS NULL AND r.started_at_ms < ?3
       AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
       AND f.start_ms < ?3 AND f.start_ms + f.duration_ms > ?2
       AND ((r.source_id = ?4 AND r.logical_stream_id = ?5)
            OR (r.source_id IS NULL AND (r.logical_stream_id IS NULL OR r.logical_stream_id = ?5)))
     UNION ALL
     SELECT r.id, f.sequence, f.start_ms, r.finalized,
            r.path, r.init_offset, r.init_len,
            f.byte_offset, f.byte_len,
            k.byte_offset, k.byte_len
     FROM recording_files AS r
     CROSS JOIN recording_fragments AS f ON f.recording_id = r.id
     CROSS JOIN recording_keyframes AS k
       ON k.recording_id = f.recording_id AND k.fragment_sequence = f.sequence
     WHERE r.stream_id = ?1 AND r.finalized = 0 AND r.started_at_ms < ?3 AND COALESCE(r.ended_at_ms, ?3) > ?2
       AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
       AND f.start_ms < ?3 AND f.start_ms + f.duration_ms > ?2
       AND ((r.source_id = ?4 AND r.logical_stream_id = ?5)
            OR (r.source_id IS NULL AND (r.logical_stream_id IS NULL OR r.logical_stream_id = ?5)))
     ORDER BY 3 DESC, 2 DESC
     LIMIT 1";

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
    let mut rows = query_cached(
        connection,
        RESOLVE_SCRUB_KEYFRAME_SQL,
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

const FILE_CATALOG_STATS_FAST_SQL: &str =
    "SELECT recording_files, finalized_files, active_files, protected_files, recording_bytes
 FROM recording_file_totals
 WHERE singleton = 1";

// ponytail: Maintain recording file stats in O(1) via triggers, delegating shared-identity hardlinks to fallback recomputation.
const FILE_TOTALS_TRIGGERS_SQL: &str = "
DROP TRIGGER IF EXISTS recording_file_totals_insert;
CREATE TRIGGER recording_file_totals_insert
AFTER INSERT ON recording_files
BEGIN
    UPDATE recording_file_totals
    SET recording_files = CASE
            WHEN recording_files IS NULL OR recording_files >= 9223372036854775807 THEN NULL
            ELSE recording_files + 1
        END,
        finalized_files = CASE
            WHEN finalized_files IS NULL THEN NULL
            WHEN NEW.finalized = 1 THEN CASE WHEN finalized_files >= 9223372036854775807 THEN NULL ELSE finalized_files + 1 END
            ELSE finalized_files
        END,
        active_files = CASE
            WHEN active_files IS NULL THEN NULL
            WHEN NEW.finalized = 0 THEN CASE WHEN active_files >= 9223372036854775807 THEN NULL ELSE active_files + 1 END
            ELSE active_files
        END,
        protected_files = CASE
            WHEN protected_files IS NULL THEN NULL
            WHEN NEW.protected = 1 THEN CASE WHEN protected_files >= 9223372036854775807 THEN NULL ELSE protected_files + 1 END
            ELSE protected_files
        END,
        recording_bytes = CASE
            WHEN NEW.finalized != 1 THEN recording_bytes
            WHEN recording_bytes IS NULL OR typeof(NEW.file_bytes) != 'integer' OR NEW.file_bytes < 0 THEN NULL
            WHEN EXISTS (
                SELECT 1 FROM recording_files AS other
                WHERE other.finalized = 1
                  AND COALESCE(other.file_identity, 'path:' || other.path) = COALESCE(NEW.file_identity, 'path:' || NEW.path)
                  AND other.id != NEW.id
            ) THEN NULL
            WHEN recording_bytes > 9223372036854775807 - NEW.file_bytes THEN NULL
            ELSE recording_bytes + NEW.file_bytes
        END
    WHERE singleton = 1;
END;
DROP TRIGGER IF EXISTS recording_file_totals_update;
CREATE TRIGGER recording_file_totals_update
AFTER UPDATE ON recording_files
BEGIN
    UPDATE recording_file_totals
    SET finalized_files = CASE
            WHEN finalized_files IS NULL
                OR finalized_files < CASE WHEN OLD.finalized = 1 THEN 1 ELSE 0 END THEN NULL
            ELSE finalized_files
                + CASE WHEN NEW.finalized = 1 THEN 1 ELSE 0 END
                - CASE WHEN OLD.finalized = 1 THEN 1 ELSE 0 END
        END,
        active_files = CASE
            WHEN active_files IS NULL
                OR active_files < CASE WHEN OLD.finalized = 0 THEN 1 ELSE 0 END THEN NULL
            ELSE active_files
                + CASE WHEN NEW.finalized = 0 THEN 1 ELSE 0 END
                - CASE WHEN OLD.finalized = 0 THEN 1 ELSE 0 END
        END,
        protected_files = CASE
            WHEN protected_files IS NULL
                OR protected_files < CASE WHEN OLD.protected = 1 THEN 1 ELSE 0 END THEN NULL
            ELSE protected_files
                + CASE WHEN NEW.protected = 1 THEN 1 ELSE 0 END
                - CASE WHEN OLD.protected = 1 THEN 1 ELSE 0 END
        END,
        recording_bytes = CASE
            WHEN OLD.finalized != 1 AND NEW.finalized != 1 THEN recording_bytes
            WHEN OLD.finalized = 1 AND NEW.finalized = 1
                AND OLD.file_bytes = NEW.file_bytes
                AND OLD.file_identity IS NEW.file_identity
                AND OLD.path = NEW.path THEN recording_bytes
            WHEN recording_bytes IS NULL THEN NULL
            WHEN OLD.finalized != 1 AND NEW.finalized = 1
                AND typeof(NEW.file_bytes) = 'integer' AND NEW.file_bytes >= 0
                AND NOT EXISTS (
                    SELECT 1 FROM recording_files AS other
                    WHERE other.finalized = 1
                      AND COALESCE(other.file_identity, 'path:' || other.path) = COALESCE(NEW.file_identity, 'path:' || NEW.path)
                      AND other.id != NEW.id
                )
                AND recording_bytes <= 9223372036854775807 - NEW.file_bytes
                THEN recording_bytes + NEW.file_bytes
            WHEN OLD.finalized = 1 AND NEW.finalized = 1
                AND OLD.file_identity IS NEW.file_identity
                AND OLD.path = NEW.path
                AND typeof(OLD.file_bytes) = 'integer' AND OLD.file_bytes >= 0
                AND typeof(NEW.file_bytes) = 'integer' AND NEW.file_bytes >= 0
                AND recording_bytes >= OLD.file_bytes
                AND NOT EXISTS (
                    SELECT 1 FROM recording_files AS other
                    WHERE other.finalized = 1
                      AND COALESCE(other.file_identity, 'path:' || other.path) = COALESCE(NEW.file_identity, 'path:' || NEW.path)
                      AND other.id != NEW.id
                )
                AND (recording_bytes - OLD.file_bytes) <= 9223372036854775807 - NEW.file_bytes
                THEN recording_bytes - OLD.file_bytes + NEW.file_bytes
            ELSE NULL
        END
    WHERE singleton = 1;
END;
DROP TRIGGER IF EXISTS recording_file_totals_delete;
CREATE TRIGGER recording_file_totals_delete
AFTER DELETE ON recording_files
BEGIN
    UPDATE recording_file_totals
    SET recording_files = CASE
            WHEN recording_files IS NULL OR recording_files <= 0 THEN NULL
            ELSE recording_files - 1
        END,
        finalized_files = CASE
            WHEN finalized_files IS NULL THEN NULL
            WHEN OLD.finalized = 1 THEN CASE WHEN finalized_files <= 0 THEN NULL ELSE finalized_files - 1 END
            ELSE finalized_files
        END,
        active_files = CASE
            WHEN active_files IS NULL THEN NULL
            WHEN OLD.finalized = 0 THEN CASE WHEN active_files <= 0 THEN NULL ELSE active_files - 1 END
            ELSE active_files
        END,
        protected_files = CASE
            WHEN protected_files IS NULL THEN NULL
            WHEN OLD.protected = 1 THEN CASE WHEN protected_files <= 0 THEN NULL ELSE protected_files - 1 END
            ELSE protected_files
        END,
        recording_bytes = CASE
            WHEN OLD.finalized != 1 THEN recording_bytes
            WHEN recording_bytes IS NULL OR typeof(OLD.file_bytes) != 'integer' OR OLD.file_bytes < 0
                OR recording_bytes < OLD.file_bytes THEN NULL
            WHEN EXISTS (
                SELECT 1 FROM recording_files AS other
                WHERE other.finalized = 1
                  AND COALESCE(other.file_identity, 'path:' || other.path) = COALESCE(OLD.file_identity, 'path:' || OLD.path)
                  AND other.id != OLD.id
            ) THEN NULL
            ELSE recording_bytes - OLD.file_bytes
        END
    WHERE singleton = 1;
END;
";

const FILE_CATALOG_STATS_SQL: &str = "SELECT
     files.recording_files,
     files.finalized_files,
     files.active_files,
     files.protected_files,
     bytes.recording_bytes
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
 ) bytes";

const FRAGMENT_STATS_FAST_SQL: &str =
    "SELECT fragments, fragment_bytes, oldest_start_ms, newest_end_ms
 FROM recording_fragment_totals
 WHERE singleton = 1";

const FRAGMENT_STATS_AGGREGATE_SQL: &str = "SELECT
     COUNT(*) AS fragments,
     COALESCE(SUM(byte_len), 0) AS fragment_bytes,
     MIN(start_ms) AS oldest_recording_at_ms,
     MAX(start_ms + duration_ms) AS newest_recording_at_ms
 FROM recording_fragments";

const EVENT_CATALOG_STATS_SQL: &str = "SELECT
     COUNT(*) AS events,
     COALESCE(SUM(CASE WHEN end_time_ms IS NULL THEN 1 ELSE 0 END), 0) AS open_events,
     COALESCE(SUM(CASE WHEN thumbnail_filename IS NOT NULL THEN 1 ELSE 0 END), 0) AS event_thumbnails
 FROM recording_events";

const FRAGMENT_TOTALS_TRIGGERS_SQL: &str = "
DROP TRIGGER IF EXISTS recording_fragment_totals_insert;
CREATE TRIGGER recording_fragment_totals_insert
AFTER INSERT ON recording_fragments
BEGIN
    UPDATE recording_fragment_totals
    SET fragment_bytes = CASE
            WHEN fragments IS NULL OR fragment_bytes IS NULL
                OR typeof(NEW.byte_len) != 'integer' OR NEW.byte_len < 0
                OR fragment_bytes > 9223372036854775807 - NEW.byte_len
            THEN NULL
            ELSE fragment_bytes + NEW.byte_len
        END,
        oldest_start_ms = CASE
            WHEN fragments IS NULL THEN NULL
            WHEN fragments = 0 THEN NEW.start_ms
            WHEN oldest_start_ms IS NULL THEN NULL
            WHEN NEW.start_ms < oldest_start_ms THEN NEW.start_ms
            ELSE oldest_start_ms
        END,
        newest_end_ms = CASE
            WHEN fragments IS NULL THEN NULL
            WHEN typeof(NEW.start_ms) != 'integer' OR typeof(NEW.duration_ms) != 'integer' THEN NULL
            WHEN NEW.duration_ms > 0 AND NEW.start_ms > 9223372036854775807 - NEW.duration_ms THEN NULL
            WHEN NEW.duration_ms < 0 AND NEW.start_ms < -9223372036854775808 - NEW.duration_ms THEN NULL
            WHEN fragments = 0 THEN NEW.start_ms + NEW.duration_ms
            WHEN newest_end_ms IS NULL THEN NULL
            WHEN NEW.start_ms + NEW.duration_ms > newest_end_ms THEN NEW.start_ms + NEW.duration_ms
            ELSE newest_end_ms
        END,
        fragments = CASE
            WHEN fragments IS NULL OR fragments > 9223372036854775806 THEN NULL
            ELSE fragments + 1
        END
    WHERE singleton = 1;
END;

DROP TRIGGER IF EXISTS recording_fragment_totals_update;
CREATE TRIGGER recording_fragment_totals_update
AFTER UPDATE ON recording_fragments
BEGIN
    UPDATE recording_fragment_totals
    SET fragments = NULL,
        fragment_bytes = NULL,
        oldest_start_ms = NULL,
        newest_end_ms = NULL
    WHERE singleton = 1;
END;

DROP TRIGGER IF EXISTS recording_fragment_totals_delete;
CREATE TRIGGER recording_fragment_totals_delete
AFTER DELETE ON recording_fragments
BEGIN
    UPDATE recording_fragment_totals
    SET oldest_start_ms = CASE
            WHEN fragments IS NULL OR fragments <= 1 OR fragment_bytes IS NULL
                OR typeof(OLD.byte_len) != 'integer' OR OLD.byte_len < 0 OR fragment_bytes < OLD.byte_len
                OR typeof(OLD.start_ms) != 'integer'
                OR oldest_start_ms IS NULL
                OR OLD.start_ms <= oldest_start_ms
            THEN NULL
            ELSE oldest_start_ms
        END,
        newest_end_ms = CASE
            WHEN fragments IS NULL OR fragments <= 1 OR fragment_bytes IS NULL
                OR typeof(OLD.byte_len) != 'integer' OR OLD.byte_len < 0 OR fragment_bytes < OLD.byte_len
                OR typeof(OLD.start_ms) != 'integer' OR typeof(OLD.duration_ms) != 'integer'
                OR (OLD.duration_ms > 0 AND OLD.start_ms > 9223372036854775807 - OLD.duration_ms)
                OR (OLD.duration_ms < 0 AND OLD.start_ms < -9223372036854775808 - OLD.duration_ms)
                OR newest_end_ms IS NULL
                OR OLD.start_ms + OLD.duration_ms >= newest_end_ms
            THEN NULL
            ELSE newest_end_ms
        END,
        fragments = CASE
            WHEN fragments IS NULL OR fragments <= 0 OR fragment_bytes IS NULL
                OR typeof(OLD.byte_len) != 'integer' OR OLD.byte_len < 0 OR fragment_bytes < OLD.byte_len
            THEN NULL
            WHEN fragments = 1 THEN CASE WHEN fragment_bytes = OLD.byte_len THEN 0 ELSE NULL END
            ELSE fragments - 1
        END,
        fragment_bytes = CASE
            WHEN fragments IS NULL OR fragments <= 0 OR fragment_bytes IS NULL
                OR typeof(OLD.byte_len) != 'integer' OR OLD.byte_len < 0 OR fragment_bytes < OLD.byte_len
            THEN NULL
            WHEN fragments = 1 THEN CASE WHEN fragment_bytes = OLD.byte_len THEN 0 ELSE NULL END
            ELSE fragment_bytes - OLD.byte_len
        END
    WHERE singleton = 1;
END;
";

async fn seed_fragment_totals_if_missing(connection: &turso::Connection) -> anyhow::Result<()> {
    let row = query_optional_row_cached(connection, FRAGMENT_STATS_FAST_SQL, ()).await?;
    let needs_seed = row
        .and_then(|row| parse_fast_fragment_stats(&row).ok().flatten())
        .is_none();
    if !needs_seed {
        return Ok(());
    }
    let has_fragments =
        query_optional_row_cached(connection, "SELECT 1 FROM recording_fragments LIMIT 1", ())
            .await?
            .is_some();
    if has_fragments {
        // ponytail: Defer non-empty totals recovery until a reader queries stats so startup stays constant-time.
        connection
            .execute(
                "INSERT OR IGNORE INTO recording_fragment_totals (
                     singleton, fragments, fragment_bytes, oldest_start_ms, newest_end_ms
                 ) VALUES (1, NULL, NULL, NULL, NULL)",
                (),
            )
            .await?;
    } else {
        store_fragment_totals(
            connection,
            &read_cache::FragmentCatalogStats {
                fragments: 0,
                fragment_bytes: 0,
                oldest_recording_at_ms: None,
                newest_recording_at_ms: None,
            },
        )
        .await?;
    }
    Ok(())
}

async fn initialize_fragment_totals(connection: &turso::Connection) -> anyhow::Result<()> {
    let manage_tx = connection.is_autocommit()?;
    if manage_tx {
        connection.execute_batch("BEGIN IMMEDIATE").await?;
    }
    let result = async {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS recording_fragment_totals (
                     singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                     fragments INTEGER CHECK(fragments IS NULL OR (typeof(fragments) = 'integer' AND fragments >= 0)),
                     fragment_bytes INTEGER CHECK(fragment_bytes IS NULL OR (typeof(fragment_bytes) = 'integer' AND fragment_bytes >= 0)),
                     oldest_start_ms INTEGER,
                     newest_end_ms INTEGER
                 );",
            )
            .await?;
        seed_fragment_totals_if_missing(connection).await?;
        connection
            .execute_batch(FRAGMENT_TOTALS_TRIGGERS_SQL)
            .await?;
        anyhow::Ok(())
    }
    .await;
    if manage_tx {
        match result {
            Ok(()) => connection.execute_batch("COMMIT").await?,
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                return Err(error);
            }
        }
    } else {
        result?;
    }
    Ok(())
}

fn parse_fast_fragment_stats(
    row: &turso::Row,
) -> anyhow::Result<Option<read_cache::FragmentCatalogStats>> {
    let Some(fragments_raw) = row.get::<Option<i64>>(0)? else {
        return Ok(None);
    };
    let Some(bytes_raw) = row.get::<Option<i64>>(1)? else {
        return Ok(None);
    };
    let oldest = row.get::<Option<i64>>(2)?;
    let newest = row.get::<Option<i64>>(3)?;
    let fragments = to_u64(fragments_raw, "fragment count")?;
    let fragment_bytes = to_u64(bytes_raw, "fragment bytes")?;
    if fragments > 0 && (oldest.is_none() || newest.is_none()) {
        return Ok(None);
    }
    Ok(Some(read_cache::FragmentCatalogStats {
        fragments,
        fragment_bytes,
        oldest_recording_at_ms: oldest,
        newest_recording_at_ms: newest,
    }))
}

async fn store_fragment_totals(
    connection: &turso::Connection,
    stats: &read_cache::FragmentCatalogStats,
) -> anyhow::Result<()> {
    connection
        .execute(
            "INSERT INTO recording_fragment_totals (
                 singleton, fragments, fragment_bytes, oldest_start_ms, newest_end_ms
             ) VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(singleton) DO UPDATE SET
                 fragments = excluded.fragments,
                 fragment_bytes = excluded.fragment_bytes,
                 oldest_start_ms = excluded.oldest_start_ms,
                 newest_end_ms = excluded.newest_end_ms",
            turso::params![
                to_i64(stats.fragments, "fragment count")?,
                to_i64(stats.fragment_bytes, "fragment bytes")?,
                stats.oldest_recording_at_ms,
                stats.newest_recording_at_ms,
            ],
        )
        .await?;
    Ok(())
}

async fn compute_fragment_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::FragmentCatalogStats> {
    let row = query_optional_row_cached(connection, FRAGMENT_STATS_AGGREGATE_SQL, ())
        .await?
        .ok_or_else(|| anyhow::anyhow!("fragment statistics query returned no row"))?;
    Ok(read_cache::FragmentCatalogStats {
        fragments: to_u64(row.get(0)?, "fragment count")?,
        fragment_bytes: to_u64(row.get(1)?, "fragment bytes")?,
        oldest_recording_at_ms: row.get(2)?,
        newest_recording_at_ms: row.get(3)?,
    })
}

async fn resolve_exact_covered_oldest_start_ms(
    connection: &turso::Connection,
) -> anyhow::Result<Option<i64>> {
    let Some(covered_row) = query_optional_row_cached(
        connection,
        "SELECT recording_id, start_ms
         FROM recording_coverage_ranges INDEXED BY recording_coverage_ranges_time
         ORDER BY start_ms
         LIMIT 1",
        (),
    )
    .await?
    else {
        return Ok(None);
    };
    let recording_id = covered_row.get::<String>(0)?;
    let range_start_ms = covered_row.get::<i64>(1)?;
    let Some(frag_row) = query_optional_row_cached(
        connection,
        "SELECT MIN(start_ms)
         FROM recording_fragments INDEXED BY recording_fragments_recording_time
         WHERE recording_id = ?1",
        turso::params![recording_id],
    )
    .await?
    else {
        return Ok(None);
    };
    match frag_row.get::<Option<i64>>(0)? {
        Some(actual_min) if actual_min == range_start_ms => Ok(Some(range_start_ms)),
        _ => Ok(None),
    }
}

async fn resolve_exact_oldest_fragment_start_ms(
    connection: &turso::Connection,
    total_fragments: u64,
    total_fragment_bytes: u64,
) -> anyhow::Result<Option<i64>> {
    if query_optional_row_cached(
        connection,
        "SELECT 1
         FROM recording_files AS r INDEXED BY recording_files_cleanup
         JOIN recording_coverage_files AS c ON c.recording_id = r.id
         WHERE r.finalized = 0
         LIMIT 1",
        (),
    )
    .await?
    .is_some()
    {
        return Ok(None);
    }
    let Some(active_row) = query_optional_row_cached(
        connection,
        "SELECT COUNT(*), COALESCE(SUM(f.byte_len), 0), MIN(f.start_ms)
         FROM recording_files AS r INDEXED BY recording_files_cleanup
         JOIN recording_fragments AS f INDEXED BY recording_fragments_recording_time
           ON f.recording_id = r.id
         WHERE r.finalized = 0",
        (),
    )
    .await?
    else {
        return Ok(None);
    };
    let active_count = to_u64(active_row.get(0)?, "active fragment count")?;
    let active_bytes = to_u64(active_row.get(1)?, "active fragment bytes")?;
    let active_min = active_row.get::<Option<i64>>(2)?;
    if active_count > 0 && active_min.is_none() {
        return Ok(None);
    }
    let Some(covered_row) = query_optional_row_cached(
        connection,
        "SELECT COALESCE(SUM(fragment_count), 0), COALESCE(SUM(fragment_bytes), 0)
         FROM recording_coverage_files",
        (),
    )
    .await?
    else {
        return Ok(None);
    };
    let covered_count = to_u64(covered_row.get(0)?, "covered fragment count")?;
    let covered_bytes = to_u64(covered_row.get(1)?, "covered fragment bytes")?;
    if active_count.checked_add(covered_count) != Some(total_fragments)
        || active_bytes.checked_add(covered_bytes) != Some(total_fragment_bytes)
    {
        return Ok(None);
    }
    let covered_min = if covered_count > 0 {
        let Some(min_start) = resolve_exact_covered_oldest_start_ms(connection).await? else {
            return Ok(None);
        };
        Some(min_start)
    } else {
        None
    };
    Ok(match (covered_min, active_min) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

async fn resolve_fragment_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::FragmentCatalogStats> {
    if let Ok(Some(row)) = query_optional_row_cached(connection, FRAGMENT_STATS_FAST_SQL, ()).await
    {
        let fragments = row
            .get::<Option<i64>>(0)?
            .map(|value| to_u64(value, "fragment count"))
            .transpose()?;
        let fragment_bytes = row
            .get::<Option<i64>>(1)?
            .map(|value| to_u64(value, "fragment bytes"))
            .transpose()?;
        let oldest = row.get::<Option<i64>>(2)?;
        let newest = row.get::<Option<i64>>(3)?;
        if let (Some(fragments), Some(fragment_bytes), None, Some(newest)) =
            (fragments, fragment_bytes, oldest, newest)
            && fragments > 0
            && let Some(min_start) =
                resolve_exact_oldest_fragment_start_ms(connection, fragments, fragment_bytes)
                    .await?
        {
            return Ok(read_cache::FragmentCatalogStats {
                fragments,
                fragment_bytes,
                oldest_recording_at_ms: Some(min_start),
                newest_recording_at_ms: Some(newest),
            });
        }
    }
    compute_fragment_catalog_stats(connection).await
}

async fn query_fragment_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::FragmentCatalogStats> {
    if let Ok(Some(row)) = query_optional_row_cached(connection, FRAGMENT_STATS_FAST_SQL, ()).await
        && let Some(stats) = parse_fast_fragment_stats(&row)?
    {
        return Ok(stats);
    }
    if connection.is_autocommit()? && connection.execute_batch("BEGIN IMMEDIATE").await.is_ok() {
        let heal = async {
            if let Ok(Some(row)) =
                query_optional_row_cached(connection, FRAGMENT_STATS_FAST_SQL, ()).await
                && let Some(existing) = parse_fast_fragment_stats(&row)?
            {
                return Ok(existing);
            }
            let stats = resolve_fragment_catalog_stats(connection).await?;
            let _ = store_fragment_totals(connection, &stats).await;
            anyhow::Ok(stats)
        }
        .await;
        match heal {
            Ok(resolved) => {
                if connection.execute_batch("COMMIT").await.is_err() {
                    let _ = connection.execute_batch("ROLLBACK").await;
                }
                return Ok(resolved);
            }
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                return Err(error);
            }
        }
    }
    resolve_fragment_catalog_stats(connection).await
}

async fn seed_file_totals_if_missing(connection: &turso::Connection) -> anyhow::Result<()> {
    let row = query_optional_row_cached(connection, FILE_CATALOG_STATS_FAST_SQL, ()).await?;
    let needs_seed = row
        .and_then(|row| parse_fast_file_stats(&row).ok().flatten())
        .is_none();
    if !needs_seed {
        return Ok(());
    }
    let has_files =
        query_optional_row_cached(connection, "SELECT 1 FROM recording_files LIMIT 1", ())
            .await?
            .is_some();
    if has_files {
        // ponytail: Defer non-empty file totals recovery until a stats query runs so startup
        // stays constant-time.
        connection
            .execute(
                "INSERT OR IGNORE INTO recording_file_totals (
                     singleton, recording_files, finalized_files, active_files, protected_files, recording_bytes
                 ) VALUES (1, NULL, NULL, NULL, NULL, NULL)",
                (),
            )
            .await?;
    } else {
        store_file_totals(
            connection,
            &read_cache::FileCatalogStats {
                recording_files: 0,
                finalized_files: 0,
                active_files: 0,
                protected_files: 0,
                recording_bytes: 0,
            },
        )
        .await?;
    }
    Ok(())
}

async fn initialize_file_totals(connection: &turso::Connection) -> anyhow::Result<()> {
    let manage_tx = connection.is_autocommit()?;
    if manage_tx {
        connection.execute_batch("BEGIN IMMEDIATE").await?;
    }
    let result = async {
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS recording_file_totals (
                     singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                     recording_files INTEGER CHECK(recording_files IS NULL OR (typeof(recording_files) = 'integer' AND recording_files >= 0)),
                     finalized_files INTEGER CHECK(finalized_files IS NULL OR (typeof(finalized_files) = 'integer' AND finalized_files >= 0)),
                     active_files INTEGER CHECK(active_files IS NULL OR (typeof(active_files) = 'integer' AND active_files >= 0)),
                     protected_files INTEGER CHECK(protected_files IS NULL OR (typeof(protected_files) = 'integer' AND protected_files >= 0)),
                     recording_bytes INTEGER CHECK(recording_bytes IS NULL OR (typeof(recording_bytes) = 'integer' AND recording_bytes >= 0))
                 );",
            )
            .await?;
        seed_file_totals_if_missing(connection).await?;
        connection.execute_batch(FILE_TOTALS_TRIGGERS_SQL).await?;
        anyhow::Ok(())
    }
    .await;
    if manage_tx {
        match result {
            Ok(()) => connection.execute_batch("COMMIT").await?,
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                return Err(error);
            }
        }
    } else {
        result?;
    }
    Ok(())
}

fn parse_fast_file_stats(row: &turso::Row) -> anyhow::Result<Option<read_cache::FileCatalogStats>> {
    let (
        Some(recording_files),
        Some(finalized_files),
        Some(active_files),
        Some(protected_files),
        Some(recording_bytes),
    ) = (
        row.get::<Option<i64>>(0)?,
        row.get::<Option<i64>>(1)?,
        row.get::<Option<i64>>(2)?,
        row.get::<Option<i64>>(3)?,
        row.get::<Option<i64>>(4)?,
    )
    else {
        return Ok(None);
    };
    Ok(Some(read_cache::FileCatalogStats {
        recording_files: to_u64(recording_files, "recording file count")?,
        finalized_files: to_u64(finalized_files, "finalized recording count")?,
        active_files: to_u64(active_files, "active recording count")?,
        protected_files: to_u64(protected_files, "protected recording count")?,
        recording_bytes: to_u64(recording_bytes, "recording bytes")?,
    }))
}

async fn store_file_totals(
    connection: &turso::Connection,
    stats: &read_cache::FileCatalogStats,
) -> anyhow::Result<()> {
    connection
        .execute(
            "INSERT INTO recording_file_totals (
                 singleton, recording_files, finalized_files, active_files, protected_files, recording_bytes
             ) VALUES (1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(singleton) DO UPDATE SET
                 recording_files = excluded.recording_files,
                 finalized_files = excluded.finalized_files,
                 active_files = excluded.active_files,
                 protected_files = excluded.protected_files,
                 recording_bytes = excluded.recording_bytes",
            turso::params![
                to_i64(stats.recording_files, "recording file count")?,
                to_i64(stats.finalized_files, "finalized recording count")?,
                to_i64(stats.active_files, "active recording count")?,
                to_i64(stats.protected_files, "protected recording count")?,
                to_i64(stats.recording_bytes, "recording bytes")?,
            ],
        )
        .await?;
    Ok(())
}

async fn compute_file_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::FileCatalogStats> {
    let row = query_optional_row_cached(connection, FILE_CATALOG_STATS_SQL, ())
        .await?
        .ok_or_else(|| anyhow::anyhow!("file statistics query returned no row"))?;
    Ok(read_cache::FileCatalogStats {
        recording_files: to_u64(row.get(0)?, "recording file count")?,
        finalized_files: to_u64(row.get(1)?, "finalized recording count")?,
        active_files: to_u64(row.get(2)?, "active recording count")?,
        protected_files: to_u64(row.get(3)?, "protected recording count")?,
        recording_bytes: to_u64(row.get(4)?, "recording bytes")?,
    })
}

async fn query_file_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::FileCatalogStats> {
    if let Ok(Some(row)) =
        query_optional_row_cached(connection, FILE_CATALOG_STATS_FAST_SQL, ()).await
        && let Some(stats) = parse_fast_file_stats(&row)?
    {
        return Ok(stats);
    }
    if connection.is_autocommit()? && connection.execute_batch("BEGIN IMMEDIATE").await.is_ok() {
        let heal = async {
            if let Ok(Some(row)) =
                query_optional_row_cached(connection, FILE_CATALOG_STATS_FAST_SQL, ()).await
                && let Some(existing) = parse_fast_file_stats(&row)?
            {
                return Ok(existing);
            }
            let stats = compute_file_catalog_stats(connection).await?;
            let _ = store_file_totals(connection, &stats).await;
            anyhow::Ok(stats)
        }
        .await;
        match heal {
            Ok(resolved) => {
                if connection.execute_batch("COMMIT").await.is_err() {
                    let _ = connection.execute_batch("ROLLBACK").await;
                }
                return Ok(resolved);
            }
            Err(error) => {
                let _ = connection.execute_batch("ROLLBACK").await;
                return Err(error);
            }
        }
    }
    compute_file_catalog_stats(connection).await
}

async fn query_event_catalog_stats(
    connection: &turso::Connection,
) -> anyhow::Result<read_cache::EventCatalogStats> {
    let row = query_optional_row_cached(connection, EVENT_CATALOG_STATS_SQL, ())
        .await?
        .ok_or_else(|| anyhow::anyhow!("event statistics query returned no row"))?;
    Ok(read_cache::EventCatalogStats {
        events: to_u64(row.get(0)?, "event count")?,
        open_events: to_u64(row.get(1)?, "open event count")?,
        event_thumbnails: to_u64(row.get(2)?, "event thumbnail count")?,
    })
}

async fn load_catalog_stats(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
) -> anyhow::Result<CatalogStats> {
    let files = if let Some(cached) = cache.cached_file_stats() {
        cached
    } else {
        let generation = cache.file_stats_generation();
        let loaded = query_file_catalog_stats(connection).await?;
        cache.store_file_stats(generation, loaded.clone());
        loaded
    };
    let fragments = if let Some(cached) = cache.cached_fragment_stats() {
        cached
    } else {
        let generation = cache.fragment_stats_generation();
        let loaded = query_fragment_catalog_stats(connection).await?;
        cache.store_fragment_stats(generation, loaded.clone());
        loaded
    };
    let events = if let Some(cached) = cache.cached_event_stats() {
        cached
    } else {
        let generation = cache.event_stats_generation();
        let loaded = query_event_catalog_stats(connection).await?;
        cache.store_event_stats(generation, loaded.clone());
        loaded
    };
    Ok(read_cache::assemble_catalog_stats(
        &files, &fragments, &events,
    ))
}

#[cfg(test)]
async fn catalog_stats(connection: &turso::Connection) -> anyhow::Result<CatalogStats> {
    let files = query_file_catalog_stats(connection).await?;
    let fragments = query_fragment_catalog_stats(connection).await?;
    let events = query_event_catalog_stats(connection).await?;
    Ok(read_cache::assemble_catalog_stats(
        &files, &fragments, &events,
    ))
}

fn event_from_row(row: &turso::Row, protocol_metadata: bool) -> anyhow::Result<TimelineEvent> {
    let source = row.get::<String>(3)?;
    let source = EventSource::parse(&source)
        .ok_or_else(|| anyhow::anyhow!("unknown event source '{source}'"))?;
    let bbox_json = row.get::<Option<String>>(8)?;
    let bbox = bbox_json.as_deref().map(serde_json::from_str).transpose()?;
    let attachments_json = row.get::<String>(13)?;
    let attachments: Vec<EventAttachment> = serde_json::from_str(&attachments_json)?;
    let (text, payload, object, related_objects, scene) = if protocol_metadata {
        let payload_json = row.get::<Option<String>>(18)?;
        let object_json = row.get::<Option<String>>(19)?;
        let related_objects_json = row.get::<Option<String>>(20)?;
        let scene_json = row.get::<Option<String>>(21)?;
        (
            row.get(17)?,
            payload_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            object_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            related_objects_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default(),
            scene_json
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
        )
    } else {
        (None, None, None, Vec::new(), None)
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
        object,
        related_objects,
        scene,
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
    fn zero_duration_closed_events_match_point_range_queries() {
        let root = test_dir("turso-zero-duration-events");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let mut instant_event = test_event("instant-1", 2_500);
        instant_event.camera_id = "front-door".to_owned();
        instant_event.end_time_ms = Some(2_500);
        handle.insert_event(instant_event).unwrap();

        let range_hits = handle.events_in_range("front-door", 2_500, 2_501).unwrap();
        assert_eq!(range_hits.len(), 1);
        assert_eq!(range_hits[0].id, "instant-1");
        assert!(
            handle
                .events_in_range("front-door", 2_501, 2_502)
                .unwrap()
                .is_empty()
        );
        assert!(
            handle
                .events_in_range("front-door", 2_499, 2_500)
                .unwrap()
                .is_empty()
        );

        let metadata_hits = handle
            .search_event_metadata(EventMetadataQuery::new("main", 2_500, 2_501))
            .unwrap();
        assert_eq!(metadata_hits.hits.len(), 1);
        assert_eq!(metadata_hits.hits[0].event_id, "instant-1");
        assert!(
            handle
                .search_event_metadata(EventMetadataQuery::new("main", 2_501, 2_502))
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(
            handle
                .search_event_metadata(EventMetadataQuery::new("main", 2_499, 2_500))
                .unwrap()
                .hits
                .is_empty()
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
                object: None,
                related_objects: Vec::new(),
                scene: None,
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
        let now_ms = retention::now_ms().unwrap();
        for (id, finalized, started_at_ms) in [
            ("protected", true, now_ms - 10_000),
            ("active", false, now_ms),
        ] {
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
            object: None,
            related_objects: Vec::new(),
            scene: None,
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

            let mut insert_rf = conn
                .prepare(
                    "INSERT INTO recording_files(id,stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,finalized_at_ms,file_bytes)
                     VALUES (?1,'s1',?2,?3,?4,0,100,1,?3,1000)",
                )
                .await
                .unwrap();
            let mut insert_alloc = conn
                .prepare(
                    "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state)
                     VALUES (?1,'recording',?2,'v1',1,?3,?4,1000,1000,'published')",
                )
                .await
                .unwrap();
            let mut insert_cov = conn
                .prepare(
                    "INSERT INTO recording_coverage_files(recording_id,stream_id,fragment_count,fragment_bytes,coverage_ms,committed_at_ms)
                     VALUES (?1,'s1',1,1000,900,1)",
                )
                .await
                .unwrap();
            for i in 0..2_000_i64 {
                let id = format!("rec-{i:05}");
                let op = format!("op-{i:05}");
                let rel = format!("f{i:05}.mp4");
                let p = format!("/tmp/v1/{rel}");
                let start = i * 1000;
                let end = start + 900;
                insert_rf
                    .execute(turso::params![id.as_str(), start, end, p.as_str()])
                    .await
                    .unwrap();
                insert_alloc
                    .execute(turso::params![
                        op.as_str(),
                        id.as_str(),
                        rel.as_str(),
                        p.as_str()
                    ])
                    .await
                    .unwrap();
                insert_cov
                    .execute(turso::params![id.as_str()])
                    .await
                    .unwrap();
            }
            drop((insert_rf, insert_alloc, insert_cov));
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
            reopen_elapsed < std::time::Duration::from_secs(10),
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
                query_elapsed < std::time::Duration::from_secs(10),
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
                &format!(
                    "EXPLAIN QUERY PLAN {}",
                    locations::archives::PENDING_MOVES_AFTER_SQL
                ),
            )
            .await;
            assert!(
                !pending_move_plans.iter().any(|detail| {
                    (detail.contains("SCAN ") && !detail.contains("SCAN (subquery-"))
                        || detail.contains("(kind=?)")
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

    async fn pragma_i64(connection: &turso::Connection, pragma: &str) -> i64 {
        let mut rows = connection.query(pragma, ()).await.unwrap();
        let value = rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap();
        while rows.next().await.unwrap().is_some() {}
        value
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
            let loc_reader = connect_location_reader(&database).unwrap();
            assert_eq!(
                pragma_i64(&writer, "PRAGMA cache_size").await,
                -i64::from(WRITER_CACHE_SIZE_KIB.get())
            );
            assert_eq!(
                pragma_i64(&reader, "PRAGMA cache_size").await,
                -i64::from(READER_CACHE_SIZE_KIB.get())
            );
            assert_eq!(
                pragma_i64(&loc_reader, "PRAGMA cache_size").await,
                -i64::from(LOCATION_READER_CACHE_SIZE_KIB.get())
            );
            assert_eq!(pragma_i64(&loc_reader, "PRAGMA temp_store").await, 2);
            assert_eq!(pragma_i64(&loc_reader, "PRAGMA query_only").await, 1);
            assert!(
                loc_reader
                    .execute_batch("CREATE TABLE query_only_probe(id INTEGER)")
                    .await
                    .is_err()
            );
            drop((writer, reader, loc_reader));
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
        Allocation, Capacity, Kind, Object, Publication, Reply, Request,
    };
    use std::time::Instant;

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
                        && !target.contains("recording_fragment_totals")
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
                if detail.contains("SCAN ") && !detail.contains("SCAN (subquery-")
                    || detail.contains("(kind=?)")
                {
                    scans.push(format!("{label}: {detail}"));
                }
            }
            scans
        })
    }

    #[test]
    fn audit_real_catalog_explain_plans() {
        let root = tests::test_dir("turso-explain-audit");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        let dml_cases = [
            ("reserve", locations::RESERVE_ALLOCATION_SQL),
            ("upsert_recording", UPSERT_RECORDING_SQL),
            ("grow_allocation", locations::GROW_ALLOCATION_SQL),
            (
                "materialize_allocation",
                locations::MATERIALIZE_ALLOCATION_SQL,
            ),
            ("insert_fragment", INSERT_FRAGMENT_SQL),
            ("insert_keyframe", INSERT_KEYFRAME_SQL),
            ("finalize_recording", locations::FINALIZE_RECORDING_SQL),
            ("publish_allocation", locations::PUBLISH_ALLOCATION_SQL),
            (
                "cancel_allocation",
                "UPDATE storage_volume_allocations SET state = 'cancelled' WHERE operation = ?1",
            ),
            (
                "delete_recording",
                "DELETE FROM recording_files WHERE id = ?1",
            ),
        ];
        for (label, sql) in dml_cases {
            let (ops, findings) = inspect_explain_statement(&conn, label, sql);
            assert!(ops > 0, "expected non-empty bytecode for DML `{label}`");
            assert!(
                findings.is_empty(),
                "unexpected Rewind cursor scan in DML `{label}`: {findings:?}"
            );
        }
        let workflow_media_paths_sql = workflow::media_paths_batch_sql(2);
        let search_snapshot_sql = "SELECT 1 FROM recording_events AS e
            WHERE e.search_revision > ?1 AND e.rowid <= ?2
              AND e.start_time_ms >= ?3 AND e.start_time_ms < ?4
              AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?5
              AND e.start_time_ms <= ?6
            LIMIT 1";
        let events_in_range_sql = "SELECT id, camera_id, stream, source, kind, start_time_ms,
                end_time_ms, confidence, bbox_json, zone, thumbnail_filename,
                revision, bbox_attachment_id, attachments_json,
                canonical_attachment_id, icon_key, rejected_icon_key,
                text, payload_json
            FROM recording_events
            WHERE camera_id = ?1
              AND start_time_ms >= ?4
              AND start_time_ms < ?3
              AND CASE WHEN end_time_ms > start_time_ms THEN end_time_ms ELSE start_time_ms + 1 END > ?2
            ORDER BY start_time_ms, id";
        let event_metadata_page1_sql = format!(
            "SELECT {EVENT_SEARCH_COLUMNS} FROM recording_events AS e
             WHERE (e.stream IS NULL OR e.stream = ?1)
               AND e.start_time_ms >= ?5 AND e.start_time_ms < ?2
               AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?3
               AND e.rowid <= ?4
             ORDER BY e.start_time_ms DESC, e.id LIMIT ?6"
        );
        let event_metadata_cursor_sql = format!(
            "SELECT {EVENT_SEARCH_COLUMNS} FROM recording_events AS e
             WHERE (e.stream IS NULL OR e.stream = ?1)
               AND e.start_time_ms >= ?5 AND e.start_time_ms < ?2
               AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?3
               AND e.rowid <= ?4
               AND e.start_time_ms <= ?6
               AND (e.start_time_ms < ?7 OR (e.start_time_ms = ?8 AND e.id > ?9))
             ORDER BY e.start_time_ms DESC, e.id LIMIT ?10"
        );
        let workflow_counts_sql = format!(
            "SELECT COUNT(*) {}",
            workflow::counts_from_clause(
                "FROM recording_events AS e
                 WHERE (e.stream IS NULL OR e.stream = ?1)
                   AND e.start_time_ms >= ?5 AND e.start_time_ms < ?2
                   AND CASE WHEN e.end_time_ms > e.start_time_ms THEN e.end_time_ms ELSE e.start_time_ms + 1 END > ?3
                   AND e.rowid <= ?4",
                6,
            )
        );
        let query_cases: [(&str, &str); 23] = [
            ("reconcile_events", RECONCILE_EVENTS_SQL),
            (
                "reconcile_keyframes_for_event",
                RECONCILE_KEYFRAMES_FOR_EVENT_SQL,
            ),
            (
                "reconcile_keyframes_lookahead",
                RECONCILE_KEYFRAMES_LOOKAHEAD_SQL,
            ),
            ("resolve_scrub_keyframe", RESOLVE_SCRUB_KEYFRAME_SQL),
            ("workflow_hydrate_media_paths", &workflow_media_paths_sql),
            ("events_in_range", events_in_range_sql),
            ("search_snapshot_current", search_snapshot_sql),
            ("event_metadata_page1", &event_metadata_page1_sql),
            ("event_metadata_cursor", &event_metadata_cursor_sql),
            ("workflow_counts_flat", &workflow_counts_sql),
            (
                "pending_moves_first",
                locations::archives::PENDING_MOVES_FIRST_SQL,
            ),
            (
                "pending_moves_after",
                locations::archives::PENDING_MOVES_AFTER_SQL,
            ),
            ("usage", locations::USAGE_SQL),
            ("unowned_bytes", locations::recordings::READ_UNOWNED_SQL),
            ("fragment_stats_fast", FRAGMENT_STATS_FAST_SQL),
            (
                "media_fragments_range_recordings",
                MEDIA_FRAGMENTS_RANGE_RECORDINGS_SQL,
            ),
            (
                "media_fragments_range_fragments",
                MEDIA_FRAGMENTS_RANGE_FRAGMENTS_SQL,
            ),
            ("lookup", locations::LOOKUP_SQL),
            ("file_stats_fast", FILE_CATALOG_STATS_FAST_SQL),
            (
                "legacy_unfinalized_backfill",
                LEGACY_UNFINALIZED_BACKFILL_SQL,
            ),
            (
                "legacy_incomplete_metadata_backfill",
                LEGACY_INCOMPLETE_METADATA_BACKFILL_SQL,
            ),
            ("legacy_keyframe_backfill", LEGACY_KEYFRAME_BACKFILL_SQL),
            ("count_retention_held_recordings", COUNT_RETENTION_HELD_SQL),
        ];
        for (label, sql) in query_cases {
            let scans = inspect_explain_query_plan(&conn, label, sql);
            let (ops, _) = inspect_explain_statement(&conn, label, sql);
            assert!(ops > 0, "expected non-empty bytecode for query `{label}`");
            if matches!(
                label,
                "reconcile_events"
                    | "reconcile_keyframes_for_event"
                    | "reconcile_keyframes_lookahead"
                    | "resolve_scrub_keyframe"
                    | "workflow_hydrate_media_paths"
                    | "events_in_range"
                    | "search_snapshot_current"
                    | "event_metadata_page1"
                    | "event_metadata_cursor"
                    | "workflow_counts_flat"
                    | "pending_moves_first"
                    | "pending_moves_after"
                    | "unowned_bytes"
                    | "fragment_stats_fast"
                    | "media_fragments_range_recordings"
                    | "media_fragments_range_fragments"
                    | "lookup"
                    | "file_stats_fast"
                    | "legacy_unfinalized_backfill"
                    | "legacy_incomplete_metadata_backfill"
                    | "legacy_keyframe_backfill"
                    | "count_retention_held_recordings"
            ) {
                assert!(
                    scans.is_empty(),
                    "unexpected table scan in query `{label}`: {scans:?}"
                );
            }
        }
    }

    #[test]
    fn event_backwards_search_is_indexed_and_stable_under_live_updates() {
        let root = tests::test_dir("turso-backwards-event-search");
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();

        // Seed 500 historical recordings so any accidental recording_files scan stands out.
        let mut recordings = Vec::with_capacity(500);
        for index in 0..500 {
            let started = 1_700_000_000_000 + i64::from(index) * 60_000;
            recordings.push(CatalogRecording {
                id: format!("rec-hist-{index:04}"),
                stream_id: "192.0.2.142/main".to_owned(),
                source_id: Some("192.0.2.142".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: started,
                ended_at_ms: Some(started + 30_000),
                path: root
                    .join(format!("hist-{index:04}.mp4"))
                    .to_string_lossy()
                    .into_owned(),
                init_offset: 0,
                init_len: 128,
                finalized: true,
            });
        }
        handle.upsert_recordings(recordings).unwrap();

        // Populate 1,500 events across 14 days (oldest at t0, newest at t0 + 14d).
        let t0 = 1_700_000_000_000_i64;
        let span_14d = 14 * 86_400_000_i64;
        let mut events = Vec::with_capacity(1_500);
        for index in 0..1_500 {
            let ts = t0 + (index * span_14d) / 1_500;
            let mut event = tests::test_event(&format!("backwards-{index:04}"), ts);
            event.camera_id = if index % 5 == 0 {
                "192.0.2.142".to_owned()
            } else {
                format!("cam-{}", index % 4)
            };
            event.kind = if index % 3 == 0 {
                "person".to_owned()
            } else {
                "motion".to_owned()
            };
            event.text = if index % 5 == 0 {
                Some(format!("FTP upload: Argus_01_{index:04}.mp4"))
            } else {
                Some("Motion alert".to_owned())
            };
            if index == 1_499 {
                event.end_time_ms = None;
            }
            events.push(event);
        }
        handle.insert_events(events).unwrap();

        let mut query = EventMetadataQuery::new("main", t0, t0 + span_14d + 10_000);
        query.page_size = 18;
        query.workflow = Some(workflow::Query::new("local-admin"));

        let p1_start = std::time::Instant::now();
        let p1 = handle.search_event_metadata(query.clone()).unwrap();
        let p1_elapsed = p1_start.elapsed();
        assert_eq!(p1.hits.len(), 18);
        let p1_token = p1.next_page_token.clone().unwrap();

        // Advance to page 2, then close the newest live event (t > page 2 cursor) and verify page 3 STILL succeeds.
        query.page_token = Some(p1_token);
        let p2 = handle.search_event_metadata(query.clone()).unwrap();
        assert_eq!(p2.hits.len(), 18);
        assert!(p2.hits[0].start_time_ms < p1.hits.last().unwrap().start_time_ms);

        let closed = handle
            .close_native_events(&[("backwards-1499".to_owned(), t0 + span_14d + 5_000)])
            .unwrap();
        assert!(closed[0].is_some());

        let p3_start = std::time::Instant::now();
        query.page_token = p2.next_page_token;
        let p3 = handle.search_event_metadata(query).unwrap();
        let p3_elapsed = p3_start.elapsed();
        assert_eq!(p3.hits.len(), 18);

        // Tokenized text search across all 14 days must match "ftp" and "mp4" directly.
        let mut ftp_query = EventMetadataQuery::new("main", t0, t0 + span_14d + 10_000);
        ftp_query.page_size = 18;
        ftp_query.text = Some("ftp".to_owned());
        ftp_query.workflow = Some(workflow::Query::new("local-admin"));
        let ftp_start = std::time::Instant::now();
        let ftp_page = handle.search_event_metadata(ftp_query).unwrap();
        let ftp_elapsed = ftp_start.elapsed();
        assert_eq!(ftp_page.hits.len(), 18);
        assert_eq!(ftp_page.workflow_counts.as_ref().unwrap().total, 300);

        println!(
            "backwards_14d_benchmark p1_ms={:.2} p3_ms={:.2} ftp_ms={:.2}",
            p1_elapsed.as_secs_f64() * 1_000.0,
            p3_elapsed.as_secs_f64() * 1_000.0,
            ftp_elapsed.as_secs_f64() * 1_000.0
        );
        assert!(
            p1_elapsed.as_millis() < 250
                && p3_elapsed.as_millis() < 250
                && ftp_elapsed.as_millis() < 250,
            "14-day backwards search exceeded 250ms budget: p1={p1_elapsed:?} p3={p3_elapsed:?} ftp={ftp_elapsed:?}"
        );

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
        let root = tests::test_dir("turso-read-only-routing");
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
            panic!("expected Lookup via location reader to see Finalize commit immediately");
        };
        assert_eq!(loc.bytes, 1024);
        let Reply::Usage(usage) = handle.volume_location(Request::Usage).unwrap() else {
            panic!("expected usage reply");
        };
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].allocated_bytes, 1024);

        // Pre-inserting a recording before reserving its allocation sets unowned total to NULL,
        // exercising LegacyRecordingBytes fallback from location_read_tx back to tx.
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
    }

    async fn insert_reconcile_test_event(
        conn: &turso::Connection,
        id: &str,
        stream: Option<&str>,
        start_time_ms: i64,
    ) {
        conn.execute(
            "INSERT INTO recording_events(id,camera_id,stream,source,kind,start_time_ms,end_time_ms,payload_json)
             VALUES (?1,'cam-1',?2,'motion','person',?3,?3,'{}')",
            turso::params![id, stream, start_time_ms],
        )
        .await
        .unwrap();
    }

    async fn read_event_links(conn: &turso::Connection) -> BTreeMap<String, i64> {
        let mut rows = conn
            .query(
                "SELECT event_id, fragment_sequence FROM recording_event_keyframes WHERE stream_id = 'main'",
                (),
            )
            .await
            .unwrap();
        let mut links = BTreeMap::new();
        while let Some(row) = rows.next().await.unwrap() {
            links.insert(row.get(0).unwrap(), row.get(1).unwrap());
        }
        links
    }

    fn fragment_item(
        sequence: u64,
        start_ms: i64,
        duration_ms: u64,
    ) -> (CatalogFragment, CatalogKeyframe) {
        (
            CatalogFragment {
                recording_id: "rec-1".into(),
                sequence,
                start_ms,
                duration_ms,
                byte_offset: sequence * 100,
                byte_len: 100,
                random_access: true,
            },
            CatalogKeyframe {
                recording_id: "rec-1".into(),
                fragment_sequence: sequence,
                byte_offset: sequence * 100,
                byte_len: 64,
            },
        )
    }

    #[test]
    fn reconcile_events_batch_handles_overlaps_gaps_streams_and_zero_duration() {
        let root = tests::test_dir("reconcile-events-batch-rules");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,path,init_offset,init_len,finalized)
                 VALUES ('rec-1','cam-1/main','cam-1','main',1000,'/rec-1.mp4',0,100,0)",
                (),
            )
            .await
            .unwrap();
            insert_reconcile_test_event(&conn, "e-first", Some("main"), 1_500).await;
            insert_reconcile_test_event(&conn, "e-overlap", None, 2_500).await;
            insert_reconcile_test_event(&conn, "e-gap", Some("main"), 4_500).await;
            insert_reconcile_test_event(&conn, "e-other", Some("sub"), 5_200).await;
            insert_reconcile_test_event(&conn, "e-zero", Some("main"), 7_000).await;
            insert_fragments_with_keyframes(
                &conn,
                vec![
                    fragment_item(1, 1_000, 2_000),
                    fragment_item(2, 2_000, 2_000),
                    fragment_item(3, 5_000, 1_000),
                    fragment_item(4, 7_000, 0),
                ],
            )
            .await
            .unwrap();
            let links = read_event_links(&conn).await;
            assert_eq!(
                links,
                BTreeMap::from([("e-first".to_owned(), 1), ("e-overlap".to_owned(), 2)])
            );
        });
    }

    #[test]
    fn reconcile_events_batch_falls_back_on_wide_span_and_many_windows() {
        let root = tests::test_dir("reconcile-events-batch-fallback");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            insert_reconcile_test_event(&conn, "e-start", Some("main"), 1_500).await;
            insert_reconcile_test_event(&conn, "e-gap", Some("main"), 500_000).await;
            insert_reconcile_test_event(&conn, "e-far", Some("main"), 1_000_500).await;
            reconcile_events_batch(
                &conn,
                "cam-1",
                "main",
                "rec-1",
                &[(1, 1_000, 2_000), (2, 1_000_000, 1_001_000)],
            )
            .await
            .unwrap();
            let many: Vec<(u64, i64, i64)> = (0..=u64::try_from(MAX_RECONCILE_BATCH_WINDOWS)
                .unwrap())
                .map(|i| {
                    let start = 2_000_000 + i64::try_from(i).unwrap() * 1_000;
                    (10 + i, start, start + 500)
                })
                .collect();
            insert_reconcile_test_event(&conn, "e-many", Some("main"), 2_064_250).await;
            reconcile_events_batch(&conn, "cam-1", "main", "rec-1", &many)
                .await
                .unwrap();
            insert_reconcile_test_event(&conn, "e-neg", Some("main"), -75).await;
            insert_reconcile_test_event(&conn, "e-max", Some("main"), i64::MAX - 10).await;
            reconcile_events_batch(
                &conn,
                "cam-1",
                "main",
                "rec-1",
                &[(80, -100, -50), (81, i64::MAX - 50, i64::MAX)],
            )
            .await
            .unwrap();
            let links = read_event_links(&conn).await;
            assert_eq!(
                links,
                BTreeMap::from([
                    ("e-far".to_owned(), 2),
                    ("e-many".to_owned(), 74),
                    ("e-max".to_owned(), 81),
                    ("e-neg".to_owned(), 80),
                    ("e-start".to_owned(), 1),
                ])
            );
        });
    }

    #[test]
    fn event_and_non_finalized_mutations_preserve_fragment_stats_cache() {
        let root = tests::test_dir("preserve-fragment-stats-cache");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        handle
            .upsert_recording(CatalogRecording {
                id: "rec-1".into(),
                stream_id: "cam/main".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 1_000,
                ended_at_ms: None,
                path: root.join("r1.mp4").to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "rec-1".into(),
                    sequence: 0,
                    start_ms: 1_000,
                    duration_ms: 1_000,
                    byte_offset: 8,
                    byte_len: 500,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "rec-1".into(),
                    fragment_sequence: 0,
                    byte_offset: 8,
                    byte_len: 100,
                },
            )
            .unwrap();

        let initial = handle.stats().unwrap();
        assert_eq!(initial.fragments, 1);
        assert!(handle.read_cache.cached_fragment_stats().is_some());

        let mut event = tests::test_event("evt-1", 1_200);
        event.end_time_ms = None;
        handle.insert_event(event).unwrap();
        handle.close_event("evt-1", 1_900).unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-2".into(),
                stream_id: "cam/sub".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("sub".into()),
                started_at_ms: 2_000,
                ended_at_ms: None,
                path: root.join("r2.mp4").to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();

        assert!(
            handle.read_cache.cached_fragment_stats().is_some(),
            "event and non-finalized file writes must not invalidate fragment stats"
        );
        let updated = handle.stats().unwrap();
        assert_eq!(updated.recording_files, 2);
        assert_eq!(updated.events, 1);
        assert_eq!(updated.fragments, 1);
    }

    #[test]
    fn recording_fragment_totals_triggers_track_inserts_deletes_and_empty_state() {
        let root = tests::test_dir("fragment-totals-triggers");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        for (id, started_at_ms, duration_ms, byte_len) in [
            ("rec-oldest", 1_000_i64, 500_u64, 100_u64),
            ("rec-middle", 2_000_i64, 500_u64, 250_u64),
            ("rec-newest", 5_000_i64, 700_u64, 400_u64),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: id.into(),
                    stream_id: "cam/main".into(),
                    source_id: Some("cam".into()),
                    logical_stream_id: Some("main".into()),
                    started_at_ms,
                    ended_at_ms: Some(started_at_ms + i64::try_from(duration_ms).unwrap()),
                    path: root
                        .join(format!("{id}.mp4"))
                        .to_string_lossy()
                        .into_owned(),
                    init_offset: 0,
                    init_len: 8,
                    finalized: false,
                })
                .unwrap();
            handle
                .insert_fragment_with_keyframe(
                    CatalogFragment {
                        recording_id: id.into(),
                        sequence: 0,
                        start_ms: started_at_ms,
                        duration_ms,
                        byte_offset: 8,
                        byte_len,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: id.into(),
                        fragment_sequence: 0,
                        byte_offset: 8,
                        byte_len: 50,
                    },
                )
                .unwrap();
        }

        let stats = handle.stats().unwrap();
        assert_eq!(stats.fragments, 3);
        assert_eq!(stats.fragment_bytes, 750);
        assert_eq!(stats.oldest_recording_at_ms, Some(1_000));
        assert_eq!(stats.newest_recording_at_ms, Some(5_700));

        // Middle deletion stays O(1) without invalidating bounds.
        handle.delete_recording("rec-middle").unwrap();
        let after_middle = handle.stats().unwrap();
        assert_eq!(after_middle.fragments, 2);
        assert_eq!(after_middle.fragment_bytes, 500);
        assert_eq!(after_middle.oldest_recording_at_ms, Some(1_000));
        assert_eq!(after_middle.newest_recording_at_ms, Some(5_700));

        // Oldest deletion invalidates and heals to the new minimum start timestamp.
        handle.delete_recording("rec-oldest").unwrap();
        let after_oldest = handle.stats().unwrap();
        assert_eq!(after_oldest.fragments, 1);
        assert_eq!(after_oldest.fragment_bytes, 400);
        assert_eq!(after_oldest.oldest_recording_at_ms, Some(5_000));
        assert_eq!(after_oldest.newest_recording_at_ms, Some(5_700));

        // Deleting the last remaining fragment resets to empty (0, 0, None, None).
        handle.delete_recording("rec-newest").unwrap();
        let empty = handle.stats().unwrap();
        assert_eq!(empty.fragments, 0);
        assert_eq!(empty.fragment_bytes, 0);
        assert_eq!(empty.oldest_recording_at_ms, None);
        assert_eq!(empty.newest_recording_at_ms, None);
    }

    fn seed_test_recording_with_fragments(
        handle: &RecordingCatalogHandle,
        root: &Path,
        id: &str,
        started_at_ms: i64,
        fragments: &[(u64, i64, u64, u64, bool)],
        finalize: bool,
    ) {
        let media_path = root.join(format!("{id}.mp4"));
        std::fs::write(&media_path, [0_u8; 64]).unwrap();
        let ended_at_ms = fragments
            .iter()
            .map(|&(_, s, d, _, _)| s + i64::try_from(d).unwrap())
            .max()
            .unwrap_or(started_at_ms);
        handle
            .upsert_recording(CatalogRecording {
                id: id.into(),
                stream_id: "cam/main".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms,
                ended_at_ms: Some(ended_at_ms),
                path: media_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        for &(sequence, start_ms, duration_ms, byte_len, random_access) in fragments {
            handle
                .insert_fragment_with_keyframe(
                    CatalogFragment {
                        recording_id: id.into(),
                        sequence,
                        start_ms,
                        duration_ms,
                        byte_offset: 8,
                        byte_len,
                        random_access,
                    },
                    CatalogKeyframe {
                        recording_id: id.into(),
                        fragment_sequence: sequence,
                        byte_offset: 8,
                        byte_len: 50,
                    },
                )
                .unwrap();
        }
        if finalize {
            handle.update_recording_path(id, &media_path, true).unwrap();
        }
    }

    #[test]
    fn oldest_deletion_preserves_fragment_counts_and_heals_via_coverage_ranges() {
        let root = tests::test_dir("fragment-totals-oldest-heal");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        for (id, start, bytes) in [
            ("rec-oldest", 1_000_i64, 100_u64),
            ("rec-second", 2_000_i64, 250_u64),
            ("rec-newest", 5_000_i64, 400_u64),
        ] {
            seed_test_recording_with_fragments(
                &handle,
                &root,
                id,
                start,
                &[(
                    0,
                    start,
                    if id == "rec-newest" { 700 } else { 500 },
                    bytes,
                    true,
                )],
                true,
            );
        }
        handle.delete_recording("rec-oldest").unwrap();
        catalog.shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            let mut rows = conn.query(FRAGMENT_STATS_FAST_SQL, ()).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            assert_eq!(row.get::<Option<i64>>(0).unwrap(), Some(2));
            assert_eq!(row.get::<Option<i64>>(1).unwrap(), Some(650));
            assert_eq!(row.get::<Option<i64>>(2).unwrap(), None);
            assert_eq!(row.get::<Option<i64>>(3).unwrap(), Some(5_700));
        });
        drop(conn);
        drop(lease);

        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let healed = reopened.handle().stats().unwrap();
        assert_eq!(healed.fragments, 2);
        assert_eq!(healed.fragment_bytes, 650);
        assert_eq!(healed.oldest_recording_at_ms, Some(2_000));
        assert_eq!(healed.newest_recording_at_ms, Some(5_700));
    }

    #[test]
    fn oldest_deletion_heals_correctly_with_empty_early_finalized_recording() {
        let root = tests::test_dir("fragment-totals-empty-early");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        seed_test_recording_with_fragments(&handle, &root, "rec-empty-early", 500, &[], true);
        seed_test_recording_with_fragments(
            &handle,
            &root,
            "rec-oldest",
            1_000,
            &[(0, 1_000, 500, 100, true)],
            true,
        );
        seed_test_recording_with_fragments(
            &handle,
            &root,
            "rec-second",
            2_000,
            &[(0, 2_000, 500, 250, true)],
            true,
        );
        handle.delete_recording("rec-oldest").unwrap();
        catalog.shutdown();

        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let healed = reopened.handle().stats().unwrap();
        assert_eq!(healed.fragments, 1);
        assert_eq!(healed.fragment_bytes, 250);
        assert_eq!(healed.oldest_recording_at_ms, Some(2_000));
        assert_eq!(healed.newest_recording_at_ms, Some(2_500));
    }

    #[test]
    fn oldest_deletion_heals_correctly_with_leading_non_playable_fragment() {
        let root = tests::test_dir("fragment-totals-non-playable-lead");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        seed_test_recording_with_fragments(
            &handle,
            &root,
            "rec-oldest",
            500,
            &[(0, 500, 500, 50, true)],
            true,
        );
        seed_test_recording_with_fragments(
            &handle,
            &root,
            "rec-A",
            1_000,
            &[(0, 1_000, 500, 100, false), (1, 2_000, 500, 120, true)],
            true,
        );
        seed_test_recording_with_fragments(
            &handle,
            &root,
            "rec-B",
            1_500,
            &[(0, 1_500, 500, 200, true)],
            true,
        );
        handle.delete_recording("rec-oldest").unwrap();
        catalog.shutdown();

        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let healed = reopened.handle().stats().unwrap();
        assert_eq!(healed.fragments, 3);
        assert_eq!(healed.fragment_bytes, 420);
        assert_eq!(healed.oldest_recording_at_ms, Some(1_000));
        assert_eq!(healed.newest_recording_at_ms, Some(2_500));
    }

    #[test]
    fn oldest_deletion_heals_correctly_with_uncovered_finalized_recording() {
        let root = tests::test_dir("fragment-totals-uncovered-finalized");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
                 VALUES
                   ('rec-old','cam-1/main','cam-1','main',500,1000,'/old.mp4',0,100,1),
                   ('rec-uncovered','cam-1/main','cam-1','main',1200,2000,'/uncovered.mp4',0,100,1),
                   ('rec-covered','cam-1/main','cam-1','main',3000,4000,'/covered.mp4',0,100,1)",
                (),
            )
            .await
            .unwrap();
            for (id, start_ms, duration_ms, byte_len) in [
                ("rec-old", 500_i64, 500_u64, 50_u64),
                ("rec-uncovered", 1_200, 800, 111),
                ("rec-covered", 3_000, 1_000, 222),
            ] {
                insert_fragments_with_keyframes(
                    &conn,
                    vec![(
                        CatalogFragment {
                            recording_id: id.into(),
                            sequence: 0,
                            start_ms,
                            duration_ms,
                            byte_offset: 100,
                            byte_len,
                            random_access: true,
                        },
                        CatalogKeyframe {
                            recording_id: id.into(),
                            fragment_sequence: 0,
                            byte_offset: 100,
                            byte_len: 64,
                        },
                    )],
                )
                .await
                .unwrap();
            }
            rebuild_recording_coverage(&conn, "rec-covered")
                .await
                .unwrap();
            conn.execute(
                "DELETE FROM recording_fragments WHERE recording_id = 'rec-old'",
                (),
            )
            .await
            .unwrap();
            let stats = query_fragment_catalog_stats(&conn).await.unwrap();
            assert_eq!(stats.fragments, 2);
            assert_eq!(stats.fragment_bytes, 333);
            assert_eq!(stats.oldest_recording_at_ms, Some(1_200));
            assert_eq!(stats.newest_recording_at_ms, Some(4_000));
        });
    }

    #[test]
    fn reconcile_keyframes_for_event_lookahead_links_following_clip() {
        let root = tests::test_dir("reconcile-keyframes-lookahead");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
                 VALUES ('rec-1','cam-1/main','cam-1','main',20000,30000,'/rec-1.mp4',0,100,1)",
                (),
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![
                    fragment_item(1, 20_000, 5_000),
                    fragment_item(2, 25_000, 5_000),
                ],
            )
            .await
            .unwrap();

            insert_reconcile_test_event(&conn, "e-2s-before", None, 18_000).await;
            insert_reconcile_test_event(&conn, "e-11s-before", None, 9_000).await;
            insert_reconcile_test_event(&conn, "e-inside", None, 26_000).await;
            insert_reconcile_test_event(&conn, "e-after", None, 31_000).await;

            for (id, ts) in [
                ("e-2s-before", 18_000),
                ("e-11s-before", 9_000),
                ("e-inside", 26_000),
                ("e-after", 31_000),
            ] {
                reconcile_keyframes_for_event(&conn, id, "cam-1", None, ts)
                    .await
                    .unwrap();
            }

            let links = read_event_links(&conn).await;
            assert_eq!(
                links,
                BTreeMap::from([("e-2s-before".to_owned(), 1), ("e-inside".to_owned(), 2)])
            );
        });
    }

    #[test]
    fn event_thumbnail_filenames_includes_ingest_and_isapi_attachments() {
        let root = tests::test_dir("event-thumbnail-filenames-ingest");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        let mut event = tests::test_event("evt-ingest-1", 10_000);
        event.source = EventSource::Camera;
        event.thumbnail_filename = Some("evt-ingest-1.jpg".to_owned());
        event.attachments = vec![
            EventAttachment {
                id: "isapi-0".to_owned(),
                attachment_type: "image".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(128),
                ordinal: 0,
                timestamp_ms: Some(10_000),
                text: None,
            },
            EventAttachment {
                id: "ingest-1".to_owned(),
                attachment_type: "image".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(256),
                ordinal: 1,
                timestamp_ms: Some(10_500),
                text: None,
            },
            EventAttachment {
                id: "other-2".to_owned(),
                attachment_type: "image".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(64),
                ordinal: 2,
                timestamp_ms: Some(11_000),
                text: None,
            },
        ];
        handle.insert_event(event).unwrap();

        let filenames = handle.event_thumbnail_filenames().unwrap();
        assert_eq!(
            filenames,
            vec![
                "evt-ingest-1--ingest-1.jpg".to_owned(),
                "evt-ingest-1--isapi-0.jpg".to_owned(),
                "evt-ingest-1.jpg".to_owned(),
            ]
        );

        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn event_search_invalidates_page_2_on_workflow_counts_and_cross_cursor_start_time_move() {
        let root = tests::test_dir("search-global-mutation-revision");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        for i in 0..4_i64 {
            let mut event = tests::test_event(&format!("evt-{i}"), 10_000 + i * 1_000);
            event.camera_id = "cam-1".to_owned();
            event.end_time_ms = Some(10_500 + i * 1_000);
            handle.insert_event(event).unwrap();
        }

        let mut query = EventMetadataQuery::new("main", 0, 50_000);
        query.page_size = 2;
        query.workflow = Some(workflow::Query::new("alice"));

        let page1 = handle.search_event_metadata(query.clone()).unwrap();
        assert_eq!(page1.hits.len(), 2);
        assert_eq!(page1.workflow_counts.as_ref().unwrap().unreviewed, 4);
        let token1 = page1.next_page_token.unwrap();

        // Mutate review on an event on Page 1 (start_time_ms > cursor_start_time_ms).
        handle
            .mutate_event_reviews(
                "alice",
                vec![workflow::ReviewChange {
                    key: workflow::EventKey {
                        source_id: "cam-1".to_owned(),
                        event_id: "evt-3".to_owned(),
                    },
                    expected_revision: 0,
                    reviewed: true,
                    dismissed: false,
                }],
            )
            .unwrap();

        let mut page2_after_review = query.clone();
        page2_after_review.page_token = Some(token1);
        assert!(
            handle.search_event_metadata(page2_after_review).is_err(),
            "Page 2 must invalidate when workflow counts change above the cursor"
        );

        // Restart search on Page 1 and now move evt-0 across the Page 1/Page 2 cursor boundary.
        let fresh_p1 = handle.search_event_metadata(query.clone()).unwrap();
        let token_fresh = fresh_p1.next_page_token.unwrap();
        let mut moved = tests::test_event("evt-0", 40_000);
        moved.camera_id = "cam-1".to_owned();
        moved.end_time_ms = Some(40_500);
        moved.revision = 2;
        handle.insert_event(moved).unwrap();

        let mut page2_after_move = query;
        page2_after_move.page_token = Some(token_fresh);
        assert!(
            handle.search_event_metadata(page2_after_move).is_err(),
            "Page 2 must invalidate when an event's start_time_ms moves across the cursor"
        );

        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reconcile_keyframes_lookahead_links_all_unlinked_streams_skips_claims_and_backfills_first_fragment()
     {
        let root = tests::test_dir("reconcile-lookahead-full");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            // Ignore the claimed recording at 20_000. Link the unclaimed open main recording
            // (started_at_ms = 15_000, first fragment at 20_000) and the sub recording.
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
                 VALUES
                   ('rec-claimed','cam-1/main','cam-1','main',19000,25000,'/claimed.mp4',0,100,1),
                   ('rec-open-main','cam-1/main','cam-1','main',15000,NULL,'/open-main.mp4',0,100,0),
                   ('rec-sub','cam-1/sub','cam-1','sub',21000,26000,'/sub.mp4',0,100,1)",
                (),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO recording_maintenance_claims(job_id,ordinal,recording_id,token,path,file_identity,file_bytes,active)
                 VALUES ('job-1',0,'rec-claimed','tok-1','/claimed.mp4',X'01',100,1)",
                (),
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-claimed".into(),
                        sequence: 1,
                        start_ms: 19_000,
                        duration_ms: 5_000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-claimed".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();

            // Event inserted BEFORE rec-open-main / rec-sub fragments arrive.
            insert_reconcile_test_event(&conn, "e-before", None, 18_000).await;
            reconcile_keyframes_for_event(&conn, "e-before", "cam-1", None, 18_000)
                .await
                .unwrap();

            // First fragments arrive later -> bounded [start - 10_000, start) backfill links e-before.
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-open-main".into(),
                        sequence: 1,
                        start_ms: 20_000,
                        duration_ms: 5_000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-open-main".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-sub".into(),
                        sequence: 1,
                        start_ms: 21_000,
                        duration_ms: 5_000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-sub".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();

            // Second event inserted AFTER fragments exist links both unlinked streams via lookahead.
            insert_reconcile_test_event(&conn, "e-after-insert", None, 18_500).await;
            reconcile_keyframes_for_event(&conn, "e-after-insert", "cam-1", None, 18_500)
                .await
                .unwrap();

            let mut rows = conn
                .query(
                    "SELECT event_id, stream_id, recording_id, fragment_sequence
                     FROM recording_event_keyframes
                     ORDER BY event_id, stream_id",
                    (),
                )
                .await
                .unwrap();
            let mut linked = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                linked.push((
                    row.get::<String>(0).unwrap(),
                    row.get::<String>(1).unwrap(),
                    row.get::<String>(2).unwrap(),
                    row.get::<i64>(3).unwrap(),
                ));
            }
            assert_eq!(
                linked,
                vec![
                    (
                        "e-after-insert".into(),
                        "main".into(),
                        "rec-open-main".into(),
                        1
                    ),
                    ("e-after-insert".into(), "sub".into(), "rec-sub".into(), 1),
                    ("e-before".into(), "main".into(), "rec-open-main".into(), 1),
                    ("e-before".into(), "sub".into(), "rec-sub".into(), 1),
                ]
            );
        });
    }

    #[test]
    fn replace_terms_preserves_event_text_and_availability_handles_max_bounds() {
        let root = tests::test_dir("terms-and-availability-bounds");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        let mut event = tests::test_event("evt-txt", 1_000);
        event.text = Some("Front porch package".to_owned());
        handle.insert_event(event).unwrap();
        handle
            .replace_event_search_terms(
                "evt-txt",
                vec![EventSearchTerm {
                    field: crate::storage::EventSearchField::ObjectClass,
                    value: "package".to_owned(),
                }],
            )
            .unwrap();

        let mut query = EventTextSearchQuery::new("porch", "main", 0, 5_000);
        query.field = Some(crate::storage::EventSearchField::Text);
        let found = handle.search_event_text(query).unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].event_id, "evt-txt");

        // Ensure open recording availability with end_ms = i64::MAX does not overflow SQL.
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-open-max".into(),
                stream_id: "cam/main".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 86_400_000,
                ended_at_ms: None,
                path: root.join("open.mp4").to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        let ranges = handle
            .availability_ranges_in_range("cam/main", 0, i64::MAX, 86_400_000)
            .unwrap();
        assert_eq!(ranges, vec![(86_400_000, i64::MAX)]);

        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn event_search_invalidates_page_2_on_mid_pagination_deletion_and_end_shrink() {
        let root = tests::test_dir("search-delete-invalidate");
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        for i in 0..4_i64 {
            let mut event = tests::test_event(&format!("evt-del-{i}"), 10_000 + i * 1_000);
            event.camera_id = "cam-1".to_owned();
            event.end_time_ms = Some(15_000 + i * 1_000);
            handle.insert_event(event).unwrap();
        }

        let mut query = EventMetadataQuery::new("main", 0, 50_000);
        query.page_size = 2;
        let page1 = handle.search_event_metadata(query.clone()).unwrap();
        assert_eq!(page1.hits.len(), 2);
        let token1 = page1.next_page_token.unwrap();

        // Deleting an event mid-pagination must invalidate the cursor on Page 2.
        handle.delete_event("evt-del-0", "test deletion").unwrap();
        let mut page2_after_delete = query.clone();
        page2_after_delete.page_token = Some(token1);
        assert!(
            handle.search_event_metadata(page2_after_delete).is_err(),
            "Page 2 must invalidate when an event is deleted mid-pagination"
        );

        // Shrinking end_time_ms below the query window must also invalidate Page 2.
        let fresh_p1 = handle.search_event_metadata(query.clone()).unwrap();
        let token2 = fresh_p1.next_page_token.unwrap();
        let mut shrunk = tests::test_event("evt-del-1", 11_000);
        shrunk.camera_id = "cam-1".to_owned();
        shrunk.end_time_ms = Some(11_100);
        shrunk.revision = 2;
        handle.insert_event(shrunk).unwrap();

        let mut page2_after_shrink = query;
        page2_after_shrink.page_token = Some(token2);
        assert!(
            handle.search_event_metadata(page2_after_shrink).is_err(),
            "Page 2 must invalidate when end_time_ms shrinks"
        );

        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reconcile_lookahead_replaces_further_clip_preserves_exact_skips_claims_and_runs_on_repair() {
        let root = tests::test_dir("reconcile-lookahead-edge-cases");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
                 VALUES
                   ('rec-claimed-exact','cam-1/main','cam-1','main',15000,25000,'/claimed-exact.mp4',0,100,1),
                   ('rec-exact','cam-1/main','cam-1','main',5000,15000,'/exact.mp4',0,100,1),
                   ('rec-far','cam-1/main','cam-1','main',26000,35000,'/far.mp4',0,100,1),
                   ('rec-closer','cam-1/main','cam-1','main',21000,25000,'/closer.mp4',0,100,1)",
                (),
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO recording_maintenance_claims(job_id,ordinal,recording_id,token,path,file_identity,file_bytes,active)
                 VALUES ('job-1',0,'rec-claimed-exact','tok-1','/claimed-exact.mp4',X'01',100,1)",
                (),
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-claimed-exact".into(),
                        sequence: 1,
                        start_ms: 15_000,
                        duration_ms: 10_000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-claimed-exact".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-exact".into(),
                        sequence: 1,
                        start_ms: 5_000,
                        duration_ms: 10_000,
                        byte_offset: 100,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-exact".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();

            // rec-far has fragment 1 WITHOUT a keyframe and fragment 2 WITH a keyframe.
            insert_fragment(
                &conn,
                CatalogFragment {
                    recording_id: "rec-far".into(),
                    sequence: 1,
                    start_ms: 25_000,
                    duration_ms: 1_000,
                    byte_offset: 100,
                    byte_len: 100,
                    random_access: false,
                },
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-far".into(),
                        sequence: 2,
                        start_ms: 28_000,
                        duration_ms: 5_000,
                        byte_offset: 200,
                        byte_len: 100,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-far".into(),
                        fragment_sequence: 2,
                        byte_offset: 200,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();

            insert_reconcile_test_event(&conn, "e-exact", Some("main"), 12_000).await;
            insert_reconcile_test_event(&conn, "e-lookahead", Some("main"), 20_000).await;
            reconcile_keyframes_for_event(&conn, "e-exact", "cam-1", None, 12_000)
                .await
                .unwrap();
            reconcile_keyframes_for_event(&conn, "e-lookahead", "cam-1", None, 20_000)
                .await
                .unwrap();

            // Insert rec-closer fragment & keyframe without batch lookahead, then invoke repair path.
            insert_fragment(
                &conn,
                CatalogFragment {
                    recording_id: "rec-closer".into(),
                    sequence: 1,
                    start_ms: 21_000,
                    duration_ms: 4_000,
                    byte_offset: 100,
                    byte_len: 100,
                    random_access: true,
                },
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO recording_keyframes(recording_id, fragment_sequence, byte_offset, byte_len)
                 VALUES ('rec-closer', 1, 100, 64)",
                (),
            )
            .await
            .unwrap();
            reconcile_events_for_fragment(&conn, "rec-closer", 1)
                .await
                .unwrap();

            // Re-running lookahead on rec-far must NOT downgrade rec-closer back to rec-far.
            reconcile_events_for_fragment(&conn, "rec-far", 2)
                .await
                .unwrap();

            let mut rows = conn
                .query(
                    "SELECT event_id, recording_id, fragment_sequence
                     FROM recording_event_keyframes
                     ORDER BY event_id",
                    (),
                )
                .await
                .unwrap();
            let mut linked = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                linked.push((
                    row.get::<String>(0).unwrap(),
                    row.get::<String>(1).unwrap(),
                    row.get::<i64>(2).unwrap(),
                ));
            }
            assert_eq!(
                linked,
                vec![
                    ("e-exact".into(), "rec-exact".into(), 1),
                    ("e-lookahead".into(), "rec-closer".into(), 1),
                ]
            );
        });
    }

    #[test]
    fn query_fragment_catalog_stats_heals_inside_transaction_after_oldest_deletion() {
        let root = tests::test_dir("fragment-stats-heal-tx");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized)
                 VALUES
                   ('rec-old','cam-1/main','cam-1','main',1000,2000,'/old.mp4',0,100,1),
                   ('rec-new','cam-1/main','cam-1','main',3000,4000,'/new.mp4',0,100,1)",
                (),
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-old".into(),
                        sequence: 1,
                        start_ms: 1_000,
                        duration_ms: 1_000,
                        byte_offset: 100,
                        byte_len: 111,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-old".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();
            insert_fragments_with_keyframes(
                &conn,
                vec![(
                    CatalogFragment {
                        recording_id: "rec-new".into(),
                        sequence: 1,
                        start_ms: 3_000,
                        duration_ms: 1_000,
                        byte_offset: 100,
                        byte_len: 222,
                        random_access: true,
                    },
                    CatalogKeyframe {
                        recording_id: "rec-new".into(),
                        fragment_sequence: 1,
                        byte_offset: 100,
                        byte_len: 64,
                    },
                )],
            )
            .await
            .unwrap();
            conn.execute(
                "DELETE FROM recording_fragments WHERE recording_id = 'rec-old'",
                (),
            )
            .await
            .unwrap();

            let stats = query_fragment_catalog_stats(&conn).await.unwrap();
            assert_eq!(stats.fragments, 1);
            assert_eq!(stats.fragment_bytes, 222);
            assert_eq!(stats.oldest_recording_at_ms, Some(3_000));
            assert_eq!(stats.newest_recording_at_ms, Some(4_000));

            // Subsequent fast-path read matches healed totals.
            let fast = query_fragment_catalog_stats(&conn).await.unwrap();
            assert_eq!(fast, stats);
        });
    }

    fn assert_catalog_stats_match_exact(
        db_path: &std::path::Path,
        reported: &CatalogStats,
        label: &str,
    ) {
        let mut lease = authority::Lease::acquire(db_path).unwrap();
        let conn = lease.connect().unwrap();
        let exact = pollster::block_on(compute_file_catalog_stats(&conn)).unwrap();
        assert_eq!(reported.recording_files, exact.recording_files, "{label}");
        assert_eq!(reported.finalized_files, exact.finalized_files, "{label}");
        assert_eq!(reported.active_files, exact.active_files, "{label}");
        assert_eq!(reported.protected_files, exact.protected_files, "{label}");
        assert_eq!(reported.recording_bytes, exact.recording_bytes, "{label}");
    }

    fn make_test_file_recording(
        id: &str,
        path: &std::path::Path,
        started: i64,
        finalized: bool,
    ) -> CatalogRecording {
        CatalogRecording {
            id: id.to_owned(),
            stream_id: "cam-1/main".to_owned(),
            source_id: Some("cam-1".to_owned()),
            logical_stream_id: Some("main".to_owned()),
            started_at_ms: started,
            ended_at_ms: finalized.then_some(started + 5_000),
            path: path.to_string_lossy().into_owned(),
            init_offset: 0,
            init_len: 16,
            finalized,
        }
    }

    #[test]
    fn file_totals_triggers_match_exact_sql_across_lifecycle_and_hardlinks() {
        let root = tests::test_dir("turso-file-totals-parity");
        let db_path = root.join("catalog.db");
        let (file_a, file_b, file_c) = (root.join("a.mp4"), root.join("b.mp4"), root.join("c.mp4"));
        std::fs::write(&file_a, vec![0; 120]).unwrap();
        std::fs::hard_link(&file_a, &file_b).unwrap();
        std::fs::write(&file_c, vec![0; 80]).unwrap();

        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        let empty = handle.stats().unwrap();
        handle
            .upsert_recording(make_test_file_recording("rec-a", &file_a, 1_000, false))
            .unwrap();
        let active = handle.stats().unwrap();
        handle
            .update_recording_path("rec-a", &file_a, true)
            .unwrap();
        let finalized = handle.stats().unwrap();
        handle
            .upsert_recording(make_test_file_recording("rec-b", &file_b, 6_000, false))
            .unwrap();
        handle
            .update_recording_path("rec-b", &file_b, true)
            .unwrap();
        let hardlinked = handle.stats().unwrap();
        handle
            .upsert_recording(make_test_file_recording("rec-c", &file_c, 11_000, false))
            .unwrap();
        handle
            .update_recording_path("rec-c", &file_c, true)
            .unwrap();
        handle.set_recording_protected("rec-a", true).unwrap();
        let unshared = handle.stats().unwrap();
        drop(handle);
        catalog.shutdown();

        assert_eq!(
            (
                empty.recording_files,
                empty.finalized_files,
                empty.active_files,
                empty.recording_bytes
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(
            (
                active.recording_files,
                active.finalized_files,
                active.active_files,
                active.recording_bytes
            ),
            (1, 0, 1, 0)
        );
        assert_eq!(
            (
                finalized.recording_files,
                finalized.finalized_files,
                finalized.active_files,
                finalized.recording_bytes
            ),
            (1, 1, 0, 120)
        );
        assert_eq!(
            (
                hardlinked.recording_files,
                hardlinked.finalized_files,
                hardlinked.active_files,
                hardlinked.recording_bytes
            ),
            (2, 2, 0, 120)
        );
        assert_catalog_stats_match_exact(&db_path, &unshared, "unshared after hardlink");

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            conn.execute(
                "UPDATE recording_files SET protected = 1 WHERE id = 'rec-a'",
                (),
            )
            .await
            .unwrap();
            conn.execute("DELETE FROM recording_files WHERE id = 'rec-c'", ())
                .await
                .unwrap();
            let after_del = query_file_catalog_stats(&conn).await.unwrap();
            assert_eq!(after_del, compute_file_catalog_stats(&conn).await.unwrap());
            conn.execute(
                "UPDATE recording_file_totals
                 SET recording_files = NULL, finalized_files = NULL, active_files = NULL,
                     protected_files = NULL, recording_bytes = NULL
                 WHERE singleton = 1",
                (),
            )
            .await
            .unwrap();
        });
        drop((conn, lease));

        let reopened = RecordingCatalog::open(&db_path).unwrap();
        let handle = reopened.handle();
        let healed = handle.stats().unwrap();
        assert_eq!(
            (
                healed.recording_files,
                healed.finalized_files,
                healed.active_files,
                healed.protected_files,
                healed.recording_bytes
            ),
            (2, 2, 0, 1, 120)
        );
        drop(handle);
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    async fn seed_live_shape_catalog(conn: &turso::Connection) {
        conn.execute_batch("BEGIN IMMEDIATE").await.unwrap();
        conn.execute(
            "INSERT INTO storage_volume_bindings (id, generation, root, filesystem, root_identity, writable, draining, limit_bytes, minimum_free_bytes)
             VALUES ('vol-1', 1, '/vol-1', 'ntfs', 'fs-1', 1, 0, 1000000000000, 0)",
            (),
        ).await.unwrap();
        let mut ins_rec = conn.prepare(
            "INSERT INTO recording_files (id, stream_id, source_id, logical_stream_id, started_at_ms, ended_at_ms, path, init_offset, init_len, finalized, finalized_at_ms, file_bytes, file_identity)
             VALUES (?1, 'cam-1/main', 'cam-1', 'main', ?2, ?3, ?4, 0, 1024, ?5, ?3, 1048576, ?6)",
        ).await.unwrap();
        let mut ins_alloc = conn.prepare(
            "INSERT INTO storage_volume_allocations (operation, kind, object_id, volume_id, generation, relative_key, destination_path, bytes, intent_bytes, state, materialized_bytes, file_identity)
             VALUES (?1, 'recording', ?2, 'vol-1', 1, ?3, ?4, 1048576, 1048576, ?5, 1048576, ?6)",
        ).await.unwrap();
        let mut ins_move = conn.prepare(
            "INSERT INTO storage_volume_moves (id, kind, object_id, source_operation, destination_operation, source_revision, phase, receipt_acknowledged)
             VALUES (?1, 'recording', ?2, ?3, ?3, 1, ?4, 1)",
        ).await.unwrap();
        for i in 0..5_000_i64 {
            let (rec_id, op_id) = (format!("rec-{i:06}"), format!("op-{i:06}"));
            let (finalized, state, phase) = if i < 4_000 {
                (1_i64, "published", "complete")
            } else {
                (0_i64, "reserved", "copied")
            };
            ins_rec
                .execute(turso::params![
                    rec_id.clone(),
                    i * 60_000,
                    (i + 1) * 60_000,
                    format!("/vol-1/{rec_id}.mp4"),
                    finalized,
                    format!("id-{i}")
                ])
                .await
                .unwrap();
            ins_alloc
                .execute(turso::params![
                    op_id.clone(),
                    rec_id.clone(),
                    format!("{rec_id}.mp4"),
                    format!("/vol-1/{rec_id}.mp4"),
                    state,
                    format!("id-{i}")
                ])
                .await
                .unwrap();
            if i < 4_000 {
                ins_move
                    .execute(turso::params![format!("mv-{i:06}"), rec_id, op_id, phase])
                    .await
                    .unwrap();
            }
        }
        drop((ins_rec, ins_alloc, ins_move));
        let mut ins_ev = conn.prepare("INSERT INTO recording_events (id, camera_id, stream, source, kind, start_time_ms, end_time_ms, thumbnail_filename) VALUES (?1, 'cam-1', 'main', 'camera', 'motion', ?2, ?3, ?4)").await.unwrap();
        let mut ins_img_alloc = conn.prepare("INSERT INTO storage_volume_allocations (operation, kind, object_id, volume_id, generation, relative_key, destination_path, bytes, intent_bytes, state, materialized_bytes, file_identity) VALUES (?1, 'thumbnail', ?2, 'vol-1', 1, ?3, ?4, 4096, 4096, 'published', 4096, ?5)").await.unwrap();
        let mut ins_img = conn.prepare("INSERT INTO storage_event_images (event_id, attachment_id, event_revision, object_id, operation, intent, active) VALUES (?1, 'thumbnail', 1, ?2, ?3, ?4, 1)").await.unwrap();
        for i in 0..1_000_i64 {
            let (ev_id, obj_id, op_id) = (
                format!("ev-{i:06}"),
                format!("img-{i:06}"),
                format!("imgop-{i:06}"),
            );
            ins_ev
                .execute(turso::params![
                    ev_id.clone(),
                    i * 10_000,
                    i * 10_000 + 5_000,
                    format!("{ev_id}.jpg")
                ])
                .await
                .unwrap();
            ins_img_alloc
                .execute(turso::params![
                    op_id.clone(),
                    obj_id.clone(),
                    format!("{obj_id}.jpg"),
                    format!("/vol-1/{obj_id}.jpg"),
                    format!("imgid-{i}")
                ])
                .await
                .unwrap();
            ins_img
                .execute(turso::params![ev_id, obj_id, op_id, vec![1_u8; 32]])
                .await
                .unwrap();
        }
        drop((ins_ev, ins_img_alloc, ins_img));
        conn.execute_batch("COMMIT").await.unwrap();
    }

    #[test]
    #[ignore = "performance benchmark; run explicitly"]
    fn pending_moves_and_file_stats_live_shape_benchmark() {
        let root = tests::test_dir("qa-perf-live-shape");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            seed_live_shape_catalog(&conn).await;
            configure_connection(&conn, LOCATION_READER_CACHE_SIZE_KIB)
                .await
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            for (name, req) in [
                (
                    "PendingMoves(None)",
                    locations::Request::PendingMoves(locations::moves::Page {
                        after: None,
                        limit: 64,
                        include_terminal: false,
                    }),
                ),
                (
                    "PendingMoves(op-004500)",
                    locations::Request::PendingMoves(locations::moves::Page {
                        after: Some("op-004500".into()),
                        limit: 64,
                        include_terminal: false,
                    }),
                ),
                (
                    "RecordingRecovery::Load(op-004500)",
                    locations::Request::RecordingRecovery(
                        locations::recording_recovery::Action::Load("op-004500".into()),
                    ),
                ),
            ] {
                let mut times = Vec::new();
                for _ in 0..5 {
                    let t0 = std::time::Instant::now();
                    let _ = locations::execute_read_only(&conn, req.clone(), deadline).await;
                    times.push(t0.elapsed().as_secs_f64() * 1000.0);
                }
                println!("TIMING {name}: {times:.2?}");
            }

            let cache = CatalogReadCache::default();
            for i in 0..5 {
                cache.invalidate_file_stats();
                let t0 = std::time::Instant::now();
                let _ = load_catalog_stats(&conn, &cache).await.unwrap();
                println!(
                    "TIMING load_catalog_stats (cold file_stats #{i}): {:.2} ms",
                    t0.elapsed().as_secs_f64() * 1000.0
                );
            }
        });
        drop(conn);
        drop(lease);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_recordings_without_keyframes_uses_indexed_arms_and_skips_complete_rows() {
        let root = tests::test_dir("qa2-perf-legacy-backfill-indexed");
        let complete_path = root.join("complete.mp4");
        let missing_kf_path = root.join("missing-kf.mp4");
        let unfinalized_path = root.join("unfinalized.mp4.active");
        std::fs::write(&complete_path, [1, 2, 3, 4]).unwrap();
        std::fs::write(&missing_kf_path, [1, 2, 3, 4]).unwrap();
        std::fs::write(&unfinalized_path, [1, 2, 3, 4]).unwrap();
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        for (id, started, finalized, path) in [
            ("complete", 1_000, true, &complete_path),
            ("missing-kf", 2_000, true, &missing_kf_path),
            ("unfinalized", 3_000, false, &unfinalized_path),
        ] {
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: "front/main".to_owned(),
                    source_id: Some("front".to_owned()),
                    logical_stream_id: Some("main".to_owned()),
                    started_at_ms: started,
                    ended_at_ms: Some(started + 1_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 4,
                    finalized,
                })
                .unwrap();
        }
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "complete".to_owned(),
                    sequence: 1,
                    start_ms: 1_000,
                    duration_ms: 1_000,
                    byte_offset: 4,
                    byte_len: 8,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "complete".to_owned(),
                    fragment_sequence: 1,
                    byte_offset: 4,
                    byte_len: 8,
                },
            )
            .unwrap();
        handle
            .update_recording_path("complete", &complete_path, true)
            .unwrap();
        handle
            .insert_fragment(CatalogFragment {
                recording_id: "missing-kf".to_owned(),
                sequence: 1,
                start_ms: 2_000,
                duration_ms: 1_000,
                byte_offset: 4,
                byte_len: 8,
                random_access: true,
            })
            .unwrap();
        drop(handle);
        catalog.shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            for (label, sql) in [
                (
                    "legacy_unfinalized_backfill",
                    LEGACY_UNFINALIZED_BACKFILL_SQL,
                ),
                (
                    "legacy_incomplete_metadata_backfill",
                    LEGACY_INCOMPLETE_METADATA_BACKFILL_SQL,
                ),
                ("legacy_keyframe_backfill", LEGACY_KEYFRAME_BACKFILL_SQL),
            ] {
                let scans = inspect_explain_query_plan(&conn, label, sql);
                assert!(scans.is_empty(), "unexpected scan in {label}: {scans:?}");
            }
            let legacy = legacy_recordings_without_keyframes(&conn).await.unwrap();
            let ids = legacy
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>();
            assert_eq!(ids, vec!["missing-kf", "unfinalized"]);
            assert!(legacy[0].needs_keyframe_backfill);
            assert!(!legacy[1].finalized);
        });
        drop(conn);
        drop(lease);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "performance benchmark; run explicitly"]
    fn legacy_recordings_startup_scan_benchmark() {
        let root = tests::test_dir("qa2-perf-startup-scan");
        let db_path = root.join("catalog.db");
        RecordingCatalog::open(&db_path).unwrap().shutdown();

        let mut lease = authority::Lease::acquire(&db_path).unwrap();
        let conn = lease.connect().unwrap();
        pollster::block_on(async {
            configure_connection(&conn, WRITER_CACHE_SIZE_KIB)
                .await
                .unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").await.unwrap();
            conn.execute(
                "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
                 VALUES('v1',1,'/tmp/v1','ntfs','fs1',1,0)",
                (),
            )
            .await
            .unwrap();

            let mut ins_rf = conn
                .prepare("INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,finalized_at_ms,file_bytes,file_identity) VALUES (?1,'s1/main','s1','main',?2,?3,?4,0,100,1,?3,1000,?5)")
                .await
                .unwrap();
            let mut ins_frag = conn
                .prepare("INSERT INTO recording_fragments(recording_id,sequence,start_ms,duration_ms,byte_offset,byte_len,random_access) VALUES (?1,1,?2,1000,100,900,1)")
                .await
                .unwrap();
            let mut ins_kf = conn
                .prepare("INSERT INTO recording_keyframes(recording_id,fragment_sequence,byte_offset,byte_len) VALUES (?1,1,100,900)")
                .await
                .unwrap();
            let mut ins_alloc = conn
                .prepare("INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state,materialized_bytes,file_identity) VALUES (?1,'recording',?2,'v1',1,?3,?4,1000,1000,'published',1000,?5)")
                .await
                .unwrap();
            let mut ins_cov = conn
                .prepare("INSERT INTO recording_coverage_files(recording_id,stream_id,source_id,logical_stream_id,fragment_count,fragment_bytes,coverage_ms,committed_at_ms) VALUES (?1,'s1/main','s1','main',1,900,1000,1)")
                .await
                .unwrap();

            for i in 0..20_000_i64 {
                let id = format!("rec-{i:06}");
                let start = 1_700_000_000_000 + i * 1_000;
                let end = start + 1_000;
                let path = format!("/tmp/v1/f{i:06}.mp4");
                let key = format!("f{i:06}.mp4");
                let fid = format!("fid-{i:06}");
                let op = format!("op-{i:06}");
                ins_rf
                    .execute(turso::params![
                        id.as_str(),
                        start,
                        end,
                        path.as_str(),
                        fid.as_str()
                    ])
                    .await
                    .unwrap();
                ins_frag
                    .execute(turso::params![id.as_str(), start])
                    .await
                    .unwrap();
                ins_kf.execute(turso::params![id.as_str()]).await.unwrap();
                ins_alloc
                    .execute(turso::params![
                        op.as_str(),
                        id.as_str(),
                        key.as_str(),
                        path.as_str(),
                        fid.as_str()
                    ])
                    .await
                    .unwrap();
                ins_cov.execute(turso::params![id.as_str()]).await.unwrap();
            }
            drop((ins_rf, ins_frag, ins_kf, ins_alloc, ins_cov));
            conn.execute_batch("COMMIT").await.unwrap();

            let mut times = Vec::new();
            for _ in 0..5 {
                let t0 = Instant::now();
                let legacy = legacy_recordings_without_keyframes(&conn).await.unwrap();
                assert!(legacy.is_empty());
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            println!("TIMING legacy_recordings_without_keyframes (20k rows): {times:.2?}");
        });
        drop(conn);
        drop(lease);

        let open_t0 = Instant::now();
        let reopened = RecordingCatalog::open(&db_path).unwrap();
        println!(
            "TIMING RecordingCatalog::open (20k rows): {:.2} ms",
            open_t0.elapsed().as_secs_f64() * 1000.0
        );
        reopened.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_unfinalized_cleanup_reclaims_old_orphans_while_protecting_fresh_and_retained_rows() {
        use crate::storage::long_term::LongTermStore;
        use crate::storage::retention::{Policy, Predicate, Rule};

        let root = tests::test_dir("stale-unfinalized-cleanup");
        let store = LongTermStore::new(root.clone());
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let now_ms = crate::storage::catalog::retention::now_ms().unwrap();
        let stale_ms = now_ms - STALE_UNFINALIZED_CLEANUP_AGE_MS - 60_000;
        let fresh_ms = now_ms - 60_000;

        for (id, started_ms, file_bytes, finalized, protected) in [
            ("fresh-active", fresh_ms, 100, false, false),
            ("stale-protected", stale_ms - 3_000, 100, false, true),
            ("finalized-retained", stale_ms - 2_000, 100, true, false),
            ("stale-orphan", stale_ms - 1_000, 100, false, false),
            ("finalized-oldest", stale_ms, 100, true, false),
        ] {
            let ext = if finalized { "mp4" } else { "mp4.active" };
            let path = root.join("front").join("main").join(format!("{id}.{ext}"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![1u8; file_bytes]).unwrap();
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: "front/main".to_owned(),
                    source_id: Some("front".to_owned()),
                    logical_stream_id: Some("main".to_owned()),
                    started_at_ms: started_ms,
                    ended_at_ms: Some(started_ms + 1_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 0,
                    finalized: false,
                })
                .unwrap();
            if finalized {
                handle.update_recording_path(id, &path, true).unwrap();
            }
            if protected {
                handle.set_recording_protected(id, true).unwrap();
            }
        }
        let policy = Policy::new(vec![
            Rule::new(
                "continuous",
                i64::MAX as u64 - (now_ms as u64) - 10_000,
                Predicate::Continuous,
            )
            .unwrap(),
        ])
        .unwrap();
        handle
            .commit_retention("finalized-retained", 1, &policy)
            .unwrap();

        // Finalized candidate takes precedence over stale unfinalized orphan.
        let first = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
        assert_eq!(first.recording_id, "finalized-oldest");
        handle
            .complete_cleanup(&first.recording_id, CatalogDeletionReason::ArchiveLimit)
            .unwrap();

        // Reclaim the stale unfinalized orphan next, skipping fresh, protected, and retained rows.
        let second = handle.claim_archive_cleanup(&store, None).unwrap().unwrap();
        assert_eq!(second.recording_id, "stale-orphan");
        handle
            .complete_cleanup(&second.recording_id, CatalogDeletionReason::ArchiveLimit)
            .unwrap();

        assert!(
            handle
                .claim_archive_cleanup(&store, None)
                .unwrap()
                .is_none()
        );

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
