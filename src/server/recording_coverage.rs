use super::{
    CameraEntry, ControlCommandError, ServerState, normalized_video_stream_id,
    recording_freshness_threshold_ms, recording_mode_includes_stream, recording_stream_id,
    server_health, unix_time_ms,
};
use crate::{
    api::proto::{self, ok as control_ok, recording_coverage_command},
    health::{CameraHealth, ServerHealthResponse, StreamHealth},
    operational_events::{OperationalEvent, OperationalEventKind},
    runtime::{FacadeSender, RouterMessage},
    storage::{
        RecordingStreamHealthSnapshot,
        catalog::{
            CatalogCoverageSnapshot, CatalogDeletionRange, CatalogDeletionReason,
            CatalogStreamCoverage,
        },
    },
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const DAY_MS: u64 = 86_400_000;
const DEFAULT_WINDOW_MS: u64 = DAY_MS;
const MAX_WINDOW_MS: u64 = 31 * DAY_MS;
const DEFAULT_PAGE_SIZE: usize = 25;
const MAX_PAGE_SIZE: usize = 50;
const DEFAULT_MINIMUM_GAP_MS: u64 = 5_000;
const PAGE_TOKEN_TTL_MS: u64 = 15 * 60 * 1_000;
const MAX_PAGE_TOKEN_BYTES: usize = 4_096;
const MAX_SEARCH_CHARS: usize = 128;
const MAX_SEGMENTS_PER_STREAM: usize = 1_000;

#[derive(Debug, Serialize)]
pub struct RecordingCoverageResponse {
    pub generated_at_ms: u64,
    pub catalog_available: bool,
    pub catalog_revision: u64,
    pub catalog_updated_at_ms: Option<i64>,
    pub window: CoverageWindow,
    pub totals: RecordingCoverageTotals,
    pub storage: RecordingCoverageStorage,
    pub groups: Vec<String>,
    pub cameras: Vec<CameraRecordingCoverage>,
    pub findings: Vec<RecordingFinding>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct CoverageWindow {
    pub start_ms: i64,
    pub end_ms: i64,
    pub minimum_gap_ms: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct RecordingCoverageTotals {
    pub cameras: usize,
    pub healthy: usize,
    pub degraded: usize,
    pub paused_by_policy: usize,
    pub not_configured: usize,
    pub unknown: usize,
    pub recording_bytes: u64,
    pub estimated_bytes_per_day: u64,
}

#[derive(Debug, Serialize)]
pub struct RecordingCoverageStorage {
    pub pressure: String,
    pub recording_state: String,
    pub available_bytes: Option<u64>,
    pub effective_limit_bytes: Option<u64>,
    pub recording_bytes: u64,
    pub estimated_bytes_per_day: u64,
    pub projected_retention_days: Option<f64>,
    pub projection_assumption: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingCoverageState {
    Healthy,
    Degraded,
    PausedByPolicy,
    NotConfigured,
    Unknown,
}

impl RecordingCoverageState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::PausedByPolicy => "paused_by_policy",
            Self::NotConfigured => "not_configured",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct CameraRecordingCoverage {
    pub camera_id: String,
    pub camera_name: String,
    pub groups: Vec<String>,
    pub state: RecordingCoverageState,
    pub recording_requested: bool,
    pub policy: String,
    pub streams: Vec<StreamRecordingCoverage>,
    pub health_href: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriterState {
    Progressing,
    Stalled,
    Failed,
    Pending,
    PolicyDisabled,
    Unknown,
}

impl WriterState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Progressing => "progressing",
            Self::Stalled => "stalled",
            Self::Failed => "failed",
            Self::Pending => "pending",
            Self::PolicyDisabled => "policy_disabled",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct StreamRecordingCoverage {
    pub stream_id: String,
    pub recording_stream_id: String,
    pub recording_requested: bool,
    pub writer_state: WriterState,
    pub last_frame_at_ms: Option<u64>,
    pub last_write_at_ms: Option<u64>,
    pub last_finalize_at_ms: Option<i64>,
    pub last_catalog_commit_at_ms: Option<i64>,
    pub oldest_retained_at_ms: Option<i64>,
    pub newest_retained_at_ms: Option<i64>,
    pub effective_retention_ms: Option<u64>,
    pub recording_bytes: u64,
    pub estimated_bytes_per_day: u64,
    pub selected_coverage_ms: u64,
    pub coverage_percent: f64,
    pub gap_count: u64,
    pub largest_gap_ms: u64,
    pub playable_fragments: u64,
    pub ranges: Vec<CoverageRange>,
    pub range_count: u64,
    pub bucket_ms: u64,
    pub buckets: Vec<CoverageBucket>,
    pub detail_truncated: bool,
    pub gaps: Vec<RecordingGap>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct CoverageRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct CoverageBucket {
    pub start_ms: i64,
    pub end_ms: i64,
    pub coverage_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingGapCause {
    SourceSilence,
    TransportOutage,
    StaleFrames,
    DecodeFailure,
    WriterFailure,
    DiskPressure,
    RetentionDeletion,
    Migration,
    CatalogMismatch,
    Unknown,
}

impl RecordingGapCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceSilence => "source_silence",
            Self::TransportOutage => "transport_outage",
            Self::StaleFrames => "stale_frames",
            Self::DecodeFailure => "decode_failure",
            Self::WriterFailure => "writer_failure",
            Self::DiskPressure => "disk_pressure",
            Self::RetentionDeletion => "retention_deletion",
            Self::Migration => "migration",
            Self::CatalogMismatch => "catalog_mismatch",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RecordingGap {
    pub start_ms: i64,
    pub end_ms: Option<i64>,
    pub observed_end_ms: i64,
    pub duration_ms: u64,
    pub cause: RecordingGapCause,
    pub explanation: String,
    pub evidence_source: String,
    pub operational_event_id: Option<String>,
    pub before_href: Option<String>,
    pub after_href: Option<String>,
    pub health_href: String,
    pub logs_href: String,
}

#[derive(Debug, Serialize)]
pub struct RecordingFinding {
    pub severity: String,
    pub camera_id: String,
    pub camera_name: String,
    pub stream_id: Option<String>,
    pub kind: String,
    pub message: String,
    pub started_at_ms: Option<i64>,
    pub health_href: String,
    pub playback_href: Option<String>,
    pub logs_href: String,
}

#[derive(Debug)]
pub struct RecordingCoverageMetricSnapshot {
    pub catalog_available: bool,
    pub catalog_revision: u64,
    pub window: CoverageWindow,
    pub cameras: Vec<CameraRecordingCoverage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CoverageQuery {
    start_ms: i64,
    end_ms: i64,
    minimum_gap_ms: u64,
    minimum_camera_gap_ms: u64,
    page_size: usize,
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    max_segments: Option<usize>,
    #[serde(default = "default_include_buckets")]
    include_buckets: bool,
    search: String,
    state: Option<String>,
    stream: Option<String>,
    group: Option<String>,
}

const fn default_include_buckets() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
struct PageToken {
    catalog_revision: u64,
    expires_at_ms: u64,
    after_camera_id: String,
    query: CoverageQuery,
}

struct ProjectionContext<'a> {
    window: CoverageWindow,
    generated_at_ms: u64,
    catalog: &'a HashMap<String, CatalogStreamCoverage>,
    writers: &'a HashMap<String, RecordingStreamHealthSnapshot>,
    health: &'a [CameraHealth],
    storage_paused: bool,
    recording_threshold_ms: u64,
    active_segment_window_ms: u64,
    privacy: &'a crate::privacy::PrivacyRegistry,
    include_buckets: bool,
    max_segments: Option<usize>,
}

fn active_segment_window_ms(config: &crate::storage::StorageConfig) -> u64 {
    config
        .medium_term_duration
        .saturating_add(config.short_term_duration)
        .saturating_add(config.flush_interval)
        .saturating_add(std::time::Duration::from_secs(15))
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

struct GapBuildContext<'a> {
    camera_id: &'a str,
    stream_id: &'a str,
    window: CoverageWindow,
    generated_at_ms: u64,
    recording_requested: bool,
    detail_truncated: bool,
    deletions: &'a [CatalogDeletionRange],
}

pub(super) struct CoverageQueryParams {
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub minimum_gap_ms: Option<u64>,
    pub minimum_camera_gap_ms: Option<u64>,
    pub page_size: Option<usize>,
    pub page_token: Option<String>,
    pub search: Option<String>,
    pub state: Option<String>,
    pub stream: Option<String>,
    pub group: Option<String>,
    pub camera_id: Option<String>,
    pub max_segments: Option<usize>,
    pub include_buckets: Option<bool>,
}

pub(super) fn dispatch(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    principal: &super::ApiPrincipal,
    command: proto::RecordingCoverageCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    let Some(action) = command.action else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "recording coverage command has no action",
        ));
    };
    match action {
        recording_coverage_command::Action::Get(get) => {
            let page_size = get
                .page_size
                .map(|value| usize::try_from(value).unwrap_or(usize::MAX));
            let max_segments = get
                .max_segments
                .map(|value| usize::try_from(value).unwrap_or(usize::MAX));
            let response = query_for_principal(
                router_tx,
                state,
                principal,
                CoverageQueryParams {
                    start_ms: get.start_ms,
                    end_ms: get.end_ms,
                    minimum_gap_ms: get.minimum_gap_ms,
                    minimum_camera_gap_ms: get.minimum_camera_gap_ms,
                    page_size,
                    page_token: get.page_token,
                    search: get.search,
                    state: get.state,
                    stream: get.stream,
                    group: get.group,
                    camera_id: get.camera_id,
                    max_segments,
                    include_buckets: get.include_buckets,
                },
            )?;
            Ok(control_ok::Result::RecordingCoverageResult(
                proto_coverage_result(response),
            ))
        }
    }
}

pub(super) fn query_for_principal(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    principal: &super::ApiPrincipal,
    params: CoverageQueryParams,
) -> Result<RecordingCoverageResponse, ControlCommandError> {
    let access = super::camera_access::for_principal(state, principal).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            "camera access is not permitted",
        )
    })?;
    if let Some(camera_id) = params.camera_id.as_deref() {
        super::camera_access::require_camera(&access, camera_id)?;
    }
    let generated_at_ms = unix_time_ms();
    let (query, cursor) = parse_params(params, generated_at_ms)
        .map_err(|(status, message)| coverage_control_error(status, message))?;
    build_response(router_tx, state, query, cursor, generated_at_ms, &access)
        .map_err(|(status, message)| coverage_control_error(status, message))
}

fn coverage_control_error(status: u16, message: String) -> ControlCommandError {
    let code = match status {
        400 => proto::ErrorCode::InvalidRequest,
        403 | 409 => proto::ErrorCode::Rejected,
        404 => proto::ErrorCode::NotFound,
        503 => proto::ErrorCode::Unavailable,
        _ => proto::ErrorCode::Internal,
    };
    ControlCommandError::new(code, status, message)
}

fn parse_params(
    params: CoverageQueryParams,
    generated_at_ms: u64,
) -> Result<(CoverageQuery, Option<PageToken>), (u16, String)> {
    if let Some(encoded) = params.page_token.filter(|value| !value.is_empty()) {
        if encoded.len() > MAX_PAGE_TOKEN_BYTES {
            return Err((400, "recording coverage page token is too large".to_owned()));
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| (400, "recording coverage page token is invalid".to_owned()))?;
        let token = serde_json::from_slice::<PageToken>(&bytes)
            .map_err(|_| (400, "recording coverage page token is invalid".to_owned()))?;
        if generated_at_ms > token.expires_at_ms {
            return Err((409, "recording coverage page token expired".to_owned()));
        }
        validate_query(&token.query, generated_at_ms)?;
        return Ok((token.query.clone(), Some(token)));
    }

    let max_end_ms = i64::try_from(generated_at_ms.saturating_add(60_000)).unwrap_or(i64::MAX);
    let default_end_ms = i64::try_from(generated_at_ms).unwrap_or(i64::MAX);
    let end_ms = params.end_ms.unwrap_or(default_end_ms);
    let start_ms = params.start_ms.unwrap_or_else(|| {
        end_ms.saturating_sub(i64::try_from(DEFAULT_WINDOW_MS).unwrap_or(i64::MAX))
    });
    if start_ms < 0 || end_ms < 0 {
        return Err((
            400,
            "recording coverage timestamps must be non-negative".to_owned(),
        ));
    }
    if start_ms >= end_ms {
        return Err((400, "recording coverage start must precede end".to_owned()));
    }
    let window_span_ms = u64::try_from(end_ms.saturating_sub(start_ms))
        .map_err(|_| (400, "recording coverage window is invalid".to_owned()))?;
    if window_span_ms > MAX_WINDOW_MS {
        return Err((
            400,
            format!("recording coverage window cannot exceed {MAX_WINDOW_MS} milliseconds"),
        ));
    }
    if end_ms > max_end_ms {
        return Err((
            400,
            "recording coverage end cannot be more than one minute in the future".to_owned(),
        ));
    }
    let page_size = params.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err((
            400,
            format!("recording coverage page size must be between 1 and {MAX_PAGE_SIZE}"),
        ));
    }
    let minimum_gap_ms = params
        .minimum_gap_ms
        .unwrap_or(DEFAULT_MINIMUM_GAP_MS)
        .min(window_span_ms);
    let minimum_camera_gap_ms = params
        .minimum_camera_gap_ms
        .unwrap_or(0)
        .min(window_span_ms);
    let camera_id = params.camera_id.filter(|value| !value.is_empty());
    if camera_id
        .as_deref()
        .is_some_and(|value| value.chars().count() > MAX_SEARCH_CHARS)
    {
        return Err((
            400,
            format!("recording coverage camera_id cannot exceed {MAX_SEARCH_CHARS} characters"),
        ));
    }
    let max_segments = params.max_segments;
    if max_segments.is_some_and(|value| !(1..=MAX_SEGMENTS_PER_STREAM).contains(&value)) {
        return Err((
            400,
            format!(
                "recording coverage max_segments must be between 1 and {MAX_SEGMENTS_PER_STREAM}"
            ),
        ));
    }
    let include_buckets = params.include_buckets.unwrap_or(true);
    let search = params.search.unwrap_or_default();
    if search.chars().count() > MAX_SEARCH_CHARS {
        return Err((
            400,
            format!("recording coverage search cannot exceed {MAX_SEARCH_CHARS} characters"),
        ));
    }
    let state = params.state.filter(|value| !value.is_empty());
    if state.as_deref().is_some_and(|value| {
        !matches!(
            value,
            "healthy" | "degraded" | "paused_by_policy" | "not_configured" | "unknown"
        )
    }) {
        return Err((400, "recording coverage state filter is invalid".to_owned()));
    }
    let stream = params.stream.filter(|value| !value.is_empty());
    if stream
        .as_deref()
        .is_some_and(|value| !matches!(value, "main" | "sub"))
    {
        return Err((
            400,
            "recording coverage stream filter is invalid".to_owned(),
        ));
    }
    let group = params.group.filter(|value| !value.is_empty());
    if group
        .as_deref()
        .is_some_and(|value| value.chars().count() > MAX_SEARCH_CHARS)
    {
        return Err((
            400,
            "recording coverage group filter is too long".to_owned(),
        ));
    }
    Ok((
        CoverageQuery {
            start_ms,
            end_ms,
            minimum_gap_ms,
            minimum_camera_gap_ms,
            page_size,
            camera_id,
            max_segments,
            include_buckets,
            search: search.trim().to_lowercase(),
            state,
            stream,
            group,
        },
        None,
    ))
}

fn validate_query(query: &CoverageQuery, generated_at_ms: u64) -> Result<(), (u16, String)> {
    if query.start_ms >= query.end_ms
        || query.end_ms.saturating_sub(query.start_ms)
            > i64::try_from(MAX_WINDOW_MS).unwrap_or(i64::MAX)
        || query.page_size == 0
        || query.page_size > MAX_PAGE_SIZE
        || query
            .max_segments
            .is_some_and(|value| value == 0 || value > MAX_SEGMENTS_PER_STREAM)
        || query.minimum_camera_gap_ms
            > u64::try_from(query.end_ms.saturating_sub(query.start_ms)).unwrap_or(u64::MAX)
        || query
            .camera_id
            .as_deref()
            .is_some_and(|value| value.chars().count() > MAX_SEARCH_CHARS)
        || query.search.chars().count() > MAX_SEARCH_CHARS
        || query
            .group
            .as_deref()
            .is_some_and(|value| value.chars().count() > MAX_SEARCH_CHARS)
    {
        return Err((
            400,
            "recording coverage page token is out of bounds".to_owned(),
        ));
    }
    let maximum_end_ms = i64::try_from(generated_at_ms.saturating_add(60_000)).unwrap_or(i64::MAX);
    if query.end_ms > maximum_end_ms {
        return Err((
            400,
            "recording coverage page token ends in the future".to_owned(),
        ));
    }
    if query.state.as_deref().is_some_and(|value| {
        !matches!(
            value,
            "healthy" | "degraded" | "paused_by_policy" | "not_configured" | "unknown"
        )
    }) || query
        .stream
        .as_deref()
        .is_some_and(|value| !matches!(value, "main" | "sub"))
    {
        return Err((
            400,
            "recording coverage page token has invalid filters".to_owned(),
        ));
    }
    Ok(())
}

fn build_response(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    query: CoverageQuery,
    cursor: Option<PageToken>,
    generated_at_ms: u64,
    access: &crate::access::CameraAccess,
) -> Result<RecordingCoverageResponse, (u16, String)> {
    let health = server_health(router_tx, state);
    let catalog_snapshot = state.catalog.as_ref().map_or_else(
        || {
            Ok(CatalogCoverageSnapshot {
                revision: 0,
                updated_at_ms: 0,
                streams: Vec::new(),
            })
        },
        |catalog| {
            catalog
                .coverage(query.start_ms..query.end_ms)
                .map_err(|error| (503, format!("recording coverage is unavailable: {error}")))
        },
    )?;
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.catalog_revision != catalog_snapshot.revision)
    {
        return Err((
            409,
            "recording coverage changed; restart pagination".to_owned(),
        ));
    }

    let catalog_available = state.catalog.is_some();
    let catalog_revision = catalog_snapshot.revision;
    let catalog_updated_at_ms = catalog_available.then_some(catalog_snapshot.updated_at_ms);
    let catalog = catalog_snapshot
        .streams
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let writers = state
        .recording_health
        .snapshot()
        .streams
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let context = ProjectionContext {
        window: CoverageWindow {
            start_ms: query.start_ms,
            end_ms: query.end_ms,
            minimum_gap_ms: query.minimum_gap_ms,
        },
        generated_at_ms,
        catalog: &catalog,
        writers: &writers,
        health: &health.cameras,
        storage_paused: health.storage.safety.recording_state.as_str() == "paused",
        recording_threshold_ms: recording_freshness_threshold_ms(&state.storage_config),
        active_segment_window_ms: active_segment_window_ms(&state.storage_config),
        privacy: &state.privacy,
        include_buckets: query.include_buckets,
        max_segments: query.max_segments,
    };
    let camera_entries = state.camera_entries();
    let authorized = camera_entries
        .iter()
        .filter(|camera| access.allows(&camera.info.id))
        .collect::<Vec<_>>();
    let mut groups = authorized
        .iter()
        .flat_map(|camera| camera.groups.iter().cloned())
        .collect::<Vec<_>>();
    groups.sort_unstable();
    groups.dedup();
    let mut matching_entries = authorized
        .into_iter()
        .filter(|camera| entry_matches_pre_filters(camera, &query, &health.cameras))
        .collect::<Vec<_>>();
    matching_entries.sort_unstable_by(|left, right| left.info.id.cmp(&right.info.id));

    let after_camera_id = cursor
        .as_ref()
        .map(|cursor| cursor.after_camera_id.as_str())
        .unwrap_or_default();
    let (totals, findings, mut page, has_next_page) = if query.state.is_none()
        && query.minimum_camera_gap_ms == 0
    {
        let page_start =
            matching_entries.partition_point(|camera| camera.info.id.as_str() <= after_camera_id);
        let page_end = page_start
            .saturating_add(query.page_size)
            .min(matching_entries.len());
        let has_next_page = page_end < matching_entries.len();
        let page = matching_entries[page_start..page_end]
            .iter()
            .map(|camera| project_camera(camera, &context, true))
            .collect::<Vec<_>>();
        let off_page = matching_entries[..page_start]
            .iter()
            .chain(&matching_entries[page_end..])
            .map(|camera| project_camera(camera, &context, false))
            .collect::<Vec<_>>();
        let totals = coverage_totals(off_page.iter().chain(page.iter()));
        let findings = recording_findings(off_page.iter().chain(page.iter()));
        (totals, findings, page, has_next_page)
    } else {
        let mut filtered = matching_entries
            .iter()
            .enumerate()
            .filter_map(|(entry_index, camera)| {
                let projected = project_camera(camera, &context, false);
                query_matches(&projected, &query).then_some((entry_index, projected))
            })
            .collect::<Vec<_>>();
        let totals = coverage_totals(filtered.iter().map(|(_, camera)| camera));
        let findings = recording_findings(filtered.iter().map(|(_, camera)| camera));
        let page_start =
            filtered.partition_point(|(_, camera)| camera.camera_id.as_str() <= after_camera_id);
        let page_end = page_start
            .saturating_add(query.page_size)
            .min(filtered.len());
        let has_next_page = page_end < filtered.len();
        let page = filtered
            .drain(page_start..page_end)
            .map(|(entry_index, _)| project_camera(matching_entries[entry_index], &context, true))
            .collect::<Vec<_>>();
        (totals, findings, page, has_next_page)
    };
    attach_gap_evidence(state, &mut page, &context);
    let next_page_token = has_next_page.then(|| {
        let after_camera_id = page
            .last()
            .map(|camera| camera.camera_id.clone())
            .unwrap_or_default();
        encode_page_token(PageToken {
            catalog_revision,
            expires_at_ms: generated_at_ms.saturating_add(PAGE_TOKEN_TTL_MS),
            after_camera_id,
            query: query.clone(),
        })
    });
    let estimated_bytes_per_day = totals.estimated_bytes_per_day;
    let recording_bytes = totals.recording_bytes;
    let effective_limit_bytes = health.storage.safety.effective_limit_bytes;
    let projected_retention_days = (estimated_bytes_per_day > 0).then(|| {
        effective_limit_bytes
            .unwrap_or(recording_bytes)
            .max(recording_bytes) as f64
            / estimated_bytes_per_day as f64
    });
    let storage = RecordingCoverageStorage {
        pressure: health.storage.safety.pressure.as_str().to_owned(),
        recording_state: health.storage.safety.recording_state.as_str().to_owned(),
        available_bytes: health.storage.safety.available_bytes,
        effective_limit_bytes,
        recording_bytes,
        estimated_bytes_per_day,
        projected_retention_days,
        projection_assumption: format!(
            "Selected finalized playable fragment bytes scaled from {} hours; future bitrate and cleanup behavior may differ",
            (query.end_ms - query.start_ms) as f64 / 3_600_000.0
        ),
    };

    Ok(RecordingCoverageResponse {
        generated_at_ms,
        catalog_available,
        catalog_revision,
        catalog_updated_at_ms,
        window: context.window,
        totals,
        storage,
        groups,
        cameras: page,
        findings,
        next_page_token: next_page_token.transpose().map_err(|error| (500, error))?,
    })
}

pub fn metric_snapshot(
    state: &ServerState,
    health: &ServerHealthResponse,
    generated_at_ms: u64,
) -> Result<RecordingCoverageMetricSnapshot, String> {
    let end_ms = i64::try_from(generated_at_ms).unwrap_or(i64::MAX);
    let start_ms = end_ms.saturating_sub(i64::try_from(DEFAULT_WINDOW_MS).unwrap_or(i64::MAX));
    let window = CoverageWindow {
        start_ms,
        end_ms,
        minimum_gap_ms: DEFAULT_MINIMUM_GAP_MS,
    };
    let catalog_snapshot = state.catalog.as_ref().map_or_else(
        || {
            Ok(CatalogCoverageSnapshot {
                revision: 0,
                updated_at_ms: 0,
                streams: Vec::new(),
            })
        },
        |catalog| {
            catalog
                .coverage(start_ms..end_ms)
                .map_err(|error| error.to_string())
        },
    )?;
    let catalog_available = state.catalog.is_some();
    let catalog_revision = catalog_snapshot.revision;
    let catalog = catalog_snapshot
        .streams
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let writers = state
        .recording_health
        .snapshot()
        .streams
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let context = ProjectionContext {
        window,
        generated_at_ms,
        catalog: &catalog,
        writers: &writers,
        health: &health.cameras,
        storage_paused: health.storage.safety.recording_state.as_str() == "paused",
        recording_threshold_ms: recording_freshness_threshold_ms(&state.storage_config),
        active_segment_window_ms: active_segment_window_ms(&state.storage_config),
        privacy: &state.privacy,
        include_buckets: true,
        max_segments: None,
    };
    let cameras = state
        .camera_entries()
        .iter()
        .map(|camera| project_camera(camera, &context, true))
        .collect();
    Ok(RecordingCoverageMetricSnapshot {
        catalog_available,
        catalog_revision,
        window,
        cameras,
    })
}

fn project_camera(
    camera: &CameraEntry,
    context: &ProjectionContext<'_>,
    include_detail: bool,
) -> CameraRecordingCoverage {
    let health = context
        .health
        .iter()
        .find(|health| health.id == camera.info.id);
    let mut stream_ids = camera
        .info
        .profiles
        .iter()
        .filter_map(|profile| normalized_video_stream_id(&profile.stream))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if let Some(health) = health {
        stream_ids.extend(
            health
                .dimensions
                .configured_video_stream_ids
                .iter()
                .cloned(),
        );
    }
    let event_only =
        camera.configuration.recording_mode == crate::cameras::CameraRecordingMode::EventOnly;
    if event_only {
        for candidate in ["main", "sub"] {
            if context
                .catalog
                .contains_key(&recording_stream_id(camera, candidate))
            {
                stream_ids.push(candidate.to_owned());
            }
        }
    }
    stream_ids.sort_unstable();
    stream_ids.dedup();
    let streams = stream_ids
        .iter()
        .map(|stream_id| project_stream(camera, stream_id, health, context, include_detail))
        .collect::<Vec<_>>();
    let recording_requested = streams.iter().any(|stream| stream.recording_requested);
    let privacy_active = context
        .privacy
        .decision(&camera.info.id, chrono::Utc::now())
        .map_or(true, |decision| decision.0);
    let event_only_writer_failed = event_only
        && stream_ids
            .iter()
            .map(String::as_str)
            .chain(["main", "sub"])
            .any(|stream_id| {
                context
                    .writers
                    .get(&recording_stream_id(camera, stream_id))
                    .is_some_and(|writer| writer.last_error.is_some())
            });
    let state = if privacy_active {
        RecordingCoverageState::PausedByPolicy
    } else if event_only {
        if context.storage_paused {
            RecordingCoverageState::PausedByPolicy
        } else if event_only_writer_failed {
            RecordingCoverageState::Degraded
        } else {
            RecordingCoverageState::Healthy
        }
    } else if streams.is_empty() {
        RecordingCoverageState::NotConfigured
    } else if !recording_requested {
        RecordingCoverageState::PausedByPolicy
    } else if streams
        .iter()
        .filter(|stream| stream.recording_requested)
        .all(|stream| stream.writer_state == WriterState::Progressing)
    {
        RecordingCoverageState::Healthy
    } else if streams.iter().any(|stream| {
        stream.recording_requested
            && matches!(
                stream.writer_state,
                WriterState::Stalled | WriterState::Failed
            )
    }) {
        RecordingCoverageState::Degraded
    } else {
        RecordingCoverageState::Unknown
    };
    let streams = if privacy_active {
        streams
            .into_iter()
            .map(|mut stream| {
                stream.writer_state = WriterState::PolicyDisabled;
                stream
            })
            .collect()
    } else {
        streams
    };
    CameraRecordingCoverage {
        camera_id: camera.info.id.clone(),
        camera_name: camera
            .info
            .name
            .clone()
            .unwrap_or_else(|| camera.info.ip.clone()),
        groups: camera.groups.clone(),
        state,
        recording_requested,
        policy: recording_policy_name(camera.configuration.recording_mode).to_owned(),
        streams,
        health_href: health_href(&camera.info.id),
    }
}

fn project_stream(
    camera: &CameraEntry,
    stream_id: &str,
    camera_health: Option<&CameraHealth>,
    context: &ProjectionContext<'_>,
    include_detail: bool,
) -> StreamRecordingCoverage {
    let stream_health = camera_health.and_then(|health| {
        health.streams.iter().find(|stream| {
            normalized_video_stream_id(&stream.ingress.report.kind) == Some(stream_id)
        })
    });
    let recording_requested =
        recording_mode_includes_stream(camera.configuration.recording_mode, stream_id);
    let recording_key = recording_stream_id(camera, stream_id);
    let catalog = context.catalog.get(&recording_key);
    let writer = context.writers.get(&recording_key);
    let writer_state = project_writer_state(
        recording_requested,
        context.storage_paused,
        writer,
        stream_health,
        context.recording_threshold_ms,
    );
    let window_duration_ms =
        u64::try_from(context.window.end_ms - context.window.start_ms).unwrap_or(u64::MAX);
    let selected_coverage_ms = catalog.map_or(0, |catalog| catalog.selected_coverage_ms);
    let selected_fragment_bytes = catalog.map_or(0, |catalog| catalog.selected_fragment_bytes);
    let estimated_bytes_per_day = u128::from(selected_fragment_bytes)
        .saturating_mul(u128::from(DAY_MS))
        .checked_div(u128::from(window_duration_ms))
        .unwrap_or(0)
        .try_into()
        .unwrap_or(u64::MAX);
    let coverage_percent = if window_duration_ms == 0 {
        0.0
    } else {
        selected_coverage_ms as f64 * 100.0 / window_duration_ms as f64
    };
    let raw_ranges = catalog.map_or(&[][..], |catalog| catalog.ranges.as_slice());
    let range_count = catalog.map_or(0, |catalog| catalog.range_count);
    let bucket_ms = catalog.map_or(0, |catalog| catalog.bucket_ms);
    let buckets = project_buckets(catalog, include_detail && context.include_buckets);
    let active_trailing_covered = recording_requested
        && active_trailing_segment_covered(
            writer_state,
            catalog,
            context.window,
            window_duration_ms,
            context.generated_at_ms,
            context.active_segment_window_ms,
        );
    let gap_count = if recording_requested {
        selected_gap_count(catalog, context.window, active_trailing_covered)
    } else {
        0
    };
    let largest_gap_ms = if recording_requested {
        selected_largest_gap(catalog, context.window, active_trailing_covered)
    } else {
        0
    };
    let mut detail_truncated =
        usize::try_from(range_count).map_or(true, |count| count > raw_ranges.len());
    let mut gaps = build_gaps_from_spans(
        GapBuildContext {
            camera_id: &camera.info.id,
            stream_id,
            window: context.window,
            generated_at_ms: context.generated_at_ms,
            recording_requested,
            detail_truncated,
            deletions: catalog.map_or(&[], |catalog| catalog.deletions.as_slice()),
        },
        raw_ranges.iter().copied(),
        raw_ranges.len(),
    );
    if active_trailing_covered
        && gaps.last().is_some_and(|gap| {
            gap.end_ms.is_none() && gap.duration_ms <= context.active_segment_window_ms
        })
    {
        gaps.pop();
    }
    let ranges = truncate_stream_detail(
        raw_ranges,
        &mut gaps,
        &mut detail_truncated,
        include_detail,
        context.max_segments,
    );
    StreamRecordingCoverage {
        stream_id: stream_id.to_owned(),
        recording_stream_id: recording_key,
        recording_requested,
        writer_state,
        last_frame_at_ms: stream_health.and_then(|stream| stream.ingress.frame_updated_at_ms),
        last_write_at_ms: writer.and_then(|writer| writer.last_progress_at_ms),
        last_finalize_at_ms: catalog.and_then(|catalog| catalog.last_finalized_at_ms),
        last_catalog_commit_at_ms: catalog.and_then(|catalog| catalog.last_catalog_commit_at_ms),
        oldest_retained_at_ms: catalog.and_then(|catalog| catalog.oldest_recording_at_ms),
        newest_retained_at_ms: catalog.and_then(|catalog| catalog.newest_recording_at_ms),
        effective_retention_ms: catalog.map(|catalog| catalog.retained_coverage_ms),
        recording_bytes: catalog.map_or(0, |catalog| catalog.recording_bytes),
        estimated_bytes_per_day,
        selected_coverage_ms,
        coverage_percent,
        gap_count,
        largest_gap_ms,
        playable_fragments: catalog.map_or(0, |catalog| catalog.playable_fragments),
        ranges,
        range_count,
        bucket_ms,
        buckets,
        detail_truncated,
        gaps,
    }
}

fn project_buckets(
    catalog: Option<&CatalogStreamCoverage>,
    include_buckets: bool,
) -> Vec<CoverageBucket> {
    if !include_buckets {
        return Vec::new();
    }
    catalog.map_or_else(Vec::new, |catalog| {
        catalog
            .buckets
            .iter()
            .map(|bucket| CoverageBucket {
                start_ms: bucket.start_ms,
                end_ms: bucket.end_ms,
                coverage_ms: bucket.coverage_ms,
            })
            .collect()
    })
}

fn truncate_stream_detail(
    raw_ranges: &[(i64, i64)],
    gaps: &mut Vec<RecordingGap>,
    detail_truncated: &mut bool,
    include_detail: bool,
    max_segments: Option<usize>,
) -> Vec<CoverageRange> {
    if !include_detail {
        *gaps = gaps.pop().into_iter().collect();
        return Vec::new();
    }
    let mut ranges = raw_ranges
        .iter()
        .take(max_segments.unwrap_or(usize::MAX))
        .map(|&(start_ms, end_ms)| CoverageRange { start_ms, end_ms })
        .collect::<Vec<_>>();
    if let Some(limit) = max_segments {
        if raw_ranges.len() > limit {
            ranges.truncate(limit);
            *detail_truncated = true;
        }
        if gaps.len() > limit {
            gaps.truncate(limit);
            *detail_truncated = true;
        }
    }
    ranges
}

fn active_trailing_segment_covered(
    writer_state: WriterState,
    catalog: Option<&CatalogStreamCoverage>,
    window: CoverageWindow,
    window_duration_ms: u64,
    generated_at_ms: u64,
    active_segment_window_ms: u64,
) -> bool {
    let now_ms = i64::try_from(generated_at_ms).unwrap_or(i64::MAX);
    if writer_state != WriterState::Progressing || window.end_ms < now_ms.saturating_sub(1_000) {
        return false;
    }
    catalog
        .and_then(|coverage| coverage.selected_last_end_ms)
        .map_or_else(
            || window_duration_ms <= active_segment_window_ms,
            |last_end_ms| {
                u64::try_from(window.end_ms.saturating_sub(last_end_ms)).unwrap_or(u64::MAX)
                    <= active_segment_window_ms
            },
        )
}

fn selected_gap_count(
    coverage: Option<&CatalogStreamCoverage>,
    window: CoverageWindow,
    active_trailing_covered: bool,
) -> u64 {
    let Some(coverage) = coverage else {
        return u64::from(!active_trailing_covered);
    };
    if coverage.range_count == 0 {
        return u64::from(!active_trailing_covered);
    }
    coverage
        .range_count
        .saturating_sub(1)
        .saturating_add(u64::from(
            coverage
                .selected_first_start_ms
                .is_some_and(|start_ms| start_ms > window.start_ms),
        ))
        .saturating_add(u64::from(
            !active_trailing_covered
                && coverage
                    .selected_last_end_ms
                    .is_some_and(|end_ms| end_ms < window.end_ms),
        ))
}

fn selected_largest_gap(
    coverage: Option<&CatalogStreamCoverage>,
    window: CoverageWindow,
    active_trailing_covered: bool,
) -> u64 {
    let Some(coverage) = coverage else {
        return if active_trailing_covered {
            0
        } else {
            u64::try_from(window.end_ms.saturating_sub(window.start_ms)).unwrap_or(u64::MAX)
        };
    };
    let leading = coverage
        .selected_first_start_ms
        .unwrap_or(window.end_ms)
        .saturating_sub(window.start_ms);
    let trailing = if active_trailing_covered {
        0
    } else {
        window
            .end_ms
            .saturating_sub(coverage.selected_last_end_ms.unwrap_or(window.start_ms))
    };
    coverage
        .largest_gap_ms
        .max(u64::try_from(leading).unwrap_or(u64::MAX))
        .max(u64::try_from(trailing).unwrap_or(u64::MAX))
}

fn project_writer_state(
    recording_requested: bool,
    storage_paused: bool,
    writer: Option<&RecordingStreamHealthSnapshot>,
    stream: Option<&StreamHealth>,
    threshold_ms: u64,
) -> WriterState {
    if !recording_requested {
        return WriterState::PolicyDisabled;
    }
    if storage_paused {
        return WriterState::Stalled;
    }
    if writer
        .and_then(|writer| writer.last_error.as_ref())
        .is_some()
    {
        return WriterState::Failed;
    }
    if let Some(progressing) = stream.and_then(|stream| stream.dimensions.recording_progressing) {
        return if progressing {
            WriterState::Progressing
        } else {
            WriterState::Stalled
        };
    }
    if writer
        .and_then(|writer| writer.progress_age_ms)
        .is_some_and(|age_ms| age_ms <= threshold_ms)
    {
        return WriterState::Progressing;
    }
    if writer
        .and_then(|writer| writer.attempt_age_ms)
        .is_some_and(|age_ms| age_ms > threshold_ms)
    {
        return WriterState::Stalled;
    }
    if writer.is_some() {
        WriterState::Pending
    } else {
        WriterState::Unknown
    }
}

#[cfg(test)]
fn build_gaps(context: GapBuildContext<'_>, ranges: &[CoverageRange]) -> Vec<RecordingGap> {
    build_gaps_from_spans(
        context,
        ranges.iter().map(|range| (range.start_ms, range.end_ms)),
        ranges.len(),
    )
}

fn build_gaps_from_spans(
    context: GapBuildContext<'_>,
    mut ranges: impl Iterator<Item = (i64, i64)>,
    range_count: usize,
) -> Vec<RecordingGap> {
    if !context.recording_requested {
        return Vec::new();
    }
    let first_range = ranges.next();
    let detail_start_ms = if context.detail_truncated {
        first_range.map_or(context.window.end_ms, |(start_ms, _)| start_ms)
    } else {
        context.window.start_ms
    };
    let mut gaps = Vec::with_capacity(range_count.saturating_add(1));
    let mut cursor_ms = detail_start_ms;
    for (start_ms, end_ms) in first_range.into_iter().chain(ranges) {
        if start_ms > cursor_ms {
            push_gap(
                &mut gaps,
                context.camera_id,
                context.stream_id,
                cursor_ms,
                start_ms,
                context.window,
                context.generated_at_ms,
            );
        }
        cursor_ms = cursor_ms.max(end_ms);
    }
    if cursor_ms < context.window.end_ms {
        push_gap(
            &mut gaps,
            context.camera_id,
            context.stream_id,
            cursor_ms,
            context.window.end_ms,
            context.window,
            context.generated_at_ms,
        );
    }
    for gap in &mut gaps {
        if let Some(deletion) = context.deletions.iter().find(|deletion| {
            deletion.start_ms < gap.observed_end_ms && deletion.end_ms > gap.start_ms
        }) {
            gap.cause = match deletion.reason {
                CatalogDeletionReason::ArchiveLimit
                | CatalogDeletionReason::DiskPressure
                | CatalogDeletionReason::RetentionExpiry => RecordingGapCause::RetentionDeletion,
                CatalogDeletionReason::Reconciliation => RecordingGapCause::CatalogMismatch,
                CatalogDeletionReason::Migration => RecordingGapCause::Migration,
                CatalogDeletionReason::Unknown => RecordingGapCause::Unknown,
            };
            gap.explanation = deletion_explanation(deletion.reason).to_owned();
            gap.evidence_source = "catalog_deletion_ledger".to_owned();
        }
    }
    gaps
}

const fn deletion_explanation(reason: CatalogDeletionReason) -> &'static str {
    match reason {
        CatalogDeletionReason::RetentionExpiry => {
            "Footage was removed after its committed retention deadline expired"
        }
        CatalogDeletionReason::ArchiveLimit => {
            "Footage was removed to enforce the configured archive size limit"
        }
        CatalogDeletionReason::DiskPressure => {
            "Footage was removed to restore recording filesystem headroom"
        }
        CatalogDeletionReason::Reconciliation => {
            "Catalog coverage was removed while reconciling unavailable media"
        }
        CatalogDeletionReason::Migration => {
            "Footage was removed from this catalog during storage migration"
        }
        CatalogDeletionReason::Unknown => {
            "Footage was removed, but the deletion reason is unavailable"
        }
    }
}

fn push_gap(
    gaps: &mut Vec<RecordingGap>,
    camera_id: &str,
    stream_id: &str,
    start_ms: i64,
    observed_end_ms: i64,
    window: CoverageWindow,
    generated_at_ms: u64,
) {
    let duration_ms = u64::try_from(observed_end_ms.saturating_sub(start_ms)).unwrap_or(u64::MAX);
    if duration_ms < window.minimum_gap_ms {
        return;
    }
    let now_ms = i64::try_from(generated_at_ms).unwrap_or(i64::MAX);
    let current = observed_end_ms == window.end_ms
        && window.end_ms >= now_ms.saturating_sub(1_000)
        && observed_end_ms >= now_ms.saturating_sub(1_000);
    gaps.push(RecordingGap {
        start_ms,
        end_ms: (!current).then_some(observed_end_ms),
        observed_end_ms,
        duration_ms,
        cause: RecordingGapCause::Unknown,
        explanation: "No bounded cause evidence overlaps this recording gap".to_owned(),
        evidence_source: "catalog_coverage".to_owned(),
        operational_event_id: None,
        before_href: (start_ms > window.start_ms)
            .then(|| keep_href(camera_id, stream_id, start_ms.saturating_sub(1))),
        after_href: (!current && observed_end_ms < window.end_ms)
            .then(|| keep_href(camera_id, stream_id, observed_end_ms)),
        health_href: health_href(camera_id),
        logs_href: "/settings/logs".to_owned(),
    });
}

fn attach_gap_evidence(
    state: &ServerState,
    cameras: &mut [CameraRecordingCoverage],
    context: &ProjectionContext<'_>,
) {
    for camera in cameras {
        let needs_evidence = camera.streams.iter().any(|stream| {
            stream
                .gaps
                .iter()
                .any(|gap| gap.evidence_source != "catalog_deletion_ledger")
        });
        if !needs_evidence {
            continue;
        }
        let events = state.events.as_ref().map_or_else(Vec::new, |store| {
            store
                .operational_events_in_range(
                    &camera.camera_id,
                    context.window.start_ms,
                    context.window.end_ms,
                )
                .unwrap_or_default()
        });
        let camera_health = context
            .health
            .iter()
            .find(|health| health.id == camera.camera_id);
        for stream in &mut camera.streams {
            let stream_health = camera_health.and_then(|health| {
                health.streams.iter().find(|candidate| {
                    normalized_video_stream_id(&candidate.ingress.report.kind)
                        == Some(stream.stream_id.as_str())
                })
            });
            let writer = context.writers.get(&stream.recording_stream_id);
            for gap in &mut stream.gaps {
                classify_gap(
                    gap,
                    &stream.stream_id,
                    &events,
                    stream_health,
                    writer,
                    context.storage_paused,
                    context.recording_threshold_ms,
                );
            }
        }
    }
}

fn classify_gap(
    gap: &mut RecordingGap,
    stream_id: &str,
    events: &[OperationalEvent],
    stream: Option<&StreamHealth>,
    writer: Option<&RecordingStreamHealthSnapshot>,
    storage_paused: bool,
    recording_threshold_ms: u64,
) {
    if gap.evidence_source == "catalog_deletion_ledger" {
        return;
    }
    let event = events
        .iter()
        .filter(|event| {
            event
                .key
                .stream_id
                .as_deref()
                .is_none_or(|event_stream| event_stream == stream_id)
                && event.start_time_ms < gap.observed_end_ms
                && event.end_time_ms.unwrap_or(i64::MAX) > gap.start_ms
        })
        .max_by_key(|event| gap_cause_priority(event.key.kind));
    if let Some(event) = event {
        gap.cause = event_gap_cause(event);
        gap.explanation = event.evidence.explanation.clone();
        gap.evidence_source = event.evidence.source.clone();
        gap.operational_event_id = Some(event.id.clone());
        return;
    }
    if gap.end_ms.is_some() {
        return;
    }
    if storage_paused {
        gap.cause = RecordingGapCause::DiskPressure;
        gap.explanation = "Recording is paused by the storage safety policy".to_owned();
        gap.evidence_source = "storage_safety".to_owned();
    } else if let Some(error) = writer.and_then(|writer| writer.last_error.as_ref()) {
        gap.cause = if error.to_lowercase().contains("disk") {
            RecordingGapCause::DiskPressure
        } else {
            RecordingGapCause::WriterFailure
        };
        gap.explanation = error.clone();
        gap.evidence_source = "recording_writer".to_owned();
    } else if stream.and_then(|stream| stream.dimensions.transport_connected) == Some(false) {
        gap.cause = RecordingGapCause::TransportOutage;
        gap.explanation = "The camera transport is disconnected".to_owned();
        gap.evidence_source = "canonical_health".to_owned();
    } else if stream.is_some_and(|stream| !stream.dimensions.frames_fresh) {
        gap.cause = RecordingGapCause::StaleFrames;
        gap.explanation = "Frames are not fresh enough to sustain recording".to_owned();
        gap.evidence_source = "canonical_health".to_owned();
    } else if stream.is_some_and(|stream| !stream.dimensions.decodable) {
        gap.cause = RecordingGapCause::DecodeFailure;
        gap.explanation = "Recent keyframes are unavailable for decoding".to_owned();
        gap.evidence_source = "canonical_health".to_owned();
    } else if stream.and_then(|stream| stream.dimensions.recording_progressing) == Some(false)
        || writer.is_some_and(|writer| {
            writer
                .progress_age_ms
                .is_some_and(|age_ms| age_ms > recording_threshold_ms)
                || (writer.progress_age_ms.is_none()
                    && writer
                        .attempt_age_ms
                        .is_some_and(|age_ms| age_ms > recording_threshold_ms))
        })
    {
        gap.cause = RecordingGapCause::WriterFailure;
        gap.explanation = "The recording writer is not making current progress".to_owned();
        gap.evidence_source = "recording_writer".to_owned();
    }
}

const fn gap_cause_priority(kind: OperationalEventKind) -> u8 {
    match kind {
        OperationalEventKind::RecordingInterrupted => 4,
        OperationalEventKind::DecodeUnavailable => 3,
        OperationalEventKind::CameraOffline => 2,
        OperationalEventKind::StreamStale => 1,
    }
}

fn event_gap_cause(event: &OperationalEvent) -> RecordingGapCause {
    if event.evidence.cause.contains("disk") || event.evidence.cause.contains("storage") {
        return RecordingGapCause::DiskPressure;
    }
    match event.key.kind {
        OperationalEventKind::CameraOffline => RecordingGapCause::TransportOutage,
        OperationalEventKind::StreamStale => {
            if event.evidence.cause.contains("frames_not_arriving") {
                RecordingGapCause::SourceSilence
            } else {
                RecordingGapCause::StaleFrames
            }
        }
        OperationalEventKind::DecodeUnavailable => RecordingGapCause::DecodeFailure,
        OperationalEventKind::RecordingInterrupted => RecordingGapCause::WriterFailure,
    }
}

fn entry_matches_pre_filters(
    camera: &CameraEntry,
    query: &CoverageQuery,
    health: &[CameraHealth],
) -> bool {
    let camera_id_matches = query
        .camera_id
        .as_deref()
        .is_none_or(|id| camera.info.id == id);
    let camera_name = camera.info.name.as_deref().unwrap_or(&camera.info.ip);
    let search_matches = query.search.is_empty()
        || camera.info.id.to_lowercase().contains(&query.search)
        || camera_name.to_lowercase().contains(&query.search);
    let group_matches = query.group.as_deref().is_none_or(|group| {
        camera
            .groups
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(group))
    });
    let stream_matches = query.stream.as_deref().is_none_or(|target_stream| {
        camera
            .info
            .profiles
            .iter()
            .filter_map(|profile| normalized_video_stream_id(&profile.stream))
            .any(|stream_id| stream_id == target_stream)
            || health
                .iter()
                .find(|item| item.id == camera.info.id)
                .is_some_and(|item| {
                    item.dimensions
                        .configured_video_stream_ids
                        .iter()
                        .any(|stream_id| stream_id == target_stream)
                })
    });
    camera_id_matches && search_matches && group_matches && stream_matches
}

fn query_matches(camera: &CameraRecordingCoverage, query: &CoverageQuery) -> bool {
    let camera_id_matches = query
        .camera_id
        .as_deref()
        .is_none_or(|id| camera.camera_id == id);
    let search_matches = query.search.is_empty()
        || camera.camera_id.to_lowercase().contains(&query.search)
        || camera.camera_name.to_lowercase().contains(&query.search);
    let state_matches = query
        .state
        .as_deref()
        .is_none_or(|state| camera.state.as_str() == state);
    let stream_matches = query.stream.as_deref().is_none_or(|stream| {
        camera
            .streams
            .iter()
            .any(|candidate| candidate.stream_id == stream)
    });
    let group_matches = query.group.as_deref().is_none_or(|group| {
        camera
            .groups
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(group))
    });
    let gap_matches = query.minimum_camera_gap_ms == 0
        || camera.streams.iter().any(|stream| {
            stream.recording_requested && stream.largest_gap_ms >= query.minimum_camera_gap_ms
        });
    camera_id_matches
        && search_matches
        && state_matches
        && stream_matches
        && group_matches
        && gap_matches
}

fn coverage_totals<'a>(
    cameras: impl IntoIterator<Item = &'a CameraRecordingCoverage>,
) -> RecordingCoverageTotals {
    let mut totals = RecordingCoverageTotals::default();
    for camera in cameras {
        totals.cameras += 1;
        match camera.state {
            RecordingCoverageState::Healthy => totals.healthy += 1,
            RecordingCoverageState::Degraded => totals.degraded += 1,
            RecordingCoverageState::PausedByPolicy => totals.paused_by_policy += 1,
            RecordingCoverageState::NotConfigured => totals.not_configured += 1,
            RecordingCoverageState::Unknown => totals.unknown += 1,
        }
        let count_event_only = camera.policy == "event-only";
        for stream in &camera.streams {
            if stream.recording_requested || count_event_only {
                totals.recording_bytes = totals
                    .recording_bytes
                    .saturating_add(stream.recording_bytes);
                totals.estimated_bytes_per_day = totals
                    .estimated_bytes_per_day
                    .saturating_add(stream.estimated_bytes_per_day);
            }
        }
    }
    totals
}

fn recording_findings<'a>(
    cameras: impl IntoIterator<Item = &'a CameraRecordingCoverage>,
) -> Vec<RecordingFinding> {
    let mut findings = Vec::new();
    for camera in cameras {
        for stream in &camera.streams {
            if let Some((severity, message)) = match stream.writer_state {
                WriterState::Failed => Some(("critical", "Recording writer failed")),
                WriterState::Stalled => Some(("warning", "Recording writer is not progressing")),
                _ => None,
            } {
                findings.push(RecordingFinding {
                    severity: severity.to_owned(),
                    camera_id: camera.camera_id.clone(),
                    camera_name: camera.camera_name.clone(),
                    stream_id: Some(stream.stream_id.clone()),
                    kind: "writer_state".to_owned(),
                    message: message.to_owned(),
                    started_at_ms: stream
                        .last_write_at_ms
                        .and_then(|value| i64::try_from(value).ok()),
                    health_href: camera.health_href.clone(),
                    playback_href: None,
                    logs_href: "/settings/logs".to_owned(),
                });
            }
            if let Some(gap) = stream.gaps.last() {
                findings.push(RecordingFinding {
                    severity: "warning".to_owned(),
                    camera_id: camera.camera_id.clone(),
                    camera_name: camera.camera_name.clone(),
                    stream_id: Some(stream.stream_id.clone()),
                    kind: "recording_gap".to_owned(),
                    message: if gap.end_ms.is_none() {
                        format!("Open recording gap: {} ms observed", gap.duration_ms)
                    } else {
                        format!("Recording gap: {} ms", gap.duration_ms)
                    },
                    started_at_ms: Some(gap.start_ms),
                    health_href: gap.health_href.clone(),
                    playback_href: gap.after_href.clone().or_else(|| gap.before_href.clone()),
                    logs_href: gap.logs_href.clone(),
                });
            }
        }
    }
    findings.sort_unstable_by(|left, right| {
        finding_priority(&right.severity)
            .cmp(&finding_priority(&left.severity))
            .then(right.started_at_ms.cmp(&left.started_at_ms))
            .then(left.camera_name.cmp(&right.camera_name))
    });
    findings.truncate(100);
    findings
}

const fn finding_priority(severity: &str) -> u8 {
    match severity.as_bytes() {
        b"critical" => 2,
        b"warning" => 1,
        _ => 0,
    }
}

const fn recording_policy_name(mode: crate::cameras::CameraRecordingMode) -> &'static str {
    match mode {
        crate::cameras::CameraRecordingMode::Off => "off",
        crate::cameras::CameraRecordingMode::Sub => "sub",
        crate::cameras::CameraRecordingMode::Main => "main",
        crate::cameras::CameraRecordingMode::Both => "both",
        crate::cameras::CameraRecordingMode::EventBoost => "event-boost",
        crate::cameras::CameraRecordingMode::EventOnly => "event-only",
    }
}

fn encode_page_token(token: PageToken) -> Result<String, String> {
    serde_json::to_vec(&token)
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
        .map_err(|error| format!("unable to encode recording coverage page token: {error}"))
}

fn keep_href(camera_id: &str, stream_id: &str, at_ms: i64) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("camera", camera_id);
    query.append_pair("stream", stream_id);
    query.append_pair("at", &at_ms.to_string());
    format!("/keep?{}", query.finish())
}

fn health_href(camera_id: &str) -> String {
    let encoded = url::form_urlencoded::byte_serialize(camera_id.as_bytes()).collect::<String>();
    format!("/system-health/camera/{encoded}")
}

fn proto_coverage_result(response: RecordingCoverageResponse) -> proto::RecordingCoverageResult {
    proto::RecordingCoverageResult {
        generated_at_ms: response.generated_at_ms,
        catalog_available: response.catalog_available,
        catalog_revision: response.catalog_revision,
        catalog_updated_at_ms: response.catalog_updated_at_ms,
        window: Some(proto::CoverageWindow {
            start_ms: response.window.start_ms,
            end_ms: response.window.end_ms,
            minimum_gap_ms: response.window.minimum_gap_ms,
        }),
        totals: Some(proto::RecordingCoverageTotals {
            cameras: response.totals.cameras as u64,
            healthy: response.totals.healthy as u64,
            degraded: response.totals.degraded as u64,
            paused_by_policy: response.totals.paused_by_policy as u64,
            not_configured: response.totals.not_configured as u64,
            unknown: response.totals.unknown as u64,
            recording_bytes: response.totals.recording_bytes,
            estimated_bytes_per_day: response.totals.estimated_bytes_per_day,
        }),
        storage: Some(proto::RecordingCoverageStorage {
            pressure: response.storage.pressure,
            recording_state: response.storage.recording_state,
            available_bytes: response.storage.available_bytes,
            effective_limit_bytes: response.storage.effective_limit_bytes,
            recording_bytes: response.storage.recording_bytes,
            estimated_bytes_per_day: response.storage.estimated_bytes_per_day,
            projected_retention_days: response.storage.projected_retention_days,
            projection_assumption: response.storage.projection_assumption,
        }),
        groups: response.groups,
        cameras: response
            .cameras
            .into_iter()
            .map(|camera| proto::CameraRecordingCoverage {
                camera_id: camera.camera_id,
                camera_name: camera.camera_name,
                groups: camera.groups,
                state: camera.state.as_str().to_owned(),
                recording_requested: camera.recording_requested,
                policy: camera.policy,
                streams: camera
                    .streams
                    .into_iter()
                    .map(|stream| proto::StreamRecordingCoverage {
                        stream_id: stream.stream_id,
                        recording_stream_id: stream.recording_stream_id,
                        recording_requested: stream.recording_requested,
                        writer_state: stream.writer_state.as_str().to_owned(),
                        last_frame_at_ms: stream.last_frame_at_ms,
                        last_write_at_ms: stream.last_write_at_ms,
                        last_finalize_at_ms: stream.last_finalize_at_ms,
                        last_catalog_commit_at_ms: stream.last_catalog_commit_at_ms,
                        oldest_retained_at_ms: stream.oldest_retained_at_ms,
                        newest_retained_at_ms: stream.newest_retained_at_ms,
                        effective_retention_ms: stream.effective_retention_ms,
                        recording_bytes: stream.recording_bytes,
                        estimated_bytes_per_day: stream.estimated_bytes_per_day,
                        selected_coverage_ms: stream.selected_coverage_ms,
                        coverage_percent: stream.coverage_percent,
                        gap_count: stream.gap_count,
                        largest_gap_ms: stream.largest_gap_ms,
                        playable_fragments: stream.playable_fragments,
                        ranges: stream
                            .ranges
                            .into_iter()
                            .map(|range| proto::CoverageRange {
                                start_ms: range.start_ms,
                                end_ms: range.end_ms,
                            })
                            .collect(),
                        range_count: stream.range_count,
                        bucket_ms: stream.bucket_ms,
                        buckets: stream
                            .buckets
                            .into_iter()
                            .map(|bucket| proto::CoverageBucket {
                                start_ms: bucket.start_ms,
                                end_ms: bucket.end_ms,
                                coverage_ms: bucket.coverage_ms,
                            })
                            .collect(),
                        detail_truncated: stream.detail_truncated,
                        gaps: stream
                            .gaps
                            .into_iter()
                            .map(|gap| proto::RecordingCoverageGap {
                                start_ms: gap.start_ms,
                                end_ms: gap.end_ms,
                                observed_end_ms: gap.observed_end_ms,
                                duration_ms: gap.duration_ms,
                                cause: gap.cause.as_str().to_owned(),
                                explanation: gap.explanation,
                                evidence_source: gap.evidence_source,
                                operational_event_id: gap.operational_event_id,
                                before_href: gap.before_href,
                                after_href: gap.after_href,
                                health_href: gap.health_href,
                                logs_href: gap.logs_href,
                            })
                            .collect(),
                    })
                    .collect(),
                health_href: camera.health_href,
            })
            .collect(),
        findings: response
            .findings
            .into_iter()
            .map(|finding| proto::RecordingCoverageFinding {
                severity: finding.severity,
                camera_id: finding.camera_id,
                camera_name: finding.camera_name,
                stream_id: finding.stream_id,
                kind: finding.kind,
                message: finding.message,
                started_at_ms: finding.started_at_ms,
                health_href: finding.health_href,
                playback_href: finding.playback_href,
                logs_href: finding.logs_href,
            })
            .collect(),
        next_page_token: response.next_page_token,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operational_event(kind: OperationalEventKind, cause: &str) -> OperationalEvent {
        OperationalEvent {
            id: format!("{}-{cause}", kind.as_str()),
            key: crate::operational_events::OperationalEventKey {
                camera_id: "front".to_owned(),
                stream_id: Some("main".to_owned()),
                kind,
            },
            evidence: crate::operational_events::OperationalEvidence {
                cause: cause.to_owned(),
                explanation: cause.to_owned(),
                affected_streams: vec!["main".to_owned()],
                recording_interrupted: true,
                source: "test".to_owned(),
            },
            severity: crate::operational_events::OperationalSeverity::Warning,
            revision: 1,
            start_time_ms: 1_000,
            end_time_ms: Some(2_000),
            duration_ms: Some(1_000),
        }
    }

    #[test]
    fn gaps_are_half_open_and_current_gap_has_no_claimed_end() {
        let gaps = build_gaps(
            GapBuildContext {
                camera_id: "front",
                stream_id: "main",
                window: CoverageWindow {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    minimum_gap_ms: 100,
                },
                generated_at_ms: 2_000,
                recording_requested: true,
                detail_truncated: false,
                deletions: &[],
            },
            &[
                CoverageRange {
                    start_ms: 1_000,
                    end_ms: 1_400,
                },
                CoverageRange {
                    start_ms: 1_500,
                    end_ms: 1_800,
                },
            ],
        );

        assert_eq!(gaps.len(), 2);
        assert_eq!((gaps[0].start_ms, gaps[0].end_ms), (1_400, Some(1_500)));
        assert_eq!((gaps[1].start_ms, gaps[1].end_ms), (1_800, None));
        assert_eq!(gaps[1].observed_end_ms, 2_000);
    }

    #[test]
    fn policy_disabled_is_not_reported_as_an_unexpected_gap() {
        assert!(
            build_gaps(
                GapBuildContext {
                    camera_id: "front",
                    stream_id: "sub",
                    window: CoverageWindow {
                        start_ms: 1_000,
                        end_ms: 2_000,
                        minimum_gap_ms: 1,
                    },
                    generated_at_ms: 2_000,
                    recording_requested: false,
                    detail_truncated: false,
                    deletions: &[],
                },
                &[],
            )
            .is_empty()
        );
    }

    #[test]
    fn truncated_detail_does_not_invent_an_earlier_gap() {
        let gaps = build_gaps(
            GapBuildContext {
                camera_id: "front",
                stream_id: "main",
                window: CoverageWindow {
                    start_ms: 1_000,
                    end_ms: 3_000,
                    minimum_gap_ms: 1,
                },
                generated_at_ms: 4_000,
                recording_requested: true,
                detail_truncated: true,
                deletions: &[],
            },
            &[CoverageRange {
                start_ms: 2_000,
                end_ms: 2_500,
            }],
        );

        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].start_ms, 2_500);
    }

    #[test]
    fn deletion_ledger_classifies_a_missing_interval() {
        let gaps = build_gaps(
            GapBuildContext {
                camera_id: "front",
                stream_id: "main",
                window: CoverageWindow {
                    start_ms: 1_000,
                    end_ms: 3_000,
                    minimum_gap_ms: 1,
                },
                generated_at_ms: 4_000,
                recording_requested: true,
                detail_truncated: false,
                deletions: &[CatalogDeletionRange {
                    start_ms: 1_500,
                    end_ms: 2_000,
                    deleted_at_ms: 4_000,
                    reason: CatalogDeletionReason::ArchiveLimit,
                }],
            },
            &[
                CoverageRange {
                    start_ms: 1_000,
                    end_ms: 1_500,
                },
                CoverageRange {
                    start_ms: 2_000,
                    end_ms: 3_000,
                },
            ],
        );

        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].cause, RecordingGapCause::RetentionDeletion);
        assert_eq!(gaps[0].evidence_source, "catalog_deletion_ledger");
    }

    #[test]
    fn operational_evidence_projects_every_runtime_gap_cause() {
        for (event, expected) in [
            (
                operational_event(
                    OperationalEventKind::CameraOffline,
                    "transport_disconnected",
                ),
                RecordingGapCause::TransportOutage,
            ),
            (
                operational_event(OperationalEventKind::StreamStale, "frames_not_arriving"),
                RecordingGapCause::SourceSilence,
            ),
            (
                operational_event(OperationalEventKind::StreamStale, "stream_report_stale"),
                RecordingGapCause::StaleFrames,
            ),
            (
                operational_event(OperationalEventKind::DecodeUnavailable, "keyframes_missing"),
                RecordingGapCause::DecodeFailure,
            ),
            (
                operational_event(
                    OperationalEventKind::RecordingInterrupted,
                    "recording_not_progressing",
                ),
                RecordingGapCause::WriterFailure,
            ),
            (
                operational_event(OperationalEventKind::RecordingInterrupted, "disk_pressure"),
                RecordingGapCause::DiskPressure,
            ),
        ] {
            assert_eq!(event_gap_cause(&event), expected);
        }
    }

    #[test]
    fn deletion_and_missing_evidence_project_catalog_migration_and_unknown_causes() {
        for (reason, expected) in [
            (
                CatalogDeletionReason::Reconciliation,
                RecordingGapCause::CatalogMismatch,
            ),
            (
                CatalogDeletionReason::Migration,
                RecordingGapCause::Migration,
            ),
            (CatalogDeletionReason::Unknown, RecordingGapCause::Unknown),
        ] {
            let gaps = build_gaps(
                GapBuildContext {
                    camera_id: "front",
                    stream_id: "main",
                    window: CoverageWindow {
                        start_ms: 1_000,
                        end_ms: 2_000,
                        minimum_gap_ms: 1,
                    },
                    generated_at_ms: 3_000,
                    recording_requested: true,
                    detail_truncated: false,
                    deletions: &[CatalogDeletionRange {
                        start_ms: 1_000,
                        end_ms: 2_000,
                        deleted_at_ms: 3_000,
                        reason,
                    }],
                },
                &[],
            );
            assert_eq!(gaps[0].cause, expected);
        }
    }

    #[test]
    fn group_filter_matches_configured_membership_case_insensitively() {
        let camera = CameraRecordingCoverage {
            camera_id: "front".to_owned(),
            camera_name: "Front Door".to_owned(),
            groups: vec!["Exterior".to_owned()],
            state: RecordingCoverageState::Healthy,
            recording_requested: true,
            policy: "main".to_owned(),
            streams: Vec::new(),
            health_href: "/system-health/camera/front".to_owned(),
        };
        let query = CoverageQuery {
            start_ms: 1_000,
            end_ms: 2_000,
            minimum_gap_ms: 1,
            minimum_camera_gap_ms: 0,
            page_size: 25,
            camera_id: None,
            max_segments: None,
            include_buckets: true,
            search: String::new(),
            state: None,
            stream: None,
            group: Some("exterior".to_owned()),
        };

        assert!(query_matches(&camera, &query));
    }

    #[test]
    fn page_token_query_bounds_are_revalidated() {
        let token = encode_page_token(PageToken {
            catalog_revision: 1,
            expires_at_ms: 10_000,
            after_camera_id: "front".to_owned(),
            query: CoverageQuery {
                start_ms: 0,
                end_ms: MAX_WINDOW_MS as i64 + 1,
                minimum_gap_ms: 1,
                minimum_camera_gap_ms: 0,
                page_size: 25,
                camera_id: None,
                max_segments: None,
                include_buckets: true,
                search: String::new(),
                state: None,
                stream: None,
                group: None,
            },
        })
        .unwrap();
        let params = CoverageQueryParams {
            start_ms: None,
            end_ms: None,
            minimum_gap_ms: None,
            minimum_camera_gap_ms: None,
            page_size: None,
            page_token: Some(token),
            search: None,
            state: None,
            stream: None,
            group: None,
            camera_id: None,
            max_segments: None,
            include_buckets: None,
        };

        assert!(matches!(parse_params(params, 1_000), Err((400, _))));
    }

    #[test]
    fn pre_filter_by_camera_id_max_segments_and_buckets_runs_before_projection() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-coverage-filter-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = crate::config::Config::default();
        config.storage.long_term_path = Some(dir.join("recordings").to_string_lossy().into_owned());
        config.storage.medium_term_path =
            Some(dir.join("recordings").to_string_lossy().into_owned());
        let storage = crate::storage::StorageConfig::from_toml(&config.storage);
        let make_camera = |octet: u8, name: &str| crate::cameras::CameraConfig {
            ip: std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, octet)),
            name: Some(name.to_owned()),
            display_name: None,
            manufacturer: None,
            username: String::new(),
            password: String::new(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: crate::cameras::CameraBackend::Auto,
            transport: crate::cameras::CameraTransport::Tcp,
            events: Default::default(),
            record_generic_motion_events: false,
            recording_mode: crate::cameras::CameraRecordingMode::Main,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let mut camera_configs = HashMap::new();
        camera_configs.insert("Exterior".to_owned(), vec![make_camera(10, "front")]);
        camera_configs.insert("Interior".to_owned(), vec![make_camera(101, "front-yard")]);
        let state = ServerState::new(
            &config,
            &camera_configs,
            &HashMap::new(),
            &storage,
            crate::storage::RecordingDemand::new(std::time::Duration::ZERO),
            crate::webrtc::WebRtc::new(),
        );
        let entries = state.camera_entries();
        let front = entries
            .iter()
            .find(|entry| entry.info.id == "192.0.2.10")
            .unwrap();
        let side = entries
            .iter()
            .find(|entry| entry.info.id == "192.0.2.101")
            .unwrap();

        let query = CoverageQuery {
            start_ms: 1_000,
            end_ms: 2_000,
            minimum_gap_ms: 1,
            minimum_camera_gap_ms: 0,
            page_size: 25,
            camera_id: Some("192.0.2.10".to_owned()),
            max_segments: Some(1),
            include_buckets: false,
            search: String::new(),
            state: None,
            stream: None,
            group: None,
        };
        assert!(entry_matches_pre_filters(front, &query, &[]));
        assert!(!entry_matches_pre_filters(side, &query, &[]));

        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let params = CoverageQueryParams {
            start_ms: None,
            end_ms: None,
            minimum_gap_ms: None,
            minimum_camera_gap_ms: None,
            page_size: None,
            page_token: None,
            search: None,
            state: None,
            stream: None,
            group: None,
            camera_id: Some("192.0.2.10".to_owned()),
            max_segments: Some(1),
            include_buckets: Some(false),
        };
        let generated_at_ms = unix_time_ms();
        let (parsed, cursor) = parse_params(params, generated_at_ms).unwrap();
        let response = build_response(
            &router_tx,
            &state,
            parsed,
            cursor,
            generated_at_ms,
            &crate::access::CameraAccess::unrestricted(),
        )
        .unwrap();
        assert_eq!(response.cameras.len(), 1);
        assert_eq!(response.cameras[0].camera_id, "192.0.2.10");
        assert_eq!(response.groups, vec!["Exterior", "Interior"]);
        assert_eq!(response.totals.cameras, 1);
        for stream in &response.cameras[0].streams {
            assert!(stream.buckets.is_empty());
            assert!(stream.gaps.len() <= 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_state_with_camera(
        name: &str,
        mode: crate::cameras::CameraRecordingMode,
    ) -> (std::path::PathBuf, ServerState) {
        let dir =
            std::env::temp_dir().join(format!("keeppeek-coverage-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = crate::config::Config::default();
        config.storage.long_term_path = Some(dir.join("recordings").to_string_lossy().into_owned());
        config.storage.medium_term_path =
            Some(dir.join("recordings").to_string_lossy().into_owned());
        let storage = crate::storage::StorageConfig::from_toml(&config.storage);
        let mut camera = crate::cameras::CameraConfig {
            ip: std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 10)),
            name: Some("front".to_owned()),
            display_name: None,
            manufacturer: None,
            username: String::new(),
            password: String::new(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: crate::cameras::CameraBackend::Auto,
            transport: crate::cameras::CameraTransport::Tcp,
            events: Default::default(),
            record_generic_motion_events: false,
            recording_mode: mode,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        camera.name = Some("front".to_owned());
        let mut camera_configs = HashMap::new();
        camera_configs.insert("Exterior".to_owned(), vec![camera]);
        let state = ServerState::new(
            &config,
            &camera_configs,
            &HashMap::new(),
            &storage,
            crate::storage::RecordingDemand::new(std::time::Duration::ZERO),
            crate::webrtc::WebRtc::new(),
        );
        (dir, state)
    }

    #[test]
    fn policy_disabled_main_does_not_copy_sub_metrics_or_double_count_totals() {
        let (dir, state) =
            test_state_with_camera("sub-only", crate::cameras::CameraRecordingMode::Sub);
        let mut entries = state.camera_entries();
        let mut camera = entries.pop().unwrap();
        camera.info.profiles = vec![
            crate::server::ProfileSummary {
                name: "main".to_owned(),
                stream: "main".to_owned(),
                encoding: Some("H264".to_owned()),
                resolution: Some("1920x1080".to_owned()),
                framerate: Some(30.0),
                bitrate_kbps: Some(4_000),
                gop: None,
                h264_profile: None,
                audio: None,
            },
            crate::server::ProfileSummary {
                name: "sub".to_owned(),
                stream: "sub".to_owned(),
                encoding: Some("H264".to_owned()),
                resolution: Some("640x360".to_owned()),
                framerate: Some(15.0),
                bitrate_kbps: Some(512),
                gop: None,
                h264_profile: None,
                audio: None,
            },
        ];
        let sub_key = format!("{}/sub", camera.recording_label);
        let mut catalog = HashMap::new();
        catalog.insert(
            sub_key.clone(),
            CatalogStreamCoverage {
                stream_id: sub_key.clone(),
                source_id: Some(camera.info.id.clone()),
                logical_stream_id: Some("sub".to_owned()),
                finalized_files: 3,
                active_files: 1,
                recording_bytes: 12_345,
                playable_fragments: 42,
                fragment_bytes: 10_000,
                oldest_recording_at_ms: Some(1_000),
                newest_recording_at_ms: Some(5_000),
                retained_coverage_ms: 4_000,
                selected_coverage_ms: 4_000,
                selected_fragment_bytes: 10_000,
                selected_first_start_ms: Some(1_000),
                selected_last_end_ms: Some(5_000),
                largest_gap_ms: 0,
                last_finalized_at_ms: Some(5_000),
                last_catalog_commit_at_ms: Some(5_000),
                ranges: vec![(1_000, 5_000)],
                range_count: 1,
                bucket_ms: 1_000,
                buckets: Vec::new(),
                deletions: Vec::new(),
            },
        );
        let mut writers = HashMap::new();
        writers.insert(
            sub_key.clone(),
            RecordingStreamHealthSnapshot {
                stream_id: sub_key,
                last_attempt_at_ms: Some(5_000),
                attempt_age_ms: Some(100),
                last_progress_at_ms: Some(5_000),
                progress_age_ms: Some(100),
                last_failure_at_ms: None,
                failure_age_ms: None,
                last_error: None,
                recorded_duration_ms: 4_000,
            },
        );
        let context = ProjectionContext {
            window: CoverageWindow {
                start_ms: 1_000,
                end_ms: 5_000,
                minimum_gap_ms: 500,
            },
            generated_at_ms: 5_000,
            catalog: &catalog,
            writers: &writers,
            health: &[],
            storage_paused: false,
            recording_threshold_ms: 195_000,
            active_segment_window_ms: 1_995_000,
            privacy: &state.privacy,
            include_buckets: false,
            max_segments: None,
        };

        let projected = project_camera(&camera, &context, true);
        let main = projected
            .streams
            .iter()
            .find(|s| s.stream_id == "main")
            .unwrap();
        let sub = projected
            .streams
            .iter()
            .find(|s| s.stream_id == "sub")
            .unwrap();
        assert_eq!(main.writer_state, WriterState::PolicyDisabled);
        assert!(!main.recording_requested);
        assert_eq!(
            main.recording_stream_id,
            format!("{}/main", camera.recording_label)
        );
        assert_eq!(main.recording_bytes, 0);
        assert_eq!(main.estimated_bytes_per_day, 0);
        assert_eq!(main.playable_fragments, 0);
        assert_eq!(main.selected_coverage_ms, 0);
        assert_eq!(main.coverage_percent, 0.0);
        assert_eq!(main.range_count, 0);
        assert_eq!(main.gap_count, 0);
        assert_eq!(main.largest_gap_ms, 0);
        assert!(main.ranges.is_empty());
        assert!(main.gaps.is_empty());

        assert_eq!(sub.recording_bytes, 12_345);
        let totals = coverage_totals([&projected]);
        assert_eq!(totals.recording_bytes, 12_345);
        assert_eq!(totals.estimated_bytes_per_day, sub.estimated_bytes_per_day);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progressing_active_segment_does_not_emit_open_writer_failure_gap() {
        let (dir, state) =
            test_state_with_camera("active-tail", crate::cameras::CameraRecordingMode::Sub);
        let mut entries = state.camera_entries();
        let mut camera = entries.pop().unwrap();
        camera.info.profiles = vec![crate::server::ProfileSummary {
            name: "sub".to_owned(),
            stream: "sub".to_owned(),
            encoding: Some("H264".to_owned()),
            resolution: Some("640x360".to_owned()),
            framerate: Some(15.0),
            bitrate_kbps: Some(512),
            gop: None,
            h264_profile: None,
            audio: None,
        }];
        let sub_key = format!("{}/sub", camera.recording_label);
        let end_ms = 1_000_000_i64;
        let finalized_end_ms = end_ms - 545_000;
        let mut catalog = HashMap::new();
        catalog.insert(
            sub_key.clone(),
            CatalogStreamCoverage {
                stream_id: sub_key.clone(),
                source_id: Some(camera.info.id.clone()),
                logical_stream_id: Some("sub".to_owned()),
                finalized_files: 1,
                active_files: 1,
                recording_bytes: 50_000,
                playable_fragments: 20,
                fragment_bytes: 50_000,
                oldest_recording_at_ms: Some(0),
                newest_recording_at_ms: Some(finalized_end_ms),
                retained_coverage_ms: finalized_end_ms as u64,
                selected_coverage_ms: finalized_end_ms as u64,
                selected_fragment_bytes: 50_000,
                selected_first_start_ms: Some(0),
                selected_last_end_ms: Some(finalized_end_ms),
                largest_gap_ms: 0,
                last_finalized_at_ms: Some(finalized_end_ms),
                last_catalog_commit_at_ms: Some(finalized_end_ms),
                ranges: vec![(0, finalized_end_ms)],
                range_count: 1,
                bucket_ms: 60_000,
                buckets: Vec::new(),
                deletions: Vec::new(),
            },
        );
        let mut writers = HashMap::new();
        writers.insert(
            sub_key.clone(),
            RecordingStreamHealthSnapshot {
                stream_id: sub_key,
                last_attempt_at_ms: Some(end_ms as u64),
                attempt_age_ms: Some(250),
                last_progress_at_ms: Some(end_ms as u64),
                progress_age_ms: Some(250),
                last_failure_at_ms: None,
                failure_age_ms: None,
                last_error: None,
                recorded_duration_ms: 545_000,
            },
        );
        let context = ProjectionContext {
            window: CoverageWindow {
                start_ms: 0,
                end_ms,
                minimum_gap_ms: 5_000,
            },
            generated_at_ms: end_ms as u64,
            catalog: &catalog,
            writers: &writers,
            health: &[],
            storage_paused: false,
            recording_threshold_ms: 195_000,
            active_segment_window_ms: 1_995_000,
            privacy: &state.privacy,
            include_buckets: false,
            max_segments: None,
        };

        let healthy = project_camera(&camera, &context, true);
        let sub = &healthy.streams[0];
        assert_eq!(healthy.state, RecordingCoverageState::Healthy);
        assert_eq!(sub.writer_state, WriterState::Progressing);
        assert!(sub.gaps.is_empty());
        assert_eq!(sub.gap_count, 0);
        assert_eq!(sub.largest_gap_ms, 0);
        assert!(recording_findings([&healthy]).is_empty());

        // Classify_gap directly: progressing writer must not claim WriterFailure even on a large open gap.
        let mut large_gap = RecordingGap {
            start_ms: 0,
            end_ms: None,
            observed_end_ms: end_ms,
            duration_ms: 3_600_000,
            cause: RecordingGapCause::Unknown,
            explanation: String::new(),
            evidence_source: "catalog_coverage".to_owned(),
            operational_event_id: None,
            before_href: None,
            after_href: None,
            health_href: String::new(),
            logs_href: String::new(),
        };
        classify_gap(
            &mut large_gap,
            "sub",
            &[],
            None,
            writers.values().next(),
            false,
            195_000,
        );
        assert_eq!(large_gap.cause, RecordingGapCause::Unknown);

        // Stalled writer (> recording_threshold_ms) MUST classify as WriterFailure.
        let stalled_writer = RecordingStreamHealthSnapshot {
            progress_age_ms: Some(250_000),
            ..writers.values().next().unwrap().clone()
        };
        classify_gap(
            &mut large_gap,
            "sub",
            &[],
            None,
            Some(&stalled_writer),
            false,
            195_000,
        );
        assert_eq!(large_gap.cause, RecordingGapCause::WriterFailure);

        // Historical windows must preserve trailing gaps even when today's writer is Progressing.
        let mut historical_context = context;
        historical_context.generated_at_ms = (end_ms + 86_400_000) as u64;
        let historical = project_camera(&camera, &historical_context, true);
        let historical_sub = &historical.streams[0];
        assert_eq!(historical_sub.gap_count, 1);
        assert_eq!(
            historical_sub.largest_gap_ms,
            (end_ms - finalized_end_ms) as u64
        );
        assert_eq!(historical_sub.gaps.len(), 1);
        assert_eq!(historical_sub.gaps[0].end_ms, Some(end_ms));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn policy_disabled_camera_keeps_historical_catalog_ranges_with_empty_gaps() {
        let (dir, state) =
            test_state_with_camera("disabled-ranges", crate::cameras::CameraRecordingMode::Off);
        let mut entries = state.camera_entries();
        let mut camera = entries.pop().unwrap();
        camera.info.profiles = vec![crate::server::ProfileSummary {
            name: "sub".to_owned(),
            stream: "sub".to_owned(),
            encoding: Some("H264".to_owned()),
            resolution: Some("640x360".to_owned()),
            framerate: Some(15.0),
            bitrate_kbps: Some(512),
            gop: None,
            h264_profile: None,
            audio: None,
        }];
        let sub_key = format!("{}/sub", camera.recording_label);
        let end_ms = 1_000_000_i64;
        let mut catalog = HashMap::new();
        catalog.insert(
            sub_key,
            CatalogStreamCoverage {
                stream_id: format!("{}/sub", camera.recording_label),
                source_id: Some(camera.info.id.clone()),
                logical_stream_id: Some("sub".to_owned()),
                finalized_files: 1,
                active_files: 0,
                recording_bytes: 50_000,
                playable_fragments: 20,
                fragment_bytes: 50_000,
                oldest_recording_at_ms: Some(100_000),
                newest_recording_at_ms: Some(400_000),
                retained_coverage_ms: 300_000,
                selected_coverage_ms: 300_000,
                selected_fragment_bytes: 50_000,
                selected_first_start_ms: Some(100_000),
                selected_last_end_ms: Some(400_000),
                largest_gap_ms: 0,
                last_finalized_at_ms: Some(400_000),
                last_catalog_commit_at_ms: Some(400_000),
                ranges: vec![(100_000, 400_000)],
                range_count: 1,
                bucket_ms: 60_000,
                buckets: Vec::new(),
                deletions: Vec::new(),
            },
        );
        let writers = HashMap::new();
        let context = ProjectionContext {
            window: CoverageWindow {
                start_ms: 0,
                end_ms,
                minimum_gap_ms: 5_000,
            },
            generated_at_ms: end_ms as u64,
            catalog: &catalog,
            writers: &writers,
            health: &[],
            storage_paused: false,
            recording_threshold_ms: 195_000,
            active_segment_window_ms: 1_995_000,
            privacy: &state.privacy,
            include_buckets: false,
            max_segments: None,
        };

        let projected = project_camera(&camera, &context, true);
        let sub = &projected.streams[0];
        assert_eq!(projected.state, RecordingCoverageState::PausedByPolicy);
        assert!(!sub.recording_requested);
        assert_eq!(sub.writer_state, WriterState::PolicyDisabled);
        assert_eq!(sub.ranges.len(), 1);
        assert_eq!(
            (sub.ranges[0].start_ms, sub.ranges[0].end_ms),
            (100_000, 400_000)
        );
        assert_eq!(sub.recording_bytes, 50_000);
        assert_eq!(sub.playable_fragments, 20);
        assert_eq!(sub.gap_count, 0);
        assert_eq!(sub.largest_gap_ms, 0);
        assert!(sub.gaps.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_only_camera_reports_healthy_and_counts_retained_bytes_when_not_private() {
        let (dir, state) =
            test_state_with_camera("event-only", crate::cameras::CameraRecordingMode::EventOnly);
        let mut entries = state.camera_entries();
        let camera = entries.pop().unwrap();
        let main_key = format!("{}/main", camera.recording_label);
        let end_ms = 1_000_000_i64;
        let mut catalog = HashMap::new();
        catalog.insert(
            main_key.clone(),
            CatalogStreamCoverage {
                stream_id: main_key,
                source_id: Some(camera.info.id.clone()),
                logical_stream_id: Some("main".to_owned()),
                finalized_files: 2,
                active_files: 0,
                recording_bytes: 25_000,
                playable_fragments: 5,
                fragment_bytes: 25_000,
                oldest_recording_at_ms: Some(100_000),
                newest_recording_at_ms: Some(110_000),
                retained_coverage_ms: 10_000,
                selected_coverage_ms: 10_000,
                selected_fragment_bytes: 25_000,
                selected_first_start_ms: Some(100_000),
                selected_last_end_ms: Some(110_000),
                largest_gap_ms: 0,
                last_finalized_at_ms: Some(110_000),
                last_catalog_commit_at_ms: Some(110_000),
                ranges: vec![(100_000, 110_000)],
                range_count: 1,
                bucket_ms: 60_000,
                buckets: Vec::new(),
                deletions: Vec::new(),
            },
        );
        let writers = HashMap::new();
        let context = ProjectionContext {
            window: CoverageWindow {
                start_ms: 0,
                end_ms,
                minimum_gap_ms: 5_000,
            },
            generated_at_ms: end_ms as u64,
            catalog: &catalog,
            writers: &writers,
            health: &[],
            storage_paused: false,
            recording_threshold_ms: 195_000,
            active_segment_window_ms: 1_995_000,
            privacy: &state.privacy,
            include_buckets: false,
            max_segments: None,
        };

        let projected = project_camera(&camera, &context, true);
        assert_eq!(projected.state, RecordingCoverageState::Healthy);
        assert_eq!(projected.policy, "event-only");
        let main = projected
            .streams
            .iter()
            .find(|stream| stream.stream_id == "main")
            .expect("expected main stream projection");
        assert_eq!(main.stream_id, "main");
        assert_eq!(main.recording_bytes, 25_000);
        assert_eq!(main.ranges.len(), 1);
        assert!(main.gaps.is_empty());

        let totals = coverage_totals([&projected]);
        assert_eq!(totals.healthy, 1);
        assert_eq!(totals.paused_by_policy, 0);
        assert_eq!(totals.recording_bytes, 25_000);
        assert_eq!(totals.estimated_bytes_per_day, main.estimated_bytes_per_day);

        state
            .privacy
            .replace_profile_overrides(std::iter::once((camera.info.id.clone(), true)).collect())
            .unwrap();
        let paused = project_camera(&camera, &context, true);
        assert_eq!(paused.state, RecordingCoverageState::PausedByPolicy);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_only_camera_reports_storage_paused_and_writer_failure_states() {
        let (dir, state) = test_state_with_camera(
            "event-only-states",
            crate::cameras::CameraRecordingMode::EventOnly,
        );
        let mut entries = state.camera_entries();
        let camera = entries.pop().unwrap();
        let main_key = format!("{}/main", camera.recording_label);
        let catalog = HashMap::new();
        let writers = HashMap::new();
        let base_context = ProjectionContext {
            window: CoverageWindow {
                start_ms: 0,
                end_ms: 1_000_000,
                minimum_gap_ms: 5_000,
            },
            generated_at_ms: 1_000_000,
            catalog: &catalog,
            writers: &writers,
            health: &[],
            storage_paused: true,
            recording_threshold_ms: 195_000,
            active_segment_window_ms: 1_995_000,
            privacy: &state.privacy,
            include_buckets: false,
            max_segments: None,
        };

        let storage_paused = project_camera(&camera, &base_context, true);
        assert_eq!(storage_paused.state, RecordingCoverageState::PausedByPolicy);
        assert!(!storage_paused.recording_requested);

        let mut error_writers = HashMap::new();
        error_writers.insert(
            main_key.clone(),
            RecordingStreamHealthSnapshot {
                stream_id: main_key,
                last_attempt_at_ms: Some(950_000),
                attempt_age_ms: Some(50_000),
                last_progress_at_ms: Some(900_000),
                progress_age_ms: Some(100_000),
                last_failure_at_ms: Some(950_000),
                failure_age_ms: Some(50_000),
                last_error: Some("disk full".to_owned()),
                recorded_duration_ms: 0,
            },
        );
        let error_context = ProjectionContext {
            storage_paused: false,
            writers: &error_writers,
            ..base_context
        };
        let degraded = project_camera(&camera, &error_context, true);
        assert_eq!(degraded.state, RecordingCoverageState::Degraded);
        assert!(!degraded.recording_requested);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_params_rejects_negative_timestamps() {
        let now_ms = 1_700_000_000_000_u64;
        let err = parse_params(
            CoverageQueryParams {
                start_ms: Some(-1_000),
                end_ms: Some(1_000),
                minimum_gap_ms: None,
                minimum_camera_gap_ms: None,
                page_size: None,
                page_token: None,
                search: None,
                state: None,
                stream: None,
                group: None,
                camera_id: None,
                max_segments: None,
                include_buckets: None,
            },
            now_ms,
        )
        .unwrap_err();
        assert_eq!(err.0, 400);
        assert!(err.1.contains("non-negative"));
    }
}
