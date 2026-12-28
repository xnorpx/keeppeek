//! Bounded MCP handlers for recorded timeline inspection, segment listings, and media exports.
//!
//! Enforces fail-closed camera privacy checks, camera access grants, rate limits,
//! `[mcp].allow_snapshots`, `[mcp].allow_data_management`, `data_camera_ids` scoping,
//! and bounded payload budgets across all recorded media and export operations.

use super::{
    CameraEntry, ControlCommandError, ServerState, camera_access, cancel_export_job,
    derived_media_permit, event_search_catalog, export_job, export_jobs,
    export_storage::{self, creation::TimingSource},
    mcp::{McpContext, ToolError},
    mcp_snapshot, millis_timestamp, open_event_page_token, recording_stream_id,
    seal_event_page_token, timelapse as server_timelapse, timestamp_ms, unix_time_ms,
    validate_export_job_id,
};
use crate::storage::events::jpeg::RgbFrame;
use crate::{
    api::proto,
    mcp::protocol::{ToolCallResult, ToolContent},
    storage::{
        CatalogMediaFragment, RecordingCatalogHandle, RecordingSegmentQuery,
        RecordingSegmentRecord,
        timelapse::{
            DEFAULT_TOLERANCE_MS, TimelapseCadence, TimelapseOutputPreview, TimelapsePlanRequest,
            TimelapseSample, media, plan_timelapse,
        },
        timelapse_encoder,
    },
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const TIMELINE_TOLERANCE_DEFAULT_MS: i64 = 5_000;
const TIMELINE_TOLERANCE_MAX_MS: i64 = 60_000;
const TIMELINE_SAMPLE_WINDOW_MAX_MS: i64 = 86_400_000;
const TIMELINE_SAMPLE_COUNT_DEFAULT: u32 = 4;
const TIMELINE_FRAME_MIN_BYTES: usize = 16_384;
const SEGMENT_LIMIT_DEFAULT: usize = 25;
const SEGMENT_LIMIT_MAX: usize = 100;
const SEGMENT_CODEC_LIMIT_MAX: usize = 20;
const SEGMENT_WINDOW_DEFAULT_MS: i64 = 86_400_000;
const SEGMENT_WINDOW_MAX_MS: i64 = 31 * 86_400_000;
const SEGMENT_PAGE_TOKEN_BYTES_MAX: usize = 4_096;
const EXPORT_LIST_LIMIT_DEFAULT: usize = 25;
const EXPORT_LIST_LIMIT_MAX: usize = 100;
const EXPORT_CHUNK_LENGTH_DEFAULT: usize = 65_536;
const EXPORT_CHUNK_LENGTH_MIN: usize = 1;
const EXPORT_CHUNK_LENGTH_MAX: usize = 131_072;
const TIMELAPSE_PREVIEW_DEADLINE_SECS: u64 = 15;

const _: () = {
    assert!(TIMELINE_TOLERANCE_DEFAULT_MS <= TIMELINE_TOLERANCE_MAX_MS);
    assert!(SEGMENT_LIMIT_DEFAULT <= SEGMENT_LIMIT_MAX);
    assert!(SEGMENT_CODEC_LIMIT_MAX <= SEGMENT_LIMIT_MAX);
    assert!(EXPORT_CHUNK_LENGTH_MIN <= EXPORT_CHUNK_LENGTH_DEFAULT);
    assert!(EXPORT_CHUNK_LENGTH_DEFAULT <= EXPORT_CHUNK_LENGTH_MAX);
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetTimelineFrameArgs {
    camera_id: String,
    timestamp_ms: i64,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    tolerance_ms: Option<i64>,
    #[serde(default = "default_true")]
    prefer_keyframe: bool,
    #[serde(default)]
    max_dimension: Option<u32>,
    #[serde(default)]
    max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SampleTimelineFramesArgs {
    camera_id: String,
    start_ms: i64,
    end_ms: i64,
    #[serde(default)]
    count: Option<u32>,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    tolerance_ms: Option<i64>,
    #[serde(default = "default_true")]
    prefer_keyframe: bool,
    #[serde(default)]
    max_dimension: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRecordingSegmentsArgs {
    camera_id: String,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_codec_info: bool,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SegmentPageCursor {
    v: u8,
    camera_id: String,
    stream: Option<String>,
    start_ms: i64,
    end_ms: i64,
    after_started_at_ms: i64,
    after_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListExportsArgs {
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportIdArgs {
    export_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateClipExportArgs {
    camera_id: String,
    start_ms: i64,
    end_ms: i64,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    allow_partial: bool,
    #[serde(default)]
    burn_in_timestamp: bool,
    #[serde(default)]
    export_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTimelapseExportArgs {
    camera_id: String,
    start_ms: i64,
    end_ms: i64,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    interval_ms: Option<u64>,
    #[serde(default)]
    target_sample_count: Option<u32>,
    #[serde(default)]
    tolerance_ms: Option<u64>,
    #[serde(default = "default_timelapse_fps")]
    output_fps: u32,
    #[serde(default = "default_timelapse_width")]
    max_width: u32,
    #[serde(default = "default_timelapse_height")]
    max_height: u32,
    #[serde(default)]
    timestamp_overlay: bool,
    #[serde(default)]
    allow_partial: bool,
    #[serde(default)]
    preview_only: bool,
    #[serde(default)]
    confirmed_expensive: bool,
    #[serde(default)]
    expected_source_fingerprint: Option<String>,
    #[serde(default)]
    export_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadExportChunkArgs {
    export_id: String,
    #[serde(default)]
    artifact: Option<String>,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    length: Option<usize>,
}

const fn default_true() -> bool {
    true
}

const fn default_timelapse_fps() -> u32 {
    15
}

const fn default_timelapse_width() -> u32 {
    1280
}

const fn default_timelapse_height() -> u32 {
    720
}

struct DecodedTimelineFrame {
    requested_ms: i64,
    actual_ms: i64,
    recording_id: String,
    codec: String,
    width: u32,
    height: u32,
    jpeg: Vec<u8>,
}

/// Extracts one privacy-gated, downscaled JPEG frame from recorded footage at `timestamp_ms`.
pub(super) fn tool_get_timeline_frame(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: GetTimelineFrameArgs =
        parse_args(&args, "get_timeline_frame").map_err(ToolError::from_control)?;
    let (camera, stream_label, catalog_stream) =
        authorize_timeline_read(ctx, &parsed.camera_id, parsed.stream.as_deref())?;
    let tolerance_ms = validate_tolerance(parsed.tolerance_ms).map_err(ToolError::from_control)?;
    let cfg = ctx.state.mcp.config();
    let max_dim = parsed
        .max_dimension
        .unwrap_or(cfg.max_snapshot_dimension)
        .clamp(160, cfg.max_snapshot_dimension);
    let max_bytes = parsed
        .max_bytes
        .unwrap_or(cfg.max_snapshot_bytes)
        .clamp(TIMELINE_FRAME_MIN_BYTES, cfg.max_snapshot_bytes);
    let permit = mcp_snapshot::verify_camera_privacy_fail_closed(ctx.state, &camera)
        .map_err(ToolError::from_control)?;
    let catalog = event_search_catalog(ctx.state).map_err(ToolError::from_control)?;
    let frame = extract_single_frame(
        catalog,
        &catalog_stream,
        parsed.timestamp_ms,
        tolerance_ms,
        parsed.prefer_keyframe,
        max_dim,
        max_bytes,
        ctx.deadline,
    )?
    .ok_or_else(|| {
        ToolError::from_control(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "no recorded frame was found within the requested timestamp tolerance",
        ))
    })?;
    if permit.deliver(|| ()).is_none() {
        return Err(ToolError::from_control(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera privacy changed during timeline frame extraction",
        )));
    }
    ctx.audit("mcp_get_timeline_frame", Some(&camera.info.id), "success");
    let encoded = BASE64_STANDARD.encode(&frame.jpeg);
    let metadata = json!({
        "camera_id": camera.info.id,
        "stream": stream_label,
        "requested_timestamp_ms": frame.requested_ms,
        "actual_timestamp_ms": frame.actual_ms,
        "recording_id": frame.recording_id,
        "codec": frame.codec,
        "width": frame.width,
        "height": frame.height,
        "bytes": frame.jpeg.len(),
        "privacy_mask_mode": "camera_hardware_only",
    });
    Ok(ToolCallResult {
        content: vec![
            ToolContent::Image {
                data: encoded,
                mime_type: "image/jpeg".to_owned(),
            },
            ToolContent::Text {
                text: metadata.to_string(),
            },
        ],
        structured_content: Some(metadata),
        is_error: false,
    })
}

/// Samples up to `[mcp].max_timeline_sample_frames` downscaled JPEG frames across a recorded window.
pub(super) fn tool_sample_timeline_frames(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: SampleTimelineFramesArgs =
        parse_args(&args, "sample_timeline_frames").map_err(ToolError::from_control)?;
    let (camera, stream_label, catalog_stream) =
        authorize_timeline_read(ctx, &parsed.camera_id, parsed.stream.as_deref())?;
    let cfg = ctx.state.mcp.config();
    let count = validate_sample_request(&parsed, cfg.max_timeline_sample_frames)
        .map_err(ToolError::from_control)?;
    let tolerance_ms = validate_tolerance(parsed.tolerance_ms).map_err(ToolError::from_control)?;
    let max_dim = parsed
        .max_dimension
        .unwrap_or_else(|| cfg.max_snapshot_dimension.min(640))
        .clamp(160, cfg.max_snapshot_dimension);
    let per_frame_budget = (cfg.max_snapshot_bytes / count as usize).max(TIMELINE_FRAME_MIN_BYTES);
    let permit = mcp_snapshot::verify_camera_privacy_fail_closed(ctx.state, &camera)
        .map_err(ToolError::from_control)?;
    let targets = compute_sample_targets(parsed.start_ms, parsed.end_ms, count);
    let catalog = event_search_catalog(ctx.state).map_err(ToolError::from_control)?;
    let (frames, missing_targets_ms) = extract_sampled_frames(
        catalog,
        &catalog_stream,
        parsed.start_ms,
        parsed.end_ms,
        &targets,
        tolerance_ms,
        parsed.prefer_keyframe,
        max_dim,
        per_frame_budget,
        cfg.max_snapshot_bytes,
        ctx.deadline,
    )?;
    if permit.deliver(|| ()).is_none() {
        return Err(ToolError::from_control(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera privacy changed during timeline frame sampling",
        )));
    }
    ctx.audit(
        "mcp_sample_timeline_frames",
        Some(&camera.info.id),
        "success",
    );
    Ok(build_sampled_frames_result(
        &camera.info.id,
        &stream_label,
        parsed.start_ms,
        parsed.end_ms,
        frames,
        missing_targets_ms,
    ))
}

/// Lists catalog recording segments for one authorized camera over a bounded time window.
pub(super) fn tool_list_recording_segments(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ListRecordingSegmentsArgs =
        parse_args(&args, "list_recording_segments").map_err(ToolError::from_control)?;
    let camera = authorize_camera_read(ctx, &parsed.camera_id)?;
    let limit = validate_segment_limit(parsed.limit, parsed.include_codec_info)
        .map_err(ToolError::from_control)?;
    let stream_filter =
        parse_optional_stream(parsed.stream.as_deref()).map_err(ToolError::from_control)?;
    let (start_ms, end_ms, cursor) = resolve_segment_window_and_cursor(
        ctx.state,
        &camera.info.id,
        stream_filter.as_deref(),
        parsed.start_ms,
        parsed.end_ms,
        parsed.page_token.as_deref(),
    )
    .map_err(ToolError::from_control)?;
    let stream_ids = segment_catalog_stream_ids(&camera, stream_filter.as_deref());
    let catalog = event_search_catalog(ctx.state).map_err(ToolError::from_control)?;
    let page = catalog
        .list_recording_segments(RecordingSegmentQuery {
            source_id: camera.info.id.clone(),
            logical_stream_id: stream_filter.clone(),
            stream_ids,
            start_ms,
            end_ms,
            after_started_at_ms: cursor.as_ref().map(|(ms, _)| *ms),
            after_id: cursor.map(|(_, id)| id),
            limit,
        })
        .map_err(|error| {
            ToolError::internal(format!("failed to list recording segments: {error}"))
        })?;
    let next_page_token = seal_segment_page_token(
        ctx.state,
        &camera.info.id,
        stream_filter,
        start_ms,
        end_ms,
        page.next_cursor,
    )
    .map_err(ToolError::from_control)?;
    let segments = page
        .segments
        .into_iter()
        .map(|seg| segment_record_json(seg, parsed.include_codec_info))
        .collect::<Vec<_>>();
    ctx.audit(
        "mcp_list_recording_segments",
        Some(&camera.info.id),
        "success",
    );
    Ok(ToolCallResult::json(json!({
        "camera_id": camera.info.id,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "limit": limit,
        "count": segments.len(),
        "next_page_token": next_page_token,
        "segments": segments,
    })))
}

/// Lists export jobs owned by the caller across authorized cameras.
pub(super) fn tool_list_exports(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ListExportsArgs =
        parse_args(&args, "list_exports").map_err(ToolError::from_control)?;
    let limit = parsed.limit.unwrap_or(EXPORT_LIST_LIMIT_DEFAULT);
    if !(1..=EXPORT_LIST_LIMIT_MAX).contains(&limit) {
        return Err(ToolError::invalid_params("limit must be between 1 and 100"));
    }
    let access = camera_access::for_principal(ctx.state, &ctx.identity.principal)
        .map_err(ToolError::from_control)?;
    let filter_camera = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if let Some(camera_id) = filter_camera {
        camera_access::require_camera(&access, camera_id).map_err(ToolError::from_control)?;
    }
    let status_filter =
        parse_export_status_filter(parsed.status.as_deref()).map_err(ToolError::from_control)?;
    export_storage::history::expire(ctx.state);
    let requester = ctx.identity.principal.id();
    let jobs = export_jobs(ctx.state, &requester)
        .into_iter()
        .filter(|job| access.allows(&job.source_id))
        .filter(|job| filter_camera.is_none_or(|cam| job.source_id == cam))
        .filter(|job| status_filter.is_none_or(|status| job.status == status as i32))
        .take(limit)
        .map(export_job_json)
        .collect::<Vec<_>>();
    ctx.audit("mcp_list_exports", filter_camera, "success");
    Ok(ToolCallResult::json(json!({
        "limit": limit,
        "count": jobs.len(),
        "exports": jobs,
    })))
}

/// Returns status and SHA-256 provenance for one export job owned by the caller.
pub(super) fn tool_get_export_status(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ExportIdArgs =
        parse_args(&args, "get_export_status").map_err(ToolError::from_control)?;
    validate_export_job_id(&parsed.export_id).map_err(ToolError::from_control)?;
    export_storage::history::expire(ctx.state);
    let requester = ctx.identity.principal.id();
    let job =
        export_job(ctx.state, &requester, &parsed.export_id).map_err(ToolError::from_control)?;
    let access = camera_access::for_principal(ctx.state, &ctx.identity.principal)
        .map_err(ToolError::from_control)?;
    camera_access::require_camera(&access, &job.source_id).map_err(ToolError::from_control)?;
    ctx.audit("mcp_get_export_status", Some(&job.job_id), "success");
    Ok(ToolCallResult::json(export_job_json(job)))
}

/// Starts a standalone MP4 clip export under `[mcp].allow_data_management`.
pub(super) fn tool_create_clip_export(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: CreateClipExportArgs =
        parse_args(&args, "create_clip_export").map_err(ToolError::from_control)?;
    let camera_id = parsed.camera_id.trim().to_owned();
    ctx.require_data_management(std::slice::from_ref(&camera_id))?;
    let camera = authorize_camera_read(ctx, &camera_id)?;
    let stream =
        parse_required_stream(parsed.stream.as_deref()).map_err(ToolError::from_control)?;
    if parsed.start_ms >= parsed.end_ms {
        return Err(ToolError::invalid_params("start_ms must precede end_ms"));
    }
    let _permit =
        derived_media_permit(ctx.state, &camera.info.id, 409).map_err(ToolError::from_control)?;
    let job_id = resolve_export_job_id(parsed.export_id).map_err(ToolError::from_control)?;
    let request = proto::CreateExportJob {
        job_id,
        source_id: camera.info.id,
        stream_id: stream,
        start_time: Some(millis_timestamp(parsed.start_ms)),
        end_time: Some(millis_timestamp(parsed.end_ms)),
        allow_partial: parsed.allow_partial,
        burn_in_timestamp: parsed.burn_in_timestamp,
        event_seed: None,
        guest_range_preparation: None,
        timelapse: None,
    };
    let requester = ctx.identity.principal.id();
    let job = export_storage::creation::create_with_owner(
        ctx.state,
        &requester,
        None,
        request,
        TimingSource::Configured,
    )
    .map_err(ToolError::from_control)?;
    ctx.audit("mcp_create_clip_export", Some(&job.job_id), "success");
    Ok(ToolCallResult::json(export_job_json(job)))
}

/// Previews or starts a silent timelapse MP4 export under `[mcp].allow_data_management`.
pub(super) fn tool_create_timelapse_export(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: CreateTimelapseExportArgs =
        parse_args(&args, "create_timelapse_export").map_err(ToolError::from_control)?;
    let camera_id = parsed.camera_id.trim().to_owned();
    if parsed.preview_only {
        ctx.require_data_management_read(std::slice::from_ref(&camera_id))?;
    } else {
        ctx.require_data_management(std::slice::from_ref(&camera_id))?;
    }
    let camera = authorize_camera_read(ctx, &camera_id)?;
    let stream =
        parse_required_stream(parsed.stream.as_deref()).map_err(ToolError::from_control)?;
    if parsed.start_ms >= parsed.end_ms {
        return Err(ToolError::invalid_params("start_ms must precede end_ms"));
    }
    let _permit =
        derived_media_permit(ctx.state, &camera.info.id, 409).map_err(ToolError::from_control)?;
    let (cadence, proto_cadence) =
        parse_timelapse_cadence(parsed.interval_ms, parsed.target_sample_count)
            .map_err(ToolError::from_control)?;
    if parsed.preview_only {
        return preview_timelapse_export(ctx, &camera, &stream, &parsed, cadence);
    }
    let job_id = resolve_export_job_id(parsed.export_id).map_err(ToolError::from_control)?;
    let request = proto::CreateExportJob {
        job_id,
        source_id: camera.info.id,
        stream_id: stream,
        start_time: Some(millis_timestamp(parsed.start_ms)),
        end_time: Some(millis_timestamp(parsed.end_ms)),
        allow_partial: parsed.allow_partial,
        burn_in_timestamp: false,
        event_seed: None,
        guest_range_preparation: None,
        timelapse: Some(proto::TimelapseExportOptions {
            cadence: Some(proto_cadence),
            tolerance: parsed.tolerance_ms.map(ms_to_proto_duration),
            output_fps: parsed.output_fps,
            max_width: parsed.max_width,
            max_height: parsed.max_height,
            timestamp_overlay: parsed.timestamp_overlay,
            confirmed_expensive: parsed.confirmed_expensive,
            expected_source_fingerprint: parsed.expected_source_fingerprint,
        }),
    };
    let requester = ctx.identity.principal.id();
    let job = export_storage::creation::create_with_owner(
        ctx.state,
        &requester,
        None,
        request,
        TimingSource::Configured,
    )
    .map_err(ToolError::from_control)?;
    ctx.audit("mcp_create_timelapse_export", Some(&job.job_id), "success");
    Ok(ToolCallResult::json(export_job_json(job)))
}

/// Cancels a running export job owned by the caller under `[mcp].allow_data_management`.
pub(super) fn tool_cancel_export(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ExportIdArgs =
        parse_args(&args, "cancel_export").map_err(ToolError::from_control)?;
    validate_export_job_id(&parsed.export_id).map_err(ToolError::from_control)?;
    let requester = ctx.identity.principal.id();
    let existing =
        export_job(ctx.state, &requester, &parsed.export_id).map_err(ToolError::from_control)?;
    ctx.require_data_management(std::slice::from_ref(&existing.source_id))?;
    let cancelled = cancel_export_job(ctx.state, &requester, &parsed.export_id)
        .map_err(ToolError::from_control)?;
    ctx.audit("mcp_cancel_export", Some(&cancelled.job_id), "success");
    Ok(ToolCallResult::json(export_job_json(cancelled)))
}

/// Permanently deletes a completed/failed/cancelled unshared export job under `[mcp].allow_data_management`.
pub(super) fn tool_delete_export(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ExportIdArgs =
        parse_args(&args, "delete_export").map_err(ToolError::from_control)?;
    validate_export_job_id(&parsed.export_id).map_err(ToolError::from_control)?;
    let requester = ctx.identity.principal.id();
    let existing =
        export_job(ctx.state, &requester, &parsed.export_id).map_err(ToolError::from_control)?;
    ctx.require_data_management(std::slice::from_ref(&existing.source_id))?;
    let deleted =
        export_storage::history::delete_export_job(ctx.state, &requester, &parsed.export_id)
            .map_err(ToolError::from_control)?;
    ctx.audit("mcp_delete_export", Some(&deleted.job_id), "success");
    Ok(ToolCallResult::json(json!({
        "deleted": true,
        "export_id": deleted.job_id,
        "camera_id": deleted.source_id,
        "previous_status": export_status_label(deleted.status),
    })))
}

/// Reads one bounded base64 chunk of a ready export file or timelapse manifest for `pull-export`.
pub(super) fn tool_read_export_chunk(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ReadExportChunkArgs =
        parse_args(&args, "read_export_chunk").map_err(ToolError::from_control)?;
    validate_export_job_id(&parsed.export_id).map_err(ToolError::from_control)?;
    let length = parsed.length.unwrap_or(EXPORT_CHUNK_LENGTH_DEFAULT);
    if !(EXPORT_CHUNK_LENGTH_MIN..=EXPORT_CHUNK_LENGTH_MAX).contains(&length) {
        return Err(ToolError::invalid_params(
            "length must be between 1 and 131072 bytes",
        ));
    }
    let artifact =
        parse_export_artifact(parsed.artifact.as_deref()).map_err(ToolError::from_control)?;
    export_storage::history::expire(ctx.state);
    let requester = ctx.identity.principal.id();
    let existing =
        export_job(ctx.state, &requester, &parsed.export_id).map_err(ToolError::from_control)?;
    ctx.require_data_management_read(std::slice::from_ref(&existing.source_id))?;
    ctx.check_deadline()?;
    let chunk = export_storage::download::read_export_chunk(
        ctx.state,
        &ctx.identity.principal,
        &parsed.export_id,
        artifact,
        parsed.offset,
        length,
    )
    .map_err(ToolError::from_control)?;
    if parsed.offset == 0 {
        ctx.audit("mcp_read_export_chunk", Some(&chunk.export_id), "success");
    }
    Ok(ToolCallResult::json(json!({
        "export_id": chunk.export_id,
        "camera_id": chunk.camera_id,
        "artifact": chunk.artifact,
        "file_name": chunk.file_name,
        "sha256": chunk.sha256,
        "total_bytes": chunk.total_bytes,
        "offset": chunk.offset,
        "length": chunk.bytes_read,
        "bytes_read": chunk.bytes_read,
        "next_offset": chunk.next_offset,
        "eof": chunk.eof,
        "encoding": "base64",
        "data": BASE64_STANDARD.encode(&chunk.bytes),
    })))
}

fn authorize_timeline_read(
    ctx: &McpContext<'_>,
    camera_id: &str,
    stream: Option<&str>,
) -> Result<(CameraEntry, String, String), ToolError> {
    if !ctx.snapshots_allowed() {
        return Err(ToolError::forbidden(
            "MCP snapshot and timeline frame tools are disabled by server configuration ([mcp].allow_snapshots = false)",
        ));
    }
    if ctx.state.maintenance_active.load(Ordering::Acquire) {
        return Err(ToolError::from_control(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "timeline frame inspection is unavailable while recording maintenance is active",
        )));
    }
    let camera = authorize_camera_read(ctx, camera_id)?;
    let stream_label = parse_required_stream(stream).map_err(ToolError::from_control)?;
    let catalog_stream = recording_stream_id(&camera, &stream_label);
    let min_interval = ctx.state.mcp.config().snapshot_min_interval_seconds;
    ctx.state
        .mcp
        .snapshot_limiter()
        .check_and_record(&camera.info.id, min_interval, Instant::now())
        .map_err(ToolError::from_control)?;
    Ok((camera, stream_label, catalog_stream))
}

fn authorize_camera_read(
    ctx: &McpContext<'_>,
    raw_camera_id: &str,
) -> Result<CameraEntry, ToolError> {
    let camera_id = raw_camera_id.trim();
    if camera_id.is_empty() {
        return Err(ToolError::invalid_params("camera_id is required"));
    }
    let access = camera_access::for_principal(ctx.state, &ctx.identity.principal)
        .map_err(ToolError::from_control)?;
    camera_access::require_camera(&access, camera_id).map_err(ToolError::from_control)?;
    ctx.state.camera(camera_id).ok_or_else(|| {
        ToolError::from_control(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "camera was not found",
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn extract_single_frame(
    catalog: &RecordingCatalogHandle,
    catalog_stream: &str,
    target_ms: i64,
    tolerance_ms: i64,
    prefer_keyframe: bool,
    max_dim: u32,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Option<DecodedTimelineFrame>, ToolError> {
    let start_ms = target_ms.saturating_sub(tolerance_ms);
    let end_ms = target_ms.saturating_add(tolerance_ms).saturating_add(1);
    let lookup = catalog
        .timelapse_lookup(catalog_stream, start_ms, end_ms, &[target_ms], tolerance_ms)
        .map_err(|error| {
            ToolError::internal(format!("failed to look up recorded fragment: {error}"))
        })?;
    let Some(candidate) = lookup.candidates.into_iter().flatten().next() else {
        return Ok(None);
    };
    decode_candidate_frame(
        catalog,
        &candidate.fragment,
        target_ms,
        tolerance_ms,
        prefer_keyframe,
        max_dim,
        max_bytes,
        deadline,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_sampled_frames(
    catalog: &RecordingCatalogHandle,
    catalog_stream: &str,
    start_ms: i64,
    end_ms: i64,
    targets: &[i64],
    tolerance_ms: i64,
    prefer_keyframe: bool,
    max_dim: u32,
    per_frame_budget: usize,
    total_budget: usize,
    deadline: Instant,
) -> Result<(Vec<DecodedTimelineFrame>, Vec<i64>), ToolError> {
    let lookup_start = start_ms.saturating_sub(tolerance_ms);
    let lookup_end = end_ms.saturating_add(tolerance_ms).saturating_add(1);
    let lookup = catalog
        .timelapse_lookup(
            catalog_stream,
            lookup_start,
            lookup_end,
            targets,
            tolerance_ms,
        )
        .map_err(|error| {
            ToolError::internal(format!("failed to look up recorded fragments: {error}"))
        })?;
    let mut frames = Vec::with_capacity(targets.len());
    let mut missing = Vec::new();
    let mut total_bytes = 0usize;
    for (idx, &target_ms) in targets.iter().enumerate() {
        let Some(candidate) = lookup.candidates.get(idx).and_then(Option::as_ref) else {
            missing.push(target_ms);
            continue;
        };
        let remaining_budget = total_budget.saturating_sub(total_bytes);
        if remaining_budget < TIMELINE_FRAME_MIN_BYTES {
            missing.push(target_ms);
            continue;
        }
        let budget = per_frame_budget.min(remaining_budget);
        match decode_candidate_frame(
            catalog,
            &candidate.fragment,
            target_ms,
            tolerance_ms,
            prefer_keyframe,
            max_dim,
            budget,
            deadline,
        )? {
            Some(frame) => {
                total_bytes = total_bytes.saturating_add(frame.jpeg.len());
                frames.push(frame);
            }
            None => missing.push(target_ms),
        }
    }
    Ok((frames, missing))
}

#[allow(clippy::too_many_arguments)]
fn decode_candidate_frame(
    catalog: &RecordingCatalogHandle,
    fragment: &CatalogMediaFragment,
    target_ms: i64,
    tolerance_ms: i64,
    prefer_keyframe: bool,
    max_dim: u32,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Option<DecodedTimelineFrame>, ToolError> {
    let cancel = AtomicBool::new(false);
    let _lease = catalog
        .lease_media_fragments(std::slice::from_ref(fragment))
        .map_err(|error| {
            ToolError::internal(format!("failed to lease recorded fragment: {error}"))
        })?;
    let Ok(indexed) = media::index_fragment_metadata(fragment, deadline, &cancel) else {
        return Ok(None);
    };
    let Some(picture) = pick_picture(
        &indexed.fragment.pictures,
        target_ms,
        tolerance_ms,
        prefer_keyframe,
    ) else {
        return Ok(None);
    };
    let (raw_w, raw_h) = mcp_snapshot::scaled_dimensions_for_box(
        indexed.width.max(2),
        indexed.height.max(2),
        max_dim,
        max_dim,
    );
    let out_w = (raw_w & !1).max(2);
    let out_h = (raw_h & !1).max(2);
    let actual_time_ns = media::picture_time_ns(picture);
    let actual_ms = i64::try_from(actual_time_ns.div_euclid(1_000_000)).unwrap_or(target_ms);
    let sample = TimelapseSample {
        index: 0,
        requested_time_ms: target_ms,
        actual_time_ms: actual_ms,
        actual_time_ns,
        source_ticks: None,
        source_timescale: None,
        recording_id: fragment.recording_id.clone(),
        fragment_sequence: fragment.sequence,
        sample_ordinal: picture.ordinal,
        codec: indexed.codec.clone(),
        width: indexed.width,
        height: indexed.height,
        random_access: picture.sync,
        encoded_bytes: picture.size,
        fragment_fingerprint: indexed.fragment.fingerprint,
        sample_token: Vec::new(),
        fragment: fragment.clone(),
    };
    let rgb = timelapse_encoder::decode_sample_rgb24_frame(
        catalog, &sample, out_w, out_h, deadline, &cancel,
    )
    .map_err(|error| ToolError::internal(format!("failed to decode recorded frame: {error}")))?;
    let image = RgbFrame::from_raw(out_w, out_h, rgb)
        .ok_or_else(|| ToolError::internal("decoded timeline frame dimensions mismatch"))?;
    let jpeg =
        mcp_snapshot::encode_within_budget(&image, max_bytes).map_err(ToolError::from_control)?;
    Ok(Some(DecodedTimelineFrame {
        requested_ms: target_ms,
        actual_ms,
        recording_id: fragment.recording_id.clone(),
        codec: indexed.codec,
        width: out_w,
        height: out_h,
        jpeg,
    }))
}

fn pick_picture(
    pictures: &[crate::storage::sample_index::Picture],
    target_ms: i64,
    tolerance_ms: i64,
    prefer_keyframe: bool,
) -> Option<&crate::storage::sample_index::Picture> {
    let target_ns = i128::from(target_ms) * 1_000_000;
    let tol_ns = i128::from(tolerance_ms) * 1_000_000;
    let in_window = |pic: &&crate::storage::sample_index::Picture| {
        (media::picture_time_ns(pic) - target_ns).abs() <= tol_ns
    };
    let distance = |pic: &&crate::storage::sample_index::Picture| {
        ((media::picture_time_ns(pic) - target_ns).abs(), pic.ordinal)
    };
    if prefer_keyframe
        && let Some(sync_pic) = pictures
            .iter()
            .filter(|pic| pic.sync)
            .filter(in_window)
            .min_by_key(distance)
    {
        return Some(sync_pic);
    }
    pictures.iter().filter(in_window).min_by_key(distance)
}

fn build_sampled_frames_result(
    camera_id: &str,
    stream: &str,
    start_ms: i64,
    end_ms: i64,
    frames: Vec<DecodedTimelineFrame>,
    missing_targets_ms: Vec<i64>,
) -> ToolCallResult {
    let mut content = Vec::with_capacity(frames.len() + 1);
    let mut frame_meta = Vec::with_capacity(frames.len());
    for (index, frame) in frames.into_iter().enumerate() {
        content.push(ToolContent::Image {
            data: BASE64_STANDARD.encode(&frame.jpeg),
            mime_type: "image/jpeg".to_owned(),
        });
        frame_meta.push(json!({
            "index": index,
            "requested_timestamp_ms": frame.requested_ms,
            "actual_timestamp_ms": frame.actual_ms,
            "recording_id": frame.recording_id,
            "codec": frame.codec,
            "width": frame.width,
            "height": frame.height,
            "bytes": frame.jpeg.len(),
        }));
    }
    let metadata = json!({
        "camera_id": camera_id,
        "stream": stream,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "frame_count": frame_meta.len(),
        "missing_targets_ms": missing_targets_ms,
        "privacy_mask_mode": "camera_hardware_only",
        "frames": frame_meta,
    });
    content.push(ToolContent::Text {
        text: metadata.to_string(),
    });
    ToolCallResult {
        content,
        structured_content: Some(metadata),
        is_error: false,
    }
}

fn preview_timelapse_export(
    ctx: &McpContext<'_>,
    camera: &CameraEntry,
    stream: &str,
    parsed: &CreateTimelapseExportArgs,
    cadence: TimelapseCadence,
) -> Result<ToolCallResult, ToolError> {
    let catalog = event_search_catalog(ctx.state).map_err(ToolError::from_control)?;
    let cancel = AtomicBool::new(false);
    let encoder_available = ctx.state.timelapse.encoder_available();
    let plan_request = TimelapsePlanRequest {
        source_id: camera.info.id.clone(),
        stream_id: stream.to_owned(),
        catalog_stream_id: recording_stream_id(camera, stream),
        start_ms: parsed.start_ms,
        end_ms: parsed.end_ms,
        cadence,
        tolerance_ms: parsed
            .tolerance_ms
            .and_then(|ms| i64::try_from(ms).ok())
            .unwrap_or(DEFAULT_TOLERANCE_MS),
        include_open_recordings: false,
        privacy_intervals: Vec::new(),
        output_preview: TimelapseOutputPreview {
            output_fps: parsed.output_fps,
            max_width: parsed.max_width,
            max_height: parsed.max_height,
            timestamp_overlay: parsed.timestamp_overlay,
        },
        site_timezone: server_timelapse::camera_site_timezone(ctx.state, &camera.info.id),
        encoder_available,
    };
    let deadline = ctx
        .deadline
        .min(Instant::now() + Duration::from_secs(TIMELAPSE_PREVIEW_DEADLINE_SECS));
    let plan = plan_timelapse(catalog, &plan_request, deadline, &cancel)
        .map_err(|error| ToolError::invalid_params(error.to_string()))?;
    ctx.audit(
        "mcp_preview_timelapse_export",
        Some(&camera.info.id),
        "success",
    );
    Ok(ToolCallResult::json(json!({
        "preview_only": true,
        "camera_id": camera.info.id,
        "stream": stream,
        "start_ms": parsed.start_ms,
        "end_ms": parsed.end_ms,
        "source_fingerprint": plan.source_fingerprint,
        "sample_count": plan.estimate.sample_count,
        "gap_count": plan.estimate.gap_count,
        "gap_duration_ms": plan.estimate.gap_duration_ms,
        "output_fps": parsed.output_fps,
        "output_duration_ms": plan.estimate.output_duration_ms,
        "estimated_source_bytes": plan.estimate.estimated_source_bytes,
        "estimated_output_bytes": plan.estimate.estimated_output_bytes,
        "requires_confirmation": plan.estimate.requires_confirmation,
        "encoder_available": plan.estimate.encoder_available,
    })))
}

fn validate_tolerance(raw: Option<i64>) -> Result<i64, ControlCommandError> {
    let tol = raw.unwrap_or(TIMELINE_TOLERANCE_DEFAULT_MS);
    if !(0..=TIMELINE_TOLERANCE_MAX_MS).contains(&tol) {
        return Err(invalid("tolerance_ms must be between 0 and 60000"));
    }
    Ok(tol)
}

fn validate_sample_request(
    parsed: &SampleTimelineFramesArgs,
    max_frames: u32,
) -> Result<u32, ControlCommandError> {
    if parsed.start_ms >= parsed.end_ms {
        return Err(invalid("start_ms must precede end_ms"));
    }
    if parsed.end_ms.saturating_sub(parsed.start_ms) > TIMELINE_SAMPLE_WINDOW_MAX_MS {
        return Err(invalid("timeline sampling window cannot exceed 24 hours"));
    }
    let count = parsed
        .count
        .unwrap_or_else(|| TIMELINE_SAMPLE_COUNT_DEFAULT.min(max_frames));
    if count == 0 || count > max_frames {
        return Err(invalid(&format!(
            "count must be between 1 and {max_frames} ([mcp].max_timeline_sample_frames)"
        )));
    }
    Ok(count)
}

fn compute_sample_targets(start_ms: i64, end_ms: i64, count: u32) -> Vec<i64> {
    if count <= 1 {
        return vec![start_ms + (end_ms - start_ms) / 2];
    }
    let span = i128::from(end_ms) - i128::from(start_ms);
    let denom = i128::from(count);
    (0..count)
        .map(|idx| {
            let offset = (span * (2 * i128::from(idx) + 1)) / (2 * denom);
            start_ms.saturating_add(i64::try_from(offset).unwrap_or(0))
        })
        .collect()
}

fn validate_segment_limit(
    raw: Option<usize>,
    include_codec_info: bool,
) -> Result<usize, ControlCommandError> {
    let default_limit = if include_codec_info {
        SEGMENT_CODEC_LIMIT_MAX
    } else {
        SEGMENT_LIMIT_DEFAULT
    };
    let limit = raw.unwrap_or(default_limit);
    if !(1..=SEGMENT_LIMIT_MAX).contains(&limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    if include_codec_info && limit > SEGMENT_CODEC_LIMIT_MAX {
        return Err(invalid(
            "include_codec_info requires limit between 1 and 20",
        ));
    }
    Ok(limit)
}

type SegmentWindowCursor = (i64, i64, Option<(i64, String)>);

fn resolve_segment_window_and_cursor(
    state: &ServerState,
    camera_id: &str,
    stream: Option<&str>,
    explicit_start_ms: Option<i64>,
    explicit_end_ms: Option<i64>,
    raw_token: Option<&str>,
) -> Result<SegmentWindowCursor, ControlCommandError> {
    if let Some(token) = raw_token.map(str::trim).filter(|t| !t.is_empty()) {
        if token.len() > SEGMENT_PAGE_TOKEN_BYTES_MAX {
            return Err(invalid("recording segments page_token exceeds size limit"));
        }
        let unsealed = open_event_page_token(state, token)?;
        let parsed: SegmentPageCursor = serde_json::from_str(&unsealed)
            .map_err(|_| invalid("recording segments page_token is malformed"))?;
        if parsed.v != 1 || parsed.camera_id != camera_id || parsed.stream.as_deref() != stream {
            return Err(invalid(
                "recording segments page_token does not match this camera or stream",
            ));
        }
        if explicit_start_ms.is_some_and(|s| s != parsed.start_ms)
            || explicit_end_ms.is_some_and(|e| e != parsed.end_ms)
        {
            return Err(invalid(
                "start_ms and end_ms must match the window sealed in page_token",
            ));
        }
        return Ok((
            parsed.start_ms,
            parsed.end_ms,
            Some((parsed.after_started_at_ms, parsed.after_id)),
        ));
    }
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let end_ms = explicit_end_ms.unwrap_or(now_ms);
    let start_ms =
        explicit_start_ms.unwrap_or_else(|| end_ms.saturating_sub(SEGMENT_WINDOW_DEFAULT_MS));
    if start_ms >= end_ms {
        return Err(invalid("start_ms must precede end_ms"));
    }
    if end_ms.saturating_sub(start_ms) > SEGMENT_WINDOW_MAX_MS {
        return Err(invalid("recording segments window cannot exceed 31 days"));
    }
    Ok((start_ms, end_ms, None))
}

fn seal_segment_page_token(
    state: &ServerState,
    camera_id: &str,
    stream: Option<String>,
    start_ms: i64,
    end_ms: i64,
    next_cursor: Option<(i64, String)>,
) -> Result<Option<String>, ControlCommandError> {
    let Some((after_started_at_ms, after_id)) = next_cursor else {
        return Ok(None);
    };
    let payload = serde_json::to_string(&SegmentPageCursor {
        v: 1,
        camera_id: camera_id.to_owned(),
        stream,
        start_ms,
        end_ms,
        after_started_at_ms,
        after_id,
    })
    .map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "failed to encode recording segment cursor",
        )
    })?;
    seal_event_page_token(state, payload).map(Some)
}

fn segment_catalog_stream_ids(camera: &CameraEntry, stream: Option<&str>) -> Vec<String> {
    stream.map_or_else(
        || {
            vec![
                recording_stream_id(camera, "main"),
                recording_stream_id(camera, "sub"),
            ]
        },
        |logical| vec![recording_stream_id(camera, logical)],
    )
}

fn segment_record_json(seg: RecordingSegmentRecord, include_codec_info: bool) -> Value {
    let duration_ms = seg
        .ended_at_ms
        .map(|end| end.saturating_sub(seg.started_at_ms).max(0));
    let mut item = json!({
        "recording_id": seg.recording_id,
        "camera_id": seg.source_id,
        "stream": seg.logical_stream_id,
        "catalog_stream_id": seg.stream_id,
        "started_at_ms": seg.started_at_ms,
        "ended_at_ms": seg.ended_at_ms,
        "duration_ms": duration_ms,
        "size_bytes": seg.file_bytes,
        "active": !seg.finalized,
        "finalized": seg.finalized,
        "protected": seg.protected,
        "pinned": seg.pinned,
        "cleanup_pending": seg.cleanup_pending,
        "archive_state": seg.archive_state,
        "archive_target_id": seg.archive_target_id,
        "local_evicted": seg.local_evicted,
    });
    if include_codec_info
        && !seg.local_evicted
        && let Some((codec, width, height)) =
            media::probe_init_video_format(Path::new(&seg.path), seg.init_offset, seg.init_len)
    {
        item["codec"] = Value::String(codec);
        item["width"] = Value::from(width);
        item["height"] = Value::from(height);
    }
    item
}

fn export_job_json(job: proto::ExportJob) -> Value {
    let missing_ranges = job
        .missing_ranges
        .iter()
        .map(|range| {
            json!({
                "start_ms": range.start_time.as_ref().and_then(timestamp_ms),
                "end_ms": range.end_time.as_ref().and_then(timestamp_ms),
            })
        })
        .collect::<Vec<_>>();
    let timelapse = job.timelapse.as_ref().map(|tl| {
        json!({
            "sample_count": tl.sample_count,
            "gap_count": tl.gap_count,
            "output_duration_ms": tl.output_duration_ms,
            "output_width": tl.output_width,
            "output_height": tl.output_height,
            "silent": tl.silent,
            "source_fingerprint": tl.source_fingerprint,
            "manifest_file_name": tl.manifest_file_name,
            "manifest_sha256": tl.manifest_sha256,
        })
    });
    json!({
        "export_id": job.job_id,
        "camera_id": job.source_id,
        "stream": job.stream_id,
        "status": export_status_label(job.status),
        "progress_per_mille": job.progress_per_mille,
        "requested_start_ms": job.requested_start_time.as_ref().and_then(timestamp_ms),
        "requested_end_ms": job.requested_end_time.as_ref().and_then(timestamp_ms),
        "aligned_start_ms": job.aligned_start_time.as_ref().and_then(timestamp_ms),
        "bytes_written": job.bytes_written,
        "estimated_bytes": job.estimated_bytes,
        "file_name": job.file_name,
        "sha256": job.sha256,
        "expires_at_ms": job.expires_at.as_ref().and_then(timestamp_ms),
        "missing_ranges": missing_ranges,
        "error": job.error,
        "retryable": job.retryable,
        "burn_in_timestamp": job.burn_in_timestamp,
        "timelapse": timelapse,
    })
}

fn export_status_label(raw: i32) -> &'static str {
    match proto::ExportJobStatus::try_from(raw) {
        Ok(proto::ExportJobStatus::Running) => "running",
        Ok(proto::ExportJobStatus::Ready) => "ready",
        Ok(proto::ExportJobStatus::Failed) => "failed",
        Ok(proto::ExportJobStatus::Cancelled) => "cancelled",
        Ok(proto::ExportJobStatus::Expired) => "expired",
        _ => "unspecified",
    }
}

fn parse_export_status_filter(
    raw: Option<&str>,
) -> Result<Option<proto::ExportJobStatus>, ControlCommandError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("running") => Ok(Some(proto::ExportJobStatus::Running)),
        Some("ready") => Ok(Some(proto::ExportJobStatus::Ready)),
        Some("failed") => Ok(Some(proto::ExportJobStatus::Failed)),
        Some("cancelled") => Ok(Some(proto::ExportJobStatus::Cancelled)),
        Some("expired") => Ok(Some(proto::ExportJobStatus::Expired)),
        Some(_) => Err(invalid(
            "status must be running, ready, failed, cancelled, or expired",
        )),
    }
}

fn parse_export_artifact(
    raw: Option<&str>,
) -> Result<proto::ExportArtifactKind, ControlCommandError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("media") => Ok(proto::ExportArtifactKind::Media),
        Some("manifest") => Ok(proto::ExportArtifactKind::Manifest),
        Some(_) => Err(invalid("artifact must be media or manifest")),
    }
}

fn parse_optional_stream(raw: Option<&str>) -> Result<Option<String>, ControlCommandError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some("main") => Ok(Some("main".to_owned())),
        Some("sub") => Ok(Some("sub".to_owned())),
        Some(_) => Err(invalid("stream must be main or sub")),
    }
}

fn parse_required_stream(raw: Option<&str>) -> Result<String, ControlCommandError> {
    Ok(parse_optional_stream(raw)?.unwrap_or_else(|| "main".to_owned()))
}

fn resolve_export_job_id(explicit: Option<String>) -> Result<String, ControlCommandError> {
    match explicit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            validate_export_job_id(id)?;
            Ok(id.to_owned())
        }
        None => Ok(format!("mcp-exp-{}", uuid::Uuid::new_v4().simple())),
    }
}

fn parse_timelapse_cadence(
    interval_ms: Option<u64>,
    target_sample_count: Option<u32>,
) -> Result<(TimelapseCadence, proto::timelapse_export_options::Cadence), ControlCommandError> {
    match (interval_ms, target_sample_count) {
        (Some(_), Some(_)) => Err(invalid(
            "specify either interval_ms or target_sample_count, not both",
        )),
        (Some(ms), None) if ms > 0 => Ok((
            TimelapseCadence::IntervalMs(ms),
            proto::timelapse_export_options::Cadence::Interval(ms_to_proto_duration(ms)),
        )),
        (None, Some(count)) if count > 0 => Ok((
            TimelapseCadence::TargetCount(count),
            proto::timelapse_export_options::Cadence::TargetSampleCount(count),
        )),
        (None, None) => Ok((
            TimelapseCadence::TargetCount(120),
            proto::timelapse_export_options::Cadence::TargetSampleCount(120),
        )),
        _ => Err(invalid(
            "interval_ms or target_sample_count must be greater than 0",
        )),
    }
}

fn ms_to_proto_duration(ms: u64) -> prost_types::Duration {
    prost_types::Duration {
        seconds: i64::try_from(ms / 1_000).unwrap_or(i64::MAX),
        nanos: i32::try_from((ms % 1_000) * 1_000_000).unwrap_or(0),
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(
    args: &Value,
    tool_name: &str,
) -> Result<T, ControlCommandError> {
    let normalized = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(normalized)
        .map_err(|error| invalid(&format!("invalid {tool_name} arguments: {error}")))
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{AccessRole, CameraAccess, ClientClassification, ClientClassificationReason},
        cameras::{CameraConfig, CameraRecordingMode},
        config::Config,
        mcp::protocol::{ERROR_CONFLICT, ERROR_FORBIDDEN, ERROR_INVALID_PARAMS},
        runtime::{FacadeSender, RouterMessage},
        server::{ApiPrincipal, AuthenticatedApiRequest, ExportJobRecord, encode_lower_hex},
        storage::{
            CatalogRecording, RecordingCatalog, RecordingDemand, StorageConfig,
            catalog::retention_bookmarks::CreateRetentionBookmarkInput,
        },
        webrtc::WebRtc,
    };
    use sha2::{Digest as _, Sha256};
    use std::{
        collections::HashMap,
        net::{IpAddr, Ipv4Addr},
        path::PathBuf,
        sync::Arc,
    };

    struct TestFixture {
        dir: PathBuf,
        state: ServerState,
        router_tx: FacadeSender<RouterMessage>,
        catalog: Option<RecordingCatalog>,
        front_id: String,
        office_id: String,
    }

    impl Drop for TestFixture {
        fn drop(&mut self) {
            if let Some(catalog) = self.catalog.take() {
                catalog.shutdown();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn camera_config(ip: Ipv4Addr, name: &str) -> CameraConfig {
        CameraConfig {
            ip: IpAddr::V4(ip),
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
            recording_mode: CameraRecordingMode::Off,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        }
    }

    fn build_fixture(allow_snapshots: bool, allow_data_management: bool) -> TestFixture {
        let dir = std::env::temp_dir().join(format!("mcp-media-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("recordings")).unwrap();
        let config_path = dir.join("config.toml");
        let mut config = Config::default();
        config.mcp.enabled = true;
        config.mcp.allow_snapshots = allow_snapshots;
        config.mcp.allow_data_management = allow_data_management;
        config.storage.long_term_path = Some(dir.join("recordings").to_string_lossy().into_owned());
        config.storage.medium_term_path =
            Some(dir.join("recordings").to_string_lossy().into_owned());
        crate::config::write_private_file(
            &config_path,
            toml::to_string(&config).unwrap().as_bytes(),
        )
        .unwrap();
        let mut camera_configs = HashMap::new();
        camera_configs.insert(
            "default".to_owned(),
            vec![
                camera_config(Ipv4Addr::new(192, 0, 2, 30), "front-door"),
                camera_config(Ipv4Addr::new(192, 0, 2, 31), "private-office"),
            ],
        );
        let storage = StorageConfig::from_toml(&config.storage);
        let catalog = RecordingCatalog::open(&dir.join("catalog.db")).unwrap();
        let state = ServerState::new(
            &config,
            &camera_configs,
            &HashMap::new(),
            &storage,
            RecordingDemand::new(Duration::ZERO),
            WebRtc::new(),
        )
        .with_camera_config_path(config_path)
        .with_recording_catalog(catalog.handle());
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let cameras = state.camera_entries();
        let front_id = cameras
            .iter()
            .find(|c| c.info.ip == "192.0.2.30")
            .unwrap()
            .info
            .id
            .clone();
        let office_id = cameras
            .iter()
            .find(|c| c.info.ip == "192.0.2.31")
            .unwrap()
            .info
            .id
            .clone();
        TestFixture {
            dir,
            state,
            router_tx,
            catalog: Some(catalog),
            front_id,
            office_id,
        }
    }

    fn local_admin_identity() -> AuthenticatedApiRequest {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        AuthenticatedApiRequest {
            principal: ApiPrincipal::local(ip),
            classification: ClientClassification {
                peer_address: ip,
                effective_address: ip,
                local: true,
                reason: ClientClassificationReason::DirectLocal,
            },
        }
    }

    fn scoped_user_identity(
        state: &ServerState,
        allowed_cameras: Vec<String>,
    ) -> AuthenticatedApiRequest {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let issued = state
            .access_manager
            .create_credential("mcp-media-viewer", None, AccessRole::User, None, now_ms)
            .unwrap();
        state
            .access_manager
            .set_camera_access(
                issued.metadata.id,
                issued.metadata.revision,
                CameraAccess {
                    all_cameras: false,
                    camera_ids: allowed_cameras,
                    group_ids: Vec::new(),
                },
            )
            .unwrap();
        let header = format!("Bearer {}", issued.access_key.canonical());
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let authenticated = state
            .access_manager
            .authenticate(ip, &[header.as_str()], now_ms, Instant::now())
            .unwrap();
        AuthenticatedApiRequest {
            principal: ApiPrincipal::credential(authenticated),
            classification: ClientClassification {
                peer_address: ip,
                effective_address: ip,
                local: true,
                reason: ClientClassificationReason::DirectLocal,
            },
        }
    }

    fn make_ctx<'a>(
        fixture: &'a TestFixture,
        identity: &'a AuthenticatedApiRequest,
        read_only_header: bool,
    ) -> McpContext<'a> {
        McpContext {
            state: &fixture.state,
            router_tx: &fixture.router_tx,
            identity,
            read_only_header,
            host_port: Some(8080),
            deadline: Instant::now() + Duration::from_secs(15),
        }
    }

    fn tool_json(result: ToolCallResult) -> Value {
        result
            .structured_content
            .expect("tool result should carry structured JSON")
    }

    fn seed_export_record(
        fixture: &TestFixture,
        requester_id: &str,
        export_id: &str,
        camera_id: &str,
        status: proto::ExportJobStatus,
        payload: Option<&[u8]>,
    ) -> Option<String> {
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let artifact_id = uuid::Uuid::new_v4().simple().to_string();
        let (path, sha256, bytes_written) = payload.map_or((None, None, 0), |bytes| {
            let dir = fixture
                .state
                .storage_config
                .long_term_path
                .join(".exports")
                .join(export_id)
                .join(&artifact_id);
            std::fs::create_dir_all(&dir).unwrap();
            let file_path = dir.join("front-clip.mp4");
            std::fs::write(&file_path, bytes).unwrap();
            let digest = encode_lower_hex(Sha256::digest(bytes));
            (Some(file_path), Some(digest), bytes.len() as u64)
        });
        let request = proto::CreateExportJob {
            job_id: export_id.to_owned(),
            source_id: camera_id.to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(now_ms - 60_000)),
            end_time: Some(millis_timestamp(now_ms - 30_000)),
            allow_partial: false,
            burn_in_timestamp: false,
            event_seed: None,
            guest_range_preparation: None,
            timelapse: None,
        };
        let job = proto::ExportJob {
            job_id: export_id.to_owned(),
            source_id: camera_id.to_owned(),
            stream_id: "main".to_owned(),
            requested_start_time: request.start_time,
            requested_end_time: request.end_time,
            aligned_start_time: request.start_time,
            status: status as i32,
            progress_per_mille: if status == proto::ExportJobStatus::Ready {
                1_000
            } else {
                250
            },
            bytes_written,
            estimated_bytes: Some(bytes_written),
            file_name: payload.map(|_| "front-clip.mp4".to_owned()),
            sha256: sha256.clone(),
            expires_at: Some(millis_timestamp(now_ms + 3_600_000)),
            missing_ranges: Vec::new(),
            error: None,
            retryable: status != proto::ExportJobStatus::Ready,
            burn_in_timestamp: false,
            event_seed: None,
            recorded_audio: None,
            timelapse: None,
        };
        let record = ExportJobRecord {
            requester_id: requester_id.to_owned(),
            owner_key: None,
            request,
            job,
            artifact_id,
            path,
            cancel: Arc::new(AtomicBool::new(false)),
            created_at_ms: now_ms,
            started_at_ms: Some(now_ms),
            updated_at_ms: now_ms,
            completed_at_ms: (status == proto::ExportJobStatus::Ready).then_some(now_ms),
            downloaded_at_ms: None,
            media_proof: None,
            source_identity: None,
            recording_stream_id: None,
        };
        fixture
            .state
            .export_jobs
            .lock()
            .unwrap()
            .insert(export_id.to_owned(), record);
        sha256
    }

    #[test]
    fn list_recording_segments_paginates_reports_pins_and_enforces_camera_scope() {
        let fixture = build_fixture(false, false);
        let catalog = fixture.catalog.as_ref().unwrap().handle();
        let camera = fixture.state.camera(&fixture.front_id).unwrap();
        let stream_id = recording_stream_id(&camera, "main");
        let base_ms = 1_750_000_000_000_i64;
        for idx in 0..3_i64 {
            let rec_path = fixture
                .dir
                .join("recordings")
                .join(format!("seg-{idx}.mp4"));
            std::fs::write(&rec_path, b"dummy").unwrap();
            catalog
                .upsert_recording(CatalogRecording {
                    id: format!("rec-{idx}"),
                    stream_id: stream_id.clone(),
                    source_id: Some(fixture.front_id.clone()),
                    logical_stream_id: Some("main".to_owned()),
                    started_at_ms: base_ms + idx * 10_000,
                    ended_at_ms: Some(base_ms + (idx + 1) * 10_000),
                    path: rec_path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 5,
                    finalized: idx < 2,
                })
                .unwrap();
        }
        catalog
            .create_retention_bookmark(CreateRetentionBookmarkInput {
                source_id: fixture.front_id.clone(),
                stream_id: Some("main".to_owned()),
                start_ms: base_ms + 9_000,
                end_ms: base_ms + 15_000,
                event_id: None,
                label: "incident".to_owned(),
                note: String::new(),
                created_by: "admin".to_owned(),
            })
            .unwrap();

        let admin = local_admin_identity();
        let admin_ctx = make_ctx(&fixture, &admin, false);
        let page1 = tool_json(
            tool_list_recording_segments(
                &admin_ctx,
                json!({
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "start_ms": base_ms - 1_000,
                    "end_ms": base_ms + 60_000,
                    "limit": 2,
                }),
            )
            .unwrap(),
        );
        assert_eq!(page1["count"], 2);
        assert_eq!(page1["segments"][0]["recording_id"], "rec-0");
        assert_eq!(page1["segments"][0]["pinned"], true);
        assert_eq!(page1["segments"][1]["recording_id"], "rec-1");
        assert_eq!(page1["segments"][1]["pinned"], true);
        let token = page1["next_page_token"].as_str().unwrap().to_owned();

        let page2 = tool_json(
            tool_list_recording_segments(
                &admin_ctx,
                json!({
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "limit": 2,
                    "page_token": token,
                }),
            )
            .unwrap(),
        );
        assert_eq!(page2["count"], 1);
        assert_eq!(page2["segments"][0]["recording_id"], "rec-2");
        assert_eq!(page2["segments"][0]["active"], true);
        assert_eq!(page2["segments"][0]["pinned"], false);
        assert!(page2["next_page_token"].is_null());

        let codec_limit_err = tool_list_recording_segments(
            &admin_ctx,
            json!({
                "camera_id": fixture.front_id,
                "include_codec_info": true,
                "limit": 21,
            }),
        )
        .unwrap_err();
        assert_eq!(codec_limit_err.code, ERROR_INVALID_PARAMS);

        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);
        let denied =
            tool_list_recording_segments(&viewer_ctx, json!({ "camera_id": fixture.office_id }))
                .unwrap_err();
        assert_eq!(denied.code, ERROR_FORBIDDEN);
    }

    #[test]
    fn timeline_frame_tools_enforce_snapshots_flag_maintenance_privacy_and_bounds() {
        let locked = build_fixture(false, false);
        let admin = local_admin_identity();
        let locked_ctx = make_ctx(&locked, &admin, false);
        let flag_off = tool_get_timeline_frame(
            &locked_ctx,
            json!({ "camera_id": locked.front_id, "timestamp_ms": 1_750_000_000_000_i64 }),
        )
        .unwrap_err();
        assert_eq!(flag_off.code, ERROR_FORBIDDEN);

        let fixture = build_fixture(true, false);
        let admin_ctx = make_ctx(&fixture, &admin, false);

        fixture
            .state
            .maintenance_active
            .store(true, Ordering::Release);
        let maint_err = tool_get_timeline_frame(
            &admin_ctx,
            json!({ "camera_id": fixture.front_id, "timestamp_ms": 1_750_000_000_000_i64 }),
        )
        .unwrap_err();
        assert_eq!(maint_err.code, ERROR_CONFLICT);
        fixture
            .state
            .maintenance_active
            .store(false, Ordering::Release);

        let over_cap = tool_sample_timeline_frames(
            &admin_ctx,
            json!({
                "camera_id": fixture.front_id,
                "start_ms": 1_750_000_000_000_i64,
                "end_ms": 1_750_000_060_000_i64,
                "count": 9,
            }),
        )
        .unwrap_err();
        assert_eq!(over_cap.code, ERROR_INVALID_PARAMS);

        // Evenly spaced midpoints across [0, 1000) for count=4 -> 125, 375, 625, 875.
        assert_eq!(
            compute_sample_targets(0, 1_000, 4),
            vec![125, 375, 625, 875]
        );

        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);
        let scope_err = tool_sample_timeline_frames(
            &viewer_ctx,
            json!({
                "camera_id": fixture.office_id,
                "start_ms": 1_750_000_000_000_i64,
                "end_ms": 1_750_000_060_000_i64,
                "count": 2,
            }),
        )
        .unwrap_err();
        assert_eq!(scope_err.code, ERROR_FORBIDDEN);
    }

    #[test]
    fn export_tools_enforce_data_management_gate_scope_readonly_chunks_and_deletion() {
        let locked = build_fixture(false, false);
        let admin = local_admin_identity();
        let locked_ctx = make_ctx(&locked, &admin, false);
        let create_denied = tool_create_clip_export(
            &locked_ctx,
            json!({
                "camera_id": locked.front_id,
                "start_ms": 1_750_000_000_000_i64,
                "end_ms": 1_750_000_030_000_i64,
            }),
        )
        .unwrap_err();
        assert_eq!(create_denied.code, ERROR_FORBIDDEN);

        let fixture = build_fixture(false, true);
        let mut cfg = fixture.state.mcp.config();
        cfg.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(cfg);

        let admin_ctx = make_ctx(&fixture, &admin, false);
        let readonly_ctx = make_ctx(&fixture, &admin, true);
        let requester = admin.principal.id();

        let payload: Vec<u8> = (0..10_000_u32).map(|i| (i % 251) as u8).collect();
        let expected_sha = seed_export_record(
            &fixture,
            &requester,
            "exp-ready-1",
            &fixture.front_id,
            proto::ExportJobStatus::Ready,
            Some(&payload),
        )
        .unwrap();
        seed_export_record(
            &fixture,
            &requester,
            "exp-running-1",
            &fixture.front_id,
            proto::ExportJobStatus::Running,
            None,
        );
        seed_export_record(
            &fixture,
            &requester,
            "exp-office-1",
            &fixture.office_id,
            proto::ExportJobStatus::Ready,
            Some(b"office"),
        );

        let listed = tool_json(tool_list_exports(&admin_ctx, json!({ "limit": 10 })).unwrap());
        assert_eq!(listed["count"], 3);

        let status = tool_json(
            tool_get_export_status(&admin_ctx, json!({ "export_id": "exp-ready-1" })).unwrap(),
        );
        assert_eq!(status["status"], "ready");
        assert_eq!(status["sha256"], expected_sha);

        // Read-only blocks mutations, but allows chunk download of ready export.
        let ro_create = tool_create_clip_export(
            &readonly_ctx,
            json!({
                "camera_id": fixture.front_id,
                "start_ms": 1_750_000_000_000_i64,
                "end_ms": 1_750_000_030_000_i64,
            }),
        )
        .unwrap_err();
        assert_eq!(ro_create.code, ERROR_FORBIDDEN);

        let ro_delete =
            tool_delete_export(&readonly_ctx, json!({ "export_id": "exp-ready-1" })).unwrap_err();
        assert_eq!(ro_delete.code, ERROR_FORBIDDEN);

        // Out-of-scope camera is rejected even for Admin.
        let out_of_scope_read = tool_read_export_chunk(
            &admin_ctx,
            json!({ "export_id": "exp-office-1", "offset": 0, "length": 16 }),
        )
        .unwrap_err();
        assert_eq!(out_of_scope_read.code, ERROR_FORBIDDEN);

        // Multi-chunk read under read-only reassembles exact bytes + SHA-256.
        let mut reassembled = Vec::new();
        let mut offset = 0_u64;
        loop {
            let chunk = tool_json(
                tool_read_export_chunk(
                    &readonly_ctx,
                    json!({
                        "export_id": "exp-ready-1",
                        "offset": offset,
                        "length": 4_096,
                    }),
                )
                .unwrap(),
            );
            let raw = BASE64_STANDARD
                .decode(chunk["data"].as_str().unwrap())
                .unwrap();
            assert_eq!(chunk["length"].as_u64().unwrap(), raw.len() as u64);
            assert_eq!(chunk["sha256"], expected_sha);
            reassembled.extend_from_slice(&raw);
            offset = chunk["next_offset"].as_u64().unwrap();
            if chunk["eof"].as_bool().unwrap() {
                break;
            }
        }
        assert_eq!(reassembled, payload);

        // Deleting a running export fails with 409; cancelling then deleting succeeds.
        let delete_running =
            tool_delete_export(&admin_ctx, json!({ "export_id": "exp-running-1" })).unwrap_err();
        assert_eq!(delete_running.code, ERROR_CONFLICT);

        let cancelled = tool_json(
            tool_cancel_export(&admin_ctx, json!({ "export_id": "exp-running-1" })).unwrap(),
        );
        assert_eq!(cancelled["status"], "cancelled");

        let deleted = tool_json(
            tool_delete_export(&admin_ctx, json!({ "export_id": "exp-running-1" })).unwrap(),
        );
        assert_eq!(deleted["deleted"], true);
        assert_eq!(deleted["previous_status"], "cancelled");

        let deleted_ready = tool_json(
            tool_delete_export(&admin_ctx, json!({ "export_id": "exp-ready-1" })).unwrap(),
        );
        assert_eq!(deleted_ready["deleted"], true);

        let listed_after = tool_json(tool_list_exports(&admin_ctx, json!({})).unwrap());
        assert_eq!(listed_after["count"], 1);
    }
}
