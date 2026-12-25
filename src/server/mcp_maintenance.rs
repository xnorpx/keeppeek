//! Bounded MCP handlers for retention pins, recording deletion, and permanent event history deletion.
//!
//! Enforces `[mcp].allow_data_management` for retention pin mutations,
//! `[mcp].allow_destructive_data_writes` for recording and event deletion previews/confirmations,
//! `data_camera_ids` scoping, `--read-only` blocking, and full audit logging.

use super::{
    ControlCommandError, camera_access, event_maintenance, event_search_catalog,
    mcp::{McpContext, ToolError},
    recording_maintenance, retention_bookmarks,
};
use crate::{
    access::AccessRole,
    api::proto::{
        self, ok as control_ok, recording_maintenance_scope, retention_bookmark_command,
        retention_bookmark_result,
    },
    mcp::protocol::ToolCallResult,
    storage::{
        catalog::event_deletion::{EventDeletionConfirmRequest, EventDeletionFilter},
        metadata::EventSource,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};

const PIN_PAGE_SIZE_DEFAULT: u32 = 25;
const PIN_PAGE_SIZE_MAX: u32 = 100;

const _: () = {
    assert!(PIN_PAGE_SIZE_DEFAULT >= 1);
    assert!(PIN_PAGE_SIZE_DEFAULT <= PIN_PAGE_SIZE_MAX);
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageRetentionPinsArgs {
    action: String,
    #[serde(default)]
    pin_id: Option<String>,
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    camera_ids: Vec<String>,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    event_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    page_size: Option<u32>,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRecordingDeletionArgs {
    camera_id: String,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    recording_id: Option<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmRecordingDeletionArgs {
    job_id: String,
    confirmation_nonce: String,
    confirmation_text: String,
    expected_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceJobIdArgs {
    job_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListMaintenanceJobsArgs {
    #[serde(default)]
    after_job_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewEventDeletionArgs {
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    camera_ids: Vec<String>,
    #[serde(default)]
    event_types: Vec<String>,
    #[serde(default)]
    origins: Vec<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    event_ids: Vec<String>,
    #[serde(default)]
    include_bookmarked: bool,
    #[serde(default = "default_true")]
    purge_workflow_metadata: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmEventDeletionArgs {
    plan_id: String,
    confirmation_nonce: String,
    confirmation_text: String,
    expected_revision: u64,
}

/// Lists, creates, or deletes retention pins protecting recording windows from automatic cleanup.
pub(super) fn tool_manage_retention_pins(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ManageRetentionPinsArgs =
        parse_args(&args, "manage_retention_pins").map_err(ToolError::from_control)?;
    match parsed.action.as_str() {
        "list" => list_retention_pins(ctx, parsed),
        "create" => create_retention_pin(ctx, parsed),
        "delete" => delete_retention_pin(ctx, parsed),
        _ => Err(ToolError::invalid_params(
            "manage_retention_pins action must be list, create, or delete",
        )),
    }
}

fn list_retention_pins(
    ctx: &McpContext<'_>,
    parsed: ManageRetentionPinsArgs,
) -> Result<ToolCallResult, ToolError> {
    let page_size = parsed.page_size.unwrap_or(PIN_PAGE_SIZE_DEFAULT);
    if !(1..=PIN_PAGE_SIZE_MAX).contains(&page_size) {
        return Err(ToolError::invalid_params(
            "page_size must be between 1 and 100",
        ));
    }
    let mut source_ids = parsed.camera_ids;
    if let Some(id) = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        source_ids.push(id.to_owned());
    }
    source_ids.sort_unstable();
    source_ids.dedup();
    let result = retention_bookmarks::dispatch(
        ctx.state,
        &ctx.identity.principal,
        proto::RetentionBookmarkCommand {
            action: Some(retention_bookmark_command::Action::List(
                proto::ListRetentionBookmarks {
                    source_ids,
                    start_ms: parsed.start_ms,
                    end_ms: parsed.end_ms,
                    page_size,
                    page_token: parsed.page_token.unwrap_or_default(),
                },
            )),
        },
    )
    .map_err(ToolError::from_control)?;
    let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
        result: Some(retention_bookmark_result::Result::List(list)),
    }) = result
    else {
        return Err(ToolError::internal(
            "unexpected retention pin list response",
        ));
    };
    let pins = list
        .bookmarks
        .into_iter()
        .map(retention_pin_json)
        .collect::<Vec<_>>();
    ctx.audit("mcp_list_retention_pins", None, "success");
    Ok(ToolCallResult::json(json!({
        "action": "list",
        "count": pins.len(),
        "total": list.total,
        "catalog_protected_files": list.catalog_protected_files,
        "next_page_token": (!list.next_page_token.is_empty()).then_some(list.next_page_token),
        "pins": pins,
    })))
}

fn create_retention_pin(
    ctx: &McpContext<'_>,
    parsed: ManageRetentionPinsArgs,
) -> Result<ToolCallResult, ToolError> {
    let camera_id = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid_params("camera_id is required for create"))?
        .to_owned();
    ctx.require_data_management(std::slice::from_ref(&camera_id))?;
    let start_ms = parsed
        .start_ms
        .ok_or_else(|| ToolError::invalid_params("start_ms is required for create"))?;
    let end_ms = parsed
        .end_ms
        .ok_or_else(|| ToolError::invalid_params("end_ms is required for create"))?;
    let stream_id =
        parse_optional_stream(parsed.stream.as_deref()).map_err(ToolError::from_control)?;
    let result = retention_bookmarks::dispatch(
        ctx.state,
        &ctx.identity.principal,
        proto::RetentionBookmarkCommand {
            action: Some(retention_bookmark_command::Action::Create(
                proto::CreateRetentionBookmark {
                    source_id: camera_id,
                    stream_id,
                    start_ms,
                    end_ms,
                    event_id: parsed.event_id,
                    label: parsed.label.unwrap_or_default(),
                    note: parsed.note.unwrap_or_default(),
                },
            )),
        },
    )
    .map_err(ToolError::from_control)?;
    let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
        result: Some(retention_bookmark_result::Result::Bookmark(bookmark)),
    }) = result
    else {
        return Err(ToolError::internal(
            "unexpected retention pin create response",
        ));
    };
    ctx.audit("mcp_manage_retention_pins", Some(&bookmark.id), "success");
    Ok(ToolCallResult::json(json!({
        "action": "create",
        "pin": retention_pin_json(bookmark),
    })))
}

fn delete_retention_pin(
    ctx: &McpContext<'_>,
    parsed: ManageRetentionPinsArgs,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_data_management(&[])?;
    let pin_id = parsed
        .pin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::invalid_params("pin_id is required for delete"))?
        .to_owned();
    let policy = camera_access::for_principal(ctx.state, &ctx.identity.principal)
        .map_err(ToolError::from_control)?;
    let data_scope = ctx.state.mcp.config().data_camera_ids;
    let allowed_sources = effective_data_scope(&policy, &data_scope);
    let outcome = event_search_catalog(ctx.state)
        .map_err(ToolError::from_control)?
        .delete_retention_bookmark(
            &pin_id,
            &ctx.identity.principal.id(),
            ctx.identity.principal.role == AccessRole::Administrator,
            allowed_sources,
        )
        .map_err(|error| {
            match error.downcast_ref::<crate::storage::catalog::retention_bookmarks::Failure>() {
                Some(crate::storage::catalog::retention_bookmarks::Failure::Forbidden) => {
                    ToolError::forbidden("retention pin is outside permitted camera scope")
                }
                Some(crate::storage::catalog::retention_bookmarks::Failure::NotFound) => {
                    ToolError::from_control(ControlCommandError::new(
                        proto::ErrorCode::NotFound,
                        404,
                        "retention pin was not found",
                    ))
                }
                Some(crate::storage::catalog::retention_bookmarks::Failure::Invalid(msg)) => {
                    ToolError::invalid_params(*msg)
                }
                _ => ToolError::from_control(ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    409,
                    error.to_string(),
                )),
            }
        })?;
    ctx.audit("mcp_manage_retention_pins", Some(&pin_id), "success");
    Ok(ToolCallResult::json(json!({
        "action": "delete",
        "pin_id": outcome.bookmark_id,
        "deleted": outcome.deleted,
        "catalog_protected_files": outcome.catalog_protected_files,
    })))
}

/// Generates a bounded, nonce-protected preview for irreversible recording deletion.
pub(super) fn tool_preview_recording_deletion(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: PreviewRecordingDeletionArgs =
        parse_args(&args, "preview_recording_deletion").map_err(ToolError::from_control)?;
    let camera_id = parsed.camera_id.trim().to_owned();
    if camera_id.is_empty() {
        return Err(ToolError::invalid_params("camera_id is required"));
    }
    ctx.require_destructive_data_writes(std::slice::from_ref(&camera_id))?;
    let stream_id =
        parse_required_stream(parsed.stream.as_deref()).map_err(ToolError::from_control)?;
    let selection = parse_deletion_selection(&parsed).map_err(ToolError::from_control)?;
    let reason =
        parse_deletion_reason(parsed.reason.as_deref()).map_err(ToolError::from_control)?;
    let job = recording_maintenance::preview_for_mcp(
        ctx.state,
        &ctx.identity.principal,
        proto::PreviewRecordingDeletion {
            scope: Some(proto::RecordingMaintenanceScope {
                source_id: camera_id.clone(),
                stream_id,
                selection: Some(selection),
            }),
            reason: reason as i32,
        },
    )
    .map_err(ToolError::from_control)?;
    let target = if job.job_id.is_empty() {
        camera_id.as_str()
    } else {
        job.job_id.as_str()
    };
    ctx.audit("mcp_preview_recording_deletion", Some(target), "success");
    Ok(ToolCallResult::json(deletion_job_json(job)))
}

/// Confirms a previously previewed recording deletion with nonce, text, and revision guards.
pub(super) fn tool_confirm_recording_deletion(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ConfirmRecordingDeletionArgs =
        parse_args(&args, "confirm_recording_deletion").map_err(ToolError::from_control)?;
    ctx.require_destructive_data_writes(&[])?;
    let job_id = parsed.job_id.trim().to_owned();
    if job_id.is_empty() {
        return Err(ToolError::invalid_params("job_id is required"));
    }
    let source_id =
        recording_maintenance::job_source_id(ctx.state, &ctx.identity.principal.id(), &job_id)
            .map_err(ToolError::from_control)?;
    ctx.require_destructive_data_writes(std::slice::from_ref(&source_id))?;
    let job = recording_maintenance::confirm_for_mcp(
        ctx.state,
        ctx.router_tx,
        &ctx.identity.principal,
        ctx.identity.classification.reason,
        proto::ConfirmRecordingDeletion {
            job_id: job_id.clone(),
            confirmation_nonce: parsed.confirmation_nonce,
            confirmation_text: parsed.confirmation_text,
            expected_revision: parsed.expected_revision,
        },
    )
    .map_err(ToolError::from_control)?;
    ctx.audit("mcp_confirm_recording_deletion", Some(&job_id), "success");
    Ok(ToolCallResult::json(deletion_job_json(job)))
}

/// Inspects status and progress of one recording maintenance job (Administrator read-only).
pub(super) fn tool_get_maintenance_job(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_admin()?;
    let parsed: MaintenanceJobIdArgs =
        parse_args(&args, "get_maintenance_job").map_err(ToolError::from_control)?;
    let job_id = parsed.job_id.trim();
    if job_id.is_empty() {
        return Err(ToolError::invalid_params("job_id is required"));
    }
    let job = recording_maintenance::get_for_mcp(ctx.state, &ctx.identity.principal, job_id)
        .map_err(ToolError::from_control)?;
    ctx.audit("mcp_get_maintenance_job", Some(job_id), "success");
    Ok(ToolCallResult::json(deletion_job_json(job)))
}

/// Lists recent recording maintenance jobs for the calling Administrator.
pub(super) fn tool_list_maintenance_jobs(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_admin()?;
    let parsed: ListMaintenanceJobsArgs =
        parse_args(&args, "list_maintenance_jobs").map_err(ToolError::from_control)?;
    let after = parsed.after_job_id.as_deref().map(str::trim).unwrap_or("");
    let list = recording_maintenance::list_for_mcp(ctx.state, &ctx.identity.principal, after)
        .map_err(ToolError::from_control)?;
    let jobs = list
        .jobs
        .into_iter()
        .map(deletion_job_json)
        .collect::<Vec<_>>();
    ctx.audit("mcp_list_maintenance_jobs", None, "success");
    Ok(ToolCallResult::json(json!({
        "count": jobs.len(),
        "next_job_id": (!list.next_job_id.is_empty()).then_some(list.next_job_id),
        "jobs": jobs,
    })))
}

/// Cancels a prepared or pending recording deletion job under `[mcp].allow_destructive_data_writes`.
pub(super) fn tool_cancel_maintenance_job(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: MaintenanceJobIdArgs =
        parse_args(&args, "cancel_maintenance_job").map_err(ToolError::from_control)?;
    ctx.require_destructive_data_writes(&[])?;
    let job_id = parsed.job_id.trim();
    if job_id.is_empty() {
        return Err(ToolError::invalid_params("job_id is required"));
    }
    let source_id =
        recording_maintenance::job_source_id(ctx.state, &ctx.identity.principal.id(), job_id)
            .map_err(ToolError::from_control)?;
    ctx.require_destructive_data_writes(std::slice::from_ref(&source_id))?;
    let job = recording_maintenance::cancel_for_mcp(ctx.state, &ctx.identity.principal, job_id)
        .map_err(ToolError::from_control)?;
    ctx.audit("mcp_cancel_maintenance_job", Some(job_id), "success");
    Ok(ToolCallResult::json(deletion_job_json(job)))
}

/// Prepares a bounded, nonce-protected plan for permanent event history deletion.
pub(super) fn tool_preview_event_deletion(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: PreviewEventDeletionArgs =
        parse_args(&args, "preview_event_deletion").map_err(ToolError::from_control)?;
    let mut camera_ids = parsed.camera_ids;
    if let Some(id) = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        camera_ids.push(id.to_owned());
    }
    ctx.require_destructive_data_writes(&camera_ids)?;
    let has_explicit_selector = !camera_ids.is_empty()
        || !parsed.event_types.is_empty()
        || !parsed.origins.is_empty()
        || parsed.start_ms.is_some()
        || parsed.end_ms.is_some()
        || !parsed.event_ids.is_empty();
    if !has_explicit_selector {
        return Err(ToolError::invalid_params(
            "specify at least one filter (camera_ids, event_types, origins, start_ms, end_ms, or event_ids)",
        ));
    }
    let data_scope = ctx.state.mcp.config().data_camera_ids;
    // When data_camera_ids restricts destructive scope, auto-narrow unfiltered previews to that scope.
    if camera_ids.is_empty() && !data_scope.is_empty() {
        camera_ids = data_scope;
    }
    let origins = parse_event_origins(&parsed.origins).map_err(ToolError::from_control)?;
    let filter = EventDeletionFilter {
        camera_ids,
        event_types: parsed.event_types,
        origins,
        start_ms: parsed.start_ms,
        end_ms: parsed.end_ms,
        event_ids: parsed.event_ids,
        include_bookmarked: parsed.include_bookmarked,
        purge_workflow_metadata: parsed.purge_workflow_metadata,
        limit: parsed.limit,
    };
    let preview = event_maintenance::preview_for_mcp(ctx.state, &ctx.identity.principal, filter)
        .map_err(ToolError::from_control)?;
    ctx.audit(
        "mcp_preview_event_deletion",
        preview.plan_id.as_deref(),
        "success",
    );
    let encoded = serde_json::to_value(&preview).map_err(|error| {
        ToolError::internal(format!("failed to encode event deletion preview: {error}"))
    })?;
    Ok(ToolCallResult::json(encoded))
}

/// Permanently deletes events captured in a prepared plan after nonce, phrase, and revision checks.
pub(super) fn tool_confirm_event_deletion(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ConfirmEventDeletionArgs =
        parse_args(&args, "confirm_event_deletion").map_err(ToolError::from_control)?;
    ctx.require_destructive_data_writes(&[])?;
    let data_scope = ctx.state.mcp.config().data_camera_ids;
    let allowed_camera_ids = (!data_scope.is_empty()).then_some(data_scope);
    let request = EventDeletionConfirmRequest {
        actor_id: ctx.identity.principal.id(),
        plan_id: parsed.plan_id.trim().to_owned(),
        confirmation_nonce: parsed.confirmation_nonce.trim().to_owned(),
        confirmation_text: parsed.confirmation_text,
        expected_revision: parsed.expected_revision,
        allowed_camera_ids,
    };
    let outcome = event_maintenance::confirm_for_mcp(
        ctx.state,
        &ctx.identity.principal,
        ctx.identity.classification.reason,
        request,
    )
    .map_err(ToolError::from_control)?;
    ctx.audit(
        "mcp_confirm_event_deletion",
        Some(&outcome.plan_id),
        "success",
    );
    let encoded = serde_json::to_value(&outcome).map_err(|error| {
        ToolError::internal(format!("failed to encode event deletion result: {error}"))
    })?;
    Ok(ToolCallResult::json(encoded))
}

fn parse_event_origins(raw: &[String]) -> Result<Vec<EventSource>, ControlCommandError> {
    if raw.len() > 4 {
        return Err(invalid("origins cannot exceed 4 entries"));
    }
    raw.iter()
        .map(|entry| match entry.trim() {
            "camera" => Ok(EventSource::Camera),
            "keeppeek" => Ok(EventSource::KeepPeek),
            _ => Err(invalid("origins must contain camera or keeppeek")),
        })
        .collect()
}

fn effective_data_scope(
    policy: &crate::access::CameraAccess,
    data_camera_ids: &[String],
) -> Option<Vec<String>> {
    match (policy.all_cameras, data_camera_ids.is_empty()) {
        (true, true) => None,
        (true, false) => Some(data_camera_ids.to_vec()),
        (false, true) => Some(policy.camera_ids.clone()),
        (false, false) => Some(
            policy
                .camera_ids
                .iter()
                .filter(|id| data_camera_ids.iter().any(|allowed| allowed == *id))
                .cloned()
                .collect(),
        ),
    }
}

fn parse_deletion_selection(
    parsed: &PreviewRecordingDeletionArgs,
) -> Result<recording_maintenance_scope::Selection, ControlCommandError> {
    let rec_id = parsed
        .recording_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_range = parsed.start_ms.is_some() || parsed.end_ms.is_some();
    match (rec_id, has_range) {
        (Some(_), true) => Err(invalid(
            "specify either recording_id or start_ms/end_ms, not both",
        )),
        (Some(id), false) => Ok(recording_maintenance_scope::Selection::RecordingId(
            id.to_owned(),
        )),
        (None, true) => {
            let start_ms = parsed
                .start_ms
                .ok_or_else(|| invalid("start_ms and end_ms are both required for range scope"))?;
            let end_ms = parsed
                .end_ms
                .ok_or_else(|| invalid("start_ms and end_ms are both required for range scope"))?;
            if start_ms >= end_ms {
                return Err(invalid("start_ms must precede end_ms"));
            }
            Ok(recording_maintenance_scope::Selection::Range(
                proto::RecordingMaintenanceRange { start_ms, end_ms },
            ))
        }
        (None, false) => Err(invalid(
            "specify recording_id or start_ms and end_ms for preview_recording_deletion",
        )),
    }
}

fn parse_deletion_reason(
    raw: Option<&str>,
) -> Result<proto::RecordingDeletionReason, ControlCommandError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("operator") => Ok(proto::RecordingDeletionReason::Operator),
        Some("privacy") => Ok(proto::RecordingDeletionReason::Privacy),
        Some(_) => Err(invalid("reason must be operator or privacy")),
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

fn retention_pin_json(pin: proto::RetentionBookmark) -> Value {
    json!({
        "pin_id": pin.id,
        "camera_id": pin.source_id,
        "stream": pin.stream_id,
        "start_ms": pin.start_ms,
        "end_ms": pin.end_ms,
        "event_id": pin.event_id,
        "label": pin.label,
        "note": pin.note,
        "created_by": pin.created_by,
        "created_at_ms": pin.created_at_ms,
        "protected_files": pin.protected_files,
    })
}

fn deletion_job_json(job: proto::RecordingDeletionJob) -> Value {
    let objects = job
        .objects
        .iter()
        .map(|obj| {
            json!({
                "recording_id": obj.recording_id,
                "start_ms": obj.start_ms,
                "end_ms": obj.end_ms,
                "bytes": obj.bytes,
                "active": obj.active,
                "protected": obj.protected,
                "retention_pending": obj.retention_pending,
                "status": deletion_status_label(obj.status),
                "error": obj.error,
            })
        })
        .collect::<Vec<_>>();
    let scope = job.scope.as_ref().map(|scope| match &scope.selection {
        Some(recording_maintenance_scope::Selection::RecordingId(id)) => json!({
            "camera_id": scope.source_id,
            "stream": scope.stream_id,
            "recording_id": id,
        }),
        Some(recording_maintenance_scope::Selection::Range(range)) => json!({
            "camera_id": scope.source_id,
            "stream": scope.stream_id,
            "start_ms": range.start_ms,
            "end_ms": range.end_ms,
        }),
        None => json!({ "camera_id": scope.source_id, "stream": scope.stream_id }),
    });
    json!({
        "job_id": (!job.job_id.is_empty()).then_some(job.job_id),
        "status": deletion_status_label(job.status),
        "reason": match proto::RecordingDeletionReason::try_from(job.reason) {
            Ok(proto::RecordingDeletionReason::Privacy) => "privacy",
            _ => "operator",
        },
        "revision": job.revision,
        "scope": scope,
        "recording_count": objects.len(),
        "bytes": job.bytes,
        "created_at_ms": job.created_at_ms,
        "confirmation_nonce": job.confirmation_nonce,
        "confirmation_text": job.required_confirmation_text,
        "expires_at_ms": job.expires_at_ms,
        "bookmark_event_ids": job.bookmark_event_ids,
        "related_export_ids": job.related_export_ids,
        "consequences": job.consequences,
        "deleted_count": job.deleted_count,
        "failed_count": job.failed_count,
        "cancelled": job.cancelled,
        "objects": objects,
    })
}

fn deletion_status_label(raw: i32) -> &'static str {
    match proto::RecordingDeletionStatus::try_from(raw) {
        Ok(proto::RecordingDeletionStatus::Prepared) => "prepared",
        Ok(proto::RecordingDeletionStatus::Queued) => "queued",
        Ok(proto::RecordingDeletionStatus::Working) => "working",
        Ok(proto::RecordingDeletionStatus::Staged) => "staged",
        Ok(proto::RecordingDeletionStatus::Deleted) => "deleted",
        Ok(proto::RecordingDeletionStatus::Blocked) => "blocked",
        Ok(proto::RecordingDeletionStatus::Failed) => "failed",
        Ok(proto::RecordingDeletionStatus::Cancelled) => "cancelled",
        Ok(proto::RecordingDeletionStatus::Expired) => "expired",
        _ => "unspecified",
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
        access::{CameraAccess, ClientClassification, ClientClassificationReason},
        cameras::{CameraConfig, CameraRecordingMode},
        config::Config,
        mcp::protocol::{ERROR_CONFLICT, ERROR_FORBIDDEN, ERROR_INVALID_PARAMS, ERROR_NOT_FOUND},
        runtime::{FacadeSender, RouterMessage},
        server::{
            ApiPrincipal, AuthenticatedApiRequest, ServerState, recording_stream_id, unix_time_ms,
        },
        storage::{CatalogRecording, RecordingCatalog, RecordingDemand, StorageConfig},
        webrtc::WebRtc,
    };
    use std::{
        collections::HashMap,
        net::{IpAddr, Ipv4Addr},
        path::PathBuf,
        time::{Duration, Instant},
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

    fn build_fixture(allow_data: bool, allow_destructive: bool) -> TestFixture {
        let dir = std::env::temp_dir().join(format!("mcp-maint-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("recordings")).unwrap();
        let config_path = dir.join("config.toml");
        let mut config = Config::default();
        config.mcp.enabled = true;
        config.mcp.allow_data_management = allow_data;
        config.mcp.allow_destructive_data_writes = allow_destructive;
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
                camera_config(Ipv4Addr::new(192, 0, 2, 40), "front-door"),
                camera_config(Ipv4Addr::new(192, 0, 2, 41), "private-office"),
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
            .find(|c| c.info.ip == "192.0.2.40")
            .unwrap()
            .info
            .id
            .clone();
        let office_id = cameras
            .iter()
            .find(|c| c.info.ip == "192.0.2.41")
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
            .create_credential("mcp-maint-viewer", None, AccessRole::User, None, now_ms)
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

    #[test]
    fn retention_pins_enforce_data_management_gate_scope_readonly_and_crud() {
        let locked = build_fixture(false, false);
        let admin = local_admin_identity();
        let locked_ctx = make_ctx(&locked, &admin, false);
        let flag_off = tool_manage_retention_pins(
            &locked_ctx,
            json!({
                "action": "create",
                "camera_id": locked.front_id,
                "start_ms": 1_750_000_000_000_i64,
                "end_ms": 1_750_000_060_000_i64,
                "label": "incident",
            }),
        )
        .unwrap_err();
        assert_eq!(flag_off.code, ERROR_FORBIDDEN);

        let fixture = build_fixture(true, false);
        let mut cfg = fixture.state.mcp.config();
        cfg.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(cfg);

        let admin_ctx = make_ctx(&fixture, &admin, false);
        let readonly_ctx = make_ctx(&fixture, &admin, true);
        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);

        assert_eq!(
            tool_manage_retention_pins(
                &readonly_ctx,
                json!({
                    "action": "create",
                    "camera_id": fixture.front_id,
                    "start_ms": 1_750_000_000_000_i64,
                    "end_ms": 1_750_000_060_000_i64,
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_retention_pins(
                &admin_ctx,
                json!({
                    "action": "create",
                    "camera_id": fixture.office_id,
                    "start_ms": 1_750_000_000_000_i64,
                    "end_ms": 1_750_000_060_000_i64,
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_retention_pins(
                &viewer_ctx,
                json!({
                    "action": "create",
                    "camera_id": fixture.front_id,
                    "start_ms": 1_750_000_000_000_i64,
                    "end_ms": 1_750_000_060_000_i64,
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );

        let created = tool_json(
            tool_manage_retention_pins(
                &admin_ctx,
                json!({
                    "action": "create",
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "start_ms": 1_750_000_000_000_i64,
                    "end_ms": 1_750_000_060_000_i64,
                    "label": "delivery",
                    "note": "keep footage",
                }),
            )
            .unwrap(),
        );
        let pin_id = created["pin"]["pin_id"].as_str().unwrap().to_owned();

        // Viewer can list pins for permitted cameras even under --read-only.
        let viewer_ro_ctx = make_ctx(&fixture, &viewer, true);
        let listed = tool_json(
            tool_manage_retention_pins(&viewer_ro_ctx, json!({ "action": "list" })).unwrap(),
        );
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["pins"][0]["pin_id"], pin_id);

        let deleted = tool_json(
            tool_manage_retention_pins(&admin_ctx, json!({ "action": "delete", "pin_id": pin_id }))
                .unwrap(),
        );
        assert_eq!(deleted["deleted"], true);
    }

    #[test]
    fn recording_deletion_enforces_destructive_gate_scope_and_two_step_guards() {
        let data_only = build_fixture(true, false);
        let admin = local_admin_identity();
        let data_only_ctx = make_ctx(&data_only, &admin, false);
        // allow_data_management alone MUST NOT allow destructive recording deletion.
        let err = tool_preview_recording_deletion(
            &data_only_ctx,
            json!({
                "camera_id": data_only.front_id,
                "recording_id": "rec-1",
            }),
        )
        .unwrap_err();
        assert_eq!(err.code, ERROR_FORBIDDEN);

        let fixture = build_fixture(false, true);
        let mut cfg = fixture.state.mcp.config();
        cfg.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(cfg);

        let camera = fixture.state.camera(&fixture.front_id).unwrap();
        let stream_id = recording_stream_id(&camera, "main");
        let rec_path = fixture.dir.join("recordings").join("del-1.mp4");
        std::fs::write(&rec_path, b"fake-mp4-bytes").unwrap();
        fixture
            .catalog
            .as_ref()
            .unwrap()
            .handle()
            .upsert_recording(CatalogRecording {
                id: "rec-del-1".to_owned(),
                stream_id,
                source_id: Some(fixture.front_id.clone()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_750_000_000_000,
                ended_at_ms: Some(1_750_000_010_000),
                path: rec_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 4,
                finalized: true,
            })
            .unwrap();

        let admin_ctx = make_ctx(&fixture, &admin, false);
        let readonly_ctx = make_ctx(&fixture, &admin, true);
        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);

        assert_eq!(
            tool_preview_recording_deletion(
                &readonly_ctx,
                json!({ "camera_id": fixture.front_id, "recording_id": "rec-del-1" })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_preview_recording_deletion(
                &admin_ctx,
                json!({ "camera_id": fixture.office_id, "recording_id": "rec-del-1" })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_list_maintenance_jobs(&viewer_ctx, json!({}))
                .unwrap_err()
                .code,
            ERROR_FORBIDDEN
        );

        // Recording without file_identity in catalog produces a blocked preview safely.
        let preview = tool_json(
            tool_preview_recording_deletion(
                &admin_ctx,
                json!({
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "recording_id": "rec-del-1",
                    "reason": "operator",
                }),
            )
            .unwrap(),
        );
        assert_eq!(preview["status"], "blocked");
        assert_eq!(preview["recording_count"], 1);

        let jobs = tool_json(tool_list_maintenance_jobs(&admin_ctx, json!({})).unwrap());
        assert_eq!(jobs["count"], 0);

        let invalid_scope = tool_preview_recording_deletion(
            &admin_ctx,
            json!({
                "camera_id": fixture.front_id,
                "recording_id": "rec-del-1",
                "start_ms": 1,
                "end_ms": 2,
            }),
        )
        .unwrap_err();
        assert_eq!(invalid_scope.code, ERROR_INVALID_PARAMS);

        let invalid_job_id = tool_confirm_recording_deletion(
            &admin_ctx,
            json!({
                "job_id": "nonexistent-job",
                "confirmation_nonce": "0".repeat(64),
                "confirmation_text": "DELETE 1",
                "expected_revision": 1,
            }),
        )
        .unwrap_err();
        assert_eq!(invalid_job_id.code, ERROR_INVALID_PARAMS);

        let missing_confirm = tool_confirm_recording_deletion(
            &admin_ctx,
            json!({
                "job_id": "0".repeat(32),
                "confirmation_nonce": "0".repeat(64),
                "confirmation_text": "DELETE 1",
                "expected_revision": 1,
            }),
        )
        .unwrap_err();
        assert_eq!(missing_confirm.code, ERROR_NOT_FOUND);

        // Populate catalog file identity + strict owner-only directory permissions to test full preview -> cancel and preview -> confirm -> delete.
        let rec_dir = fixture.dir.join("recordings");
        fixture
            .catalog
            .as_ref()
            .unwrap()
            .handle()
            .update_recording_path("rec-del-1", &rec_path, true)
            .unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("powershell.exe")
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/.github/scripts/protect-test-directory.ps1"
                ))
                .arg("-Directory")
                .arg(&rec_dir)
                .arg("-Recurse")
                .status()
                .unwrap()
                .success()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&rec_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        let prepared = tool_json(
            tool_preview_recording_deletion(
                &admin_ctx,
                json!({
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "recording_id": "rec-del-1",
                    "reason": "operator",
                }),
            )
            .unwrap(),
        );
        assert_eq!(prepared["status"], "prepared");
        let job_id = prepared["job_id"].as_str().unwrap().to_owned();
        let revision = prepared["revision"].as_u64().unwrap();
        let confirmation_text = prepared["confirmation_text"].as_str().unwrap().to_owned();

        let nonce1 = prepared["confirmation_nonce"].as_str().unwrap().to_owned();
        // Wrong confirmation nonce returns NotFound to avoid leaking job existence.
        let wrong_nonce = tool_confirm_recording_deletion(
            &admin_ctx,
            json!({
                "job_id": job_id,
                "confirmation_nonce": "0".repeat(64),
                "confirmation_text": confirmation_text,
                "expected_revision": revision,
            }),
        )
        .unwrap_err();
        assert_eq!(wrong_nonce.code, ERROR_NOT_FOUND);

        // Stale revision must fail with conflict.
        let wrong_revision = tool_confirm_recording_deletion(
            &admin_ctx,
            json!({
                "job_id": job_id,
                "confirmation_nonce": nonce1,
                "confirmation_text": confirmation_text,
                "expected_revision": revision + 1,
            }),
        )
        .unwrap_err();
        assert_eq!(wrong_revision.code, ERROR_CONFLICT);

        // Cancel prepared job and verify list + get reflect cancellation.
        let cancelled = tool_json(
            tool_cancel_maintenance_job(&admin_ctx, json!({ "job_id": job_id })).unwrap(),
        );
        assert_eq!(cancelled["status"], "cancelled");
        let fetched =
            tool_json(tool_get_maintenance_job(&admin_ctx, json!({ "job_id": job_id })).unwrap());
        assert_eq!(fetched["status"], "cancelled");
        let listed = tool_json(tool_list_maintenance_jobs(&admin_ctx, json!({})).unwrap());
        assert_eq!(listed["count"], 1);

        // Prepare a fresh job and confirm deletion end-to-end through the MCP background worker.
        let prepared2 = tool_json(
            tool_preview_recording_deletion(
                &admin_ctx,
                json!({
                    "camera_id": fixture.front_id,
                    "stream": "main",
                    "recording_id": "rec-del-1",
                    "reason": "operator",
                }),
            )
            .unwrap(),
        );
        assert_eq!(prepared2["status"], "prepared");
        let job2_id = prepared2["job_id"].as_str().unwrap().to_owned();
        let nonce2 = prepared2["confirmation_nonce"].as_str().unwrap().to_owned();
        let text2 = prepared2["confirmation_text"].as_str().unwrap().to_owned();
        let rev2 = prepared2["revision"].as_u64().unwrap();

        let confirmed = tool_json(
            tool_confirm_recording_deletion(
                &admin_ctx,
                json!({
                    "job_id": job2_id,
                    "confirmation_nonce": nonce2,
                    "confirmation_text": text2,
                    "expected_revision": rev2,
                }),
            )
            .unwrap(),
        );
        assert!(matches!(
            confirmed["status"].as_str(),
            Some("queued" | "working" | "staged" | "deleted")
        ));

        let wait_deadline = Instant::now() + Duration::from_secs(10);
        let final_status = loop {
            let status = tool_json(
                tool_get_maintenance_job(&admin_ctx, json!({ "job_id": job2_id })).unwrap(),
            );
            if status["status"] == "deleted" || Instant::now() >= wait_deadline {
                break status;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(final_status["status"], "deleted", "{final_status}");
        assert!(!rec_path.exists());
    }

    fn insert_test_event(
        catalog: &RecordingCatalog,
        id: &str,
        camera_id: &str,
        kind: &str,
        source: EventSource,
        start_time_ms: i64,
        thumbnail_filename: Option<&str>,
    ) {
        catalog
            .handle()
            .insert_event(crate::storage::metadata::TimelineEvent {
                id: id.to_owned(),
                revision: 1,
                camera_id: camera_id.to_owned(),
                stream: Some("main".to_owned()),
                source,
                kind: kind.to_owned(),
                start_time_ms,
                end_time_ms: Some(start_time_ms + 1_000),
                confidence: Some(0.9),
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: kind.to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: thumbnail_filename.map(ToOwned::to_owned),
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
    }

    #[test]
    fn event_deletion_enforces_destructive_gate_scope_and_two_step_guards() {
        let data_only = build_fixture(true, false);
        let admin = local_admin_identity();
        let data_only_ctx = make_ctx(&data_only, &admin, false);
        // allow_data_management alone MUST NOT allow permanent event deletion.
        assert_eq!(
            tool_preview_event_deletion(&data_only_ctx, json!({ "event_types": ["motion"] }))
                .unwrap_err()
                .code,
            ERROR_FORBIDDEN
        );

        let fixture = build_fixture(true, true);
        let mut cfg = fixture.state.mcp.config();
        cfg.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(cfg);
        let catalog = fixture.catalog.as_ref().unwrap();
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        insert_test_event(
            catalog,
            "ev-front-1",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 60_000,
            None,
        );
        insert_test_event(
            catalog,
            "ev-office-1",
            &fixture.office_id,
            "motion",
            EventSource::Camera,
            now_ms - 50_000,
            None,
        );

        let admin_ctx = make_ctx(&fixture, &admin, false);
        let readonly_ctx = make_ctx(&fixture, &admin, true);
        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);

        assert_eq!(
            tool_preview_event_deletion(&readonly_ctx, json!({ "event_types": ["motion"] }))
                .unwrap_err()
                .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_preview_event_deletion(&viewer_ctx, json!({ "event_types": ["motion"] }))
                .unwrap_err()
                .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_preview_event_deletion(
                &admin_ctx,
                json!({ "camera_ids": [fixture.office_id], "event_types": ["motion"] })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_preview_event_deletion(&admin_ctx, json!({}))
                .unwrap_err()
                .code,
            ERROR_INVALID_PARAMS
        );

        // Omitted camera_ids auto-narrows to data_camera_ids (front only, never office).
        let preview = tool_json(
            tool_preview_event_deletion(&admin_ctx, json!({ "event_types": ["motion"] })).unwrap(),
        );
        assert_eq!(preview["matched_count"], 1);
        assert_eq!(preview["camera_ids"], json!([fixture.front_id]));
        let plan_id = preview["plan_id"].as_str().unwrap().to_owned();
        let nonce = preview["confirmation_nonce"].as_str().unwrap().to_owned();
        let text = preview["confirmation_text"].as_str().unwrap().to_owned();
        let revision = preview["revision"].as_u64().unwrap();
        assert_eq!(text, "DELETE 1 EVENTS");

        // Wrong nonce -> NotFound; wrong phrase -> InvalidParams; wrong revision -> Conflict.
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": "0".repeat(64),
                    "confirmation_text": text,
                    "expected_revision": revision,
                })
            )
            .unwrap_err()
            .code,
            ERROR_NOT_FOUND
        );
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": nonce,
                    "confirmation_text": "DELETE 999 EVENTS",
                    "expected_revision": revision,
                })
            )
            .unwrap_err()
            .code,
            ERROR_INVALID_PARAMS
        );
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": nonce,
                    "confirmation_text": text,
                    "expected_revision": revision + 1,
                })
            )
            .unwrap_err()
            .code,
            ERROR_CONFLICT
        );

        // Narrowing data_camera_ids after preview blocks confirmation with Forbidden.
        let mut narrowed = fixture.state.mcp.config();
        narrowed.data_camera_ids = vec![fixture.office_id.clone()];
        fixture.state.mcp.apply_live_config(narrowed);
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": nonce,
                    "confirmation_text": text,
                    "expected_revision": revision,
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        let mut restored = fixture.state.mcp.config();
        restored.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(restored);

        // Unrelated live insert on another camera does NOT invalidate the prepared plan.
        insert_test_event(
            catalog,
            "ev-office-live",
            &fixture.office_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 5_000,
            None,
        );
        let confirmed = tool_json(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": nonce,
                    "confirmation_text": text,
                    "expected_revision": revision,
                }),
            )
            .unwrap(),
        );
        assert_eq!(confirmed["deleted_count"], 1);
        // Replaying the completed plan fails with Conflict.
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": plan_id,
                    "confirmation_nonce": nonce,
                    "confirmation_text": text,
                    "expected_revision": revision,
                })
            )
            .unwrap_err()
            .code,
            ERROR_CONFLICT
        );

        // Bookmarking a previewed event before confirm invalidates the plan with Conflict.
        insert_test_event(
            catalog,
            "ev-front-2",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 4_000,
            None,
        );
        let preview2 = tool_json(
            tool_preview_event_deletion(&admin_ctx, json!({ "event_ids": ["ev-front-2"] }))
                .unwrap(),
        );
        let _ = super::super::mcp_events::tool_manage_event_bookmarks(
            &admin_ctx,
            json!({
                "action": "set",
                "camera_id": fixture.front_id,
                "event_id": "ev-front-2",
                "expected_revision": 0,
                "note": "save me",
            }),
        )
        .unwrap();
        assert_eq!(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": preview2["plan_id"],
                    "confirmation_nonce": preview2["confirmation_nonce"],
                    "confirmation_text": preview2["confirmation_text"],
                    "expected_revision": preview2["revision"],
                })
            )
            .unwrap_err()
            .code,
            ERROR_CONFLICT
        );
    }

    #[test]
    fn event_deletion_purges_motion_preserves_pins_bookmarks_analytics_and_unlinks_thumbnails() {
        let mut fixture = build_fixture(true, true);
        let thumb_root = fixture.dir.join("thumbnails");
        std::fs::create_dir_all(&thumb_root).unwrap();
        fixture.state.storage_config.event_thumbnail_path = thumb_root.clone();
        let orphan_thumb = thumb_root.join("motion-1.jpg");
        let shared_thumb = thumb_root.join("shared.jpg");
        let outside_sentinel = fixture.dir.join("do-not-delete.jpg");
        std::fs::write(&orphan_thumb, b"orphan-jpeg").unwrap();
        std::fs::write(&shared_thumb, b"shared-jpeg").unwrap();
        std::fs::write(&outside_sentinel, b"outside-jpeg").unwrap();

        let catalog = fixture.catalog.as_ref().unwrap();
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        insert_test_event(
            catalog,
            "m-1",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 90_000,
            Some("motion-1.jpg"),
        );
        insert_test_event(
            catalog,
            "m-2",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 80_000,
            Some("shared.jpg"),
        );
        insert_test_event(
            catalog,
            "m-3",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 70_000,
            Some("../do-not-delete.jpg"),
        );
        insert_test_event(
            catalog,
            "m-pinned",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 60_000,
            None,
        );
        insert_test_event(
            catalog,
            "m-bookmarked",
            &fixture.front_id,
            "motion",
            EventSource::Camera,
            now_ms - 50_000,
            None,
        );
        insert_test_event(
            catalog,
            "p-keep",
            &fixture.front_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 40_000,
            Some("shared.jpg"),
        );

        let admin = local_admin_identity();
        let admin_ctx = make_ctx(&fixture, &admin, false);
        // Pin m-pinned and bookmark m-bookmarked.
        tool_manage_retention_pins(
            &admin_ctx,
            json!({
                "action": "create",
                "camera_id": fixture.front_id,
                "start_ms": now_ms - 65_000,
                "end_ms": now_ms - 55_000,
                "event_id": "m-pinned",
                "label": "incident",
            }),
        )
        .unwrap();
        super::super::mcp_events::tool_manage_event_bookmarks(
            &admin_ctx,
            json!({
                "action": "set",
                "camera_id": fixture.front_id,
                "event_id": "m-bookmarked",
                "expected_revision": 0,
                "note": "keep note",
            }),
        )
        .unwrap();

        // Wave 1 with limit=2 over 3 eligible motion events (m-pinned and m-bookmarked excluded).
        let wave1 = tool_json(
            tool_preview_event_deletion(
                &admin_ctx,
                json!({
                    "camera_ids": [fixture.front_id],
                    "event_types": ["motion"],
                    "origins": ["camera"],
                    "limit": 2,
                }),
            )
            .unwrap(),
        );
        assert_eq!(wave1["matched_count"], 2);
        assert_eq!(wave1["total_matching_count"], 3);
        assert_eq!(wave1["has_more"], true);
        assert_eq!(wave1["skipped_pinned_count"], 1);
        assert_eq!(wave1["skipped_bookmarked_count"], 1);

        let res1 = tool_json(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": wave1["plan_id"],
                    "confirmation_nonce": wave1["confirmation_nonce"],
                    "confirmation_text": wave1["confirmation_text"],
                    "expected_revision": wave1["revision"],
                }),
            )
            .unwrap(),
        );
        assert_eq!(res1["deleted_count"], 2);
        assert_eq!(res1["unlinked_thumbnails"], 1);
        assert!(!orphan_thumb.exists());
        assert!(shared_thumb.exists());

        // Wave 2 drains m-3; traversal filename "../do-not-delete.jpg" MUST NOT touch outside file.
        let wave2 = tool_json(
            tool_preview_event_deletion(
                &admin_ctx,
                json!({
                    "camera_ids": [fixture.front_id],
                    "event_types": ["motion"],
                    "origins": ["camera"],
                }),
            )
            .unwrap(),
        );
        assert_eq!(wave2["matched_count"], 1);
        assert_eq!(wave2["has_more"], false);
        let res2 = tool_json(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": wave2["plan_id"],
                    "confirmation_nonce": wave2["confirmation_nonce"],
                    "confirmation_text": wave2["confirmation_text"],
                    "expected_revision": wave2["revision"],
                }),
            )
            .unwrap(),
        );
        assert_eq!(res2["deleted_count"], 1);
        assert_eq!(res2["unlinked_thumbnails"], 0);
        assert!(outside_sentinel.exists());

        // Verify surviving events: m-pinned, m-bookmarked, p-keep = 3 events.
        assert!(catalog.handle().event_by_id("m-1").unwrap().is_none());
        assert!(catalog.handle().event_by_id("m-2").unwrap().is_none());
        assert!(catalog.handle().event_by_id("m-3").unwrap().is_none());
        assert!(catalog.handle().event_by_id("m-pinned").unwrap().is_some());
        assert!(
            catalog
                .handle()
                .event_by_id("m-bookmarked")
                .unwrap()
                .is_some()
        );
        assert!(catalog.handle().event_by_id("p-keep").unwrap().is_some());
        assert!(catalog.handle().reconcile_retention_events(256).unwrap());
        let search_after = super::super::mcp_events::search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "camera_id": fixture.front_id, "event_types": ["motion"], "limit": 20 }),
        )
        .unwrap();
        assert_eq!(search_after["count"], 2);

        // Verify analytics rollups remain Ready (NOT Degraded) with exact count = 3.
        let summary = tool_json(
            super::super::mcp_events::tool_get_activity_summary(
                &admin_ctx,
                json!({
                    "start_ms": now_ms - 3_600_000,
                    "end_ms": now_ms + 60_000,
                    "granularity": "hour",
                }),
            )
            .unwrap(),
        );
        assert_eq!(summary["totals"]["event_count"], 3);
        let analytics_status = catalog
            .handle()
            .analytics_status("UTC", crate::storage::analytics::WeekStart::Monday)
            .unwrap();
        assert_eq!(
            analytics_status.state,
            crate::storage::analytics::RollupState::Ready
        );

        // include_bookmarked: true removes m-bookmarked while still protecting m-pinned.
        let wave3 = tool_json(
            tool_preview_event_deletion(
                &admin_ctx,
                json!({
                    "camera_ids": [fixture.front_id],
                    "event_types": ["motion"],
                    "include_bookmarked": true,
                }),
            )
            .unwrap(),
        );
        assert_eq!(wave3["matched_count"], 1);
        assert_eq!(wave3["skipped_pinned_count"], 1);
        assert_eq!(wave3["skipped_bookmarked_count"], 0);
        let res3 = tool_json(
            tool_confirm_event_deletion(
                &admin_ctx,
                json!({
                    "plan_id": wave3["plan_id"],
                    "confirmation_nonce": wave3["confirmation_nonce"],
                    "confirmation_text": wave3["confirmation_text"],
                    "expected_revision": wave3["revision"],
                }),
            )
            .unwrap(),
        );
        assert_eq!(res3["deleted_count"], 1);
        assert!(
            catalog
                .handle()
                .event_by_id("m-bookmarked")
                .unwrap()
                .is_none()
        );
        assert!(catalog.handle().event_by_id("m-pinned").unwrap().is_some());

        let audit = fixture.state.access_manager.list_audit(64);
        assert!(audit.iter().any(|entry| entry.action == "event_delete"));
    }
}
