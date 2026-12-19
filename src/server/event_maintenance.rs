//! Server-side orchestration for durable, plan-then-confirm permanent event history deletion.
//!
//! Enforces restore/maintenance conflict fencing, maps catalog failures to HTTP/MCP error codes,
//! confines legacy thumbnail unlinks inside the canonical thumbnail directory, triggers managed
//! volume image retirement, and emits structured `event_delete` access audit entries.

use super::{
    ApiPrincipal, ControlCommandError, ServerState, event_search_catalog, record_access_audit,
    unix_time_ms,
};
use crate::{
    access::ClientClassificationReason,
    api::proto,
    storage::catalog::event_deletion::{
        EventDeletionConfirmRequest, EventDeletionFailure, EventDeletionFilter,
        EventDeletionPreview,
    },
};
use serde::Serialize;
use std::{
    path::{Component, Path},
    sync::atomic::Ordering,
};

/// Server-level outcome after a confirmed event deletion commits and cleans up thumbnails.
#[derive(Debug, Clone, Serialize)]
pub(super) struct EventDeletionExecutionOutcome {
    pub plan_id: String,
    pub deleted_count: usize,
    pub camera_ids: Vec<String>,
    pub unlinked_thumbnails: usize,
    pub retired_managed_images: usize,
    pub detached_managed_images: usize,
    pub completed_at_ms: i64,
}

/// Prepares a bounded event deletion preview for an authorized Administrator.
pub(super) fn preview_for_mcp(
    state: &ServerState,
    principal: &ApiPrincipal,
    filter: EventDeletionFilter,
) -> Result<EventDeletionPreview, ControlCommandError> {
    ensure_not_blocked_by_restore_or_maintenance(state)?;
    event_search_catalog(state)?
        .preview_event_deletion(&principal.id(), filter)
        .map_err(map_catalog_error)
}

/// Executes a previously previewed event deletion plan and cleans unreferenced thumbnails.
pub(super) fn confirm_for_mcp(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: EventDeletionConfirmRequest,
) -> Result<EventDeletionExecutionOutcome, ControlCommandError> {
    ensure_not_blocked_by_restore_or_maintenance(state)?;
    let result = event_search_catalog(state)?
        .confirm_event_deletion(request)
        .map_err(map_catalog_error)?;
    let unlinked_thumbnails = unlink_legacy_thumbnails(
        &state.storage_config.event_thumbnail_path,
        &result.unreferenced_legacy_thumbnails,
    );
    let retired_managed_images = retire_managed_images(state, &result.detached_managed_image_ids);
    record_access_audit(
        state,
        result.completed_at_ms,
        Some(&principal.id()),
        Some(principal.role),
        "event_delete",
        Some(&result.plan_id),
        "success",
        classification,
    );
    Ok(EventDeletionExecutionOutcome {
        plan_id: result.plan_id,
        deleted_count: result.deleted_count,
        camera_ids: result.camera_ids,
        unlinked_thumbnails,
        retired_managed_images,
        detached_managed_images: result.detached_managed_image_ids.len(),
        completed_at_ms: result.completed_at_ms,
    })
}

fn ensure_not_blocked_by_restore_or_maintenance(
    state: &ServerState,
) -> Result<(), ControlCommandError> {
    if state.maintenance_active.load(Ordering::Acquire) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "cannot delete event history while recording maintenance is active",
        ));
    }
    if let Some(config_path) = state.camera_config_path.as_deref()
        && crate::backup::active_restore(config_path, unix_time_ms())
            .ok()
            .flatten()
            .is_some()
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "cannot delete event history while a backup restore is active",
        ));
    }
    Ok(())
}

fn map_catalog_error(error: anyhow::Error) -> ControlCommandError {
    if let Some(failure) = error.downcast_ref::<EventDeletionFailure>() {
        let (code, status) = match failure {
            EventDeletionFailure::Invalid(_) => (proto::ErrorCode::InvalidRequest, 400),
            EventDeletionFailure::ScopeDenied => (proto::ErrorCode::Rejected, 403),
            EventDeletionFailure::NotFound => (proto::ErrorCode::NotFound, 404),
            EventDeletionFailure::Conflict(_) | EventDeletionFailure::Expired => {
                (proto::ErrorCode::Rejected, 409)
            }
        };
        return ControlCommandError::new(code, status, failure.to_string());
    }
    ControlCommandError::new(proto::ErrorCode::Internal, 500, error.to_string())
}

fn unlink_legacy_thumbnails(thumbnail_root: &Path, filenames: &[String]) -> usize {
    if filenames.is_empty() {
        return 0;
    }
    let Ok(canonical_root) = std::fs::canonicalize(thumbnail_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for filename in filenames {
        if !is_safe_single_filename(filename) {
            tracing::warn!(
                filename,
                "skipping unsafe event thumbnail filename during purge"
            );
            continue;
        }
        let candidate = canonical_root.join(filename);
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if !meta.file_type().is_file() {
            tracing::warn!(
                filename,
                "skipping non-regular event thumbnail during purge"
            );
            continue;
        }
        let Ok(canonical_candidate) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if canonical_candidate.parent() != Some(canonical_root.as_path()) {
            continue;
        }
        match std::fs::remove_file(&canonical_candidate) {
            Ok(()) => removed += 1,
            Err(error) => {
                tracing::warn!(%error, filename, "failed to unlink purged event thumbnail");
            }
        }
    }
    removed
}

fn is_safe_single_filename(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn retire_managed_images(state: &ServerState, object_ids: &[String]) -> usize {
    if object_ids.is_empty() {
        return 0;
    }
    let mut retired = 0usize;
    if let Some(runtime) = &state.storage_config.volume_runtime {
        for object_id in object_ids {
            match runtime.retire_unused_image(object_id) {
                Ok(true) => retired += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        object_id,
                        "managed event thumbnail retirement deferred to storage worker"
                    );
                }
            }
        }
    }
    if let Some(worker) = &state.storage_config.volume_mover
        && let Err(error) = worker.scan()
    {
        tracing::warn!(%error, "managed event thumbnail retirement scan deferred");
    }
    retired
}
