use super::{ApiPrincipal, ControlCommandError, ServerControlHandler, ServerState, error, proto};
use crate::{
    access::{AccessRole, ClientClassificationReason},
    server::ApiPrincipalIdentity,
    storage::long_term::inspection::Archive,
    webrtc::SessionId,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub(super) enum WorkerCaller {
    WebRtc(SessionId),
    Mcp(ClientClassificationReason),
}

pub(super) struct Permit(Arc<AtomicBool>);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn admit(state: &ServerState) -> Result<Permit, ControlCommandError> {
    let _configuration = state.config_update.try_lock().map_err(|_| {
        error(
            proto::ErrorCode::Rejected,
            409,
            "storage coordination is busy",
        )
    })?;
    if !cfg!(any(unix, windows)) {
        return Err(error(
            proto::ErrorCode::Unavailable,
            503,
            "recording removal is not qualified on this platform",
        ));
    }
    state
        .maintenance_active
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| {
            error(
                proto::ErrorCode::Rejected,
                409,
                "another recording maintenance job is running",
            )
        })?;
    let permit = Permit(Arc::clone(&state.maintenance_active));
    if !state.stored_media_cursors.lock().unwrap().is_empty() {
        return Err(error(
            proto::ErrorCode::Rejected,
            409,
            "close stored playback before recording maintenance",
        ));
    }
    if !state
        .stored_media_cursor_reservations
        .lock()
        .unwrap()
        .is_empty()
    {
        return Err(error(
            proto::ErrorCode::Rejected,
            409,
            "stored playback is opening",
        ));
    }
    if state
        .export_jobs
        .lock()
        .unwrap()
        .values()
        .any(|record| record.job.status == proto::ExportJobStatus::Running as i32)
    {
        return Err(error(
            proto::ErrorCode::Rejected,
            409,
            "wait for running exports before recording maintenance",
        ));
    }
    Ok(permit)
}

pub(super) fn start(
    handler: &ServerControlHandler,
    session_id: SessionId,
    principal: ApiPrincipal,
    id: String,
    permit: Permit,
) -> Result<(), ControlCommandError> {
    start_for_caller(
        handler,
        WorkerCaller::WebRtc(session_id),
        principal,
        id,
        permit,
    )
}

pub(super) fn start_for_caller(
    handler: &ServerControlHandler,
    caller: WorkerCaller,
    principal: ApiPrincipal,
    id: String,
    permit: Permit,
) -> Result<(), ControlCommandError> {
    let job = super::event_search_catalog(&handler.state)?
        .recording_deletion_intent(
            &principal.id(),
            super::jobs::Action::Read { id: id.clone() },
        )
        .map_err(super::catalog_error)?;
    let controller = ServerControlHandler::new(handler.state.clone(), handler.router_tx.clone());
    std::thread::Builder::new()
        .name("recording-maintenance".to_owned())
        .spawn(move || {
            let _permit = permit;
            let state = &controller.state;
            let result = run(&controller, caller, &principal, &job);
            if result.is_err()
                && let Some(catalog) = &state.catalog
                && catalog
                    .reject_recording_deletion(&principal.id(), &id)
                    .is_err()
            {
                tracing::warn!(job_id = id, "unable to persist maintenance worker failure");
            }
            match caller {
                WorkerCaller::WebRtc(session_id) => {
                    super::audit::record(&controller, session_id, &principal, &job, &result);
                }
                WorkerCaller::Mcp(classification) => {
                    super::audit::record_with_classification(
                        &controller,
                        classification,
                        &principal,
                        &job,
                        &result,
                    );
                }
            }
            if result.is_err() {
                tracing::warn!(
                    job_id = id,
                    "recording maintenance requires retry or inspection"
                );
            }
        })
        .map_err(|_| {
            error(
                proto::ErrorCode::Unavailable,
                503,
                "recording maintenance worker is unavailable",
            )
        })?;
    Ok(())
}

fn authorize_mcp_worker(state: &ServerState, principal: &ApiPrincipal) -> anyhow::Result<()> {
    anyhow::ensure!(state.mcp.enabled(), "MCP server was disabled");
    let config = state.mcp.config();
    anyhow::ensure!(
        config.allow_destructive_data_writes,
        "MCP destructive data writes were disabled"
    );
    anyhow::ensure!(
        principal.role == AccessRole::Administrator,
        "Administrator role is required"
    );
    match principal.identity {
        ApiPrincipalIdentity::Local(_) => Ok(()),
        ApiPrincipalIdentity::Credential { id, revision } => {
            let now_ms = i64::try_from(super::super::unix_time_ms()).unwrap_or(i64::MAX);
            anyhow::ensure!(
                state.access_manager.credential_role(id, revision, now_ms)
                    == Some(AccessRole::Administrator),
                "MCP credential is no longer an active Administrator"
            );
            Ok(())
        }
        ApiPrincipalIdentity::External { .. } => {
            anyhow::bail!("external browser principal cannot run MCP maintenance worker")
        }
    }
}

fn run(
    controller: &ServerControlHandler,
    caller: WorkerCaller,
    principal: &ApiPrincipal,
    job: &super::jobs::Job,
) -> anyhow::Result<crate::storage::catalog::maintenance::jobs::execution::Report> {
    let state = &controller.state;
    let _configuration = state
        .config_update
        .try_lock()
        .map_err(|_| anyhow::anyhow!("configuration is changing"))?;
    check_restore(state)?;
    let catalog = state
        .catalog
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("catalog unavailable"))?;
    let authorize = |unstaged| {
        match caller {
            WorkerCaller::WebRtc(session_id) => {
                let current = controller
                    .authorize_api_session(
                        session_id,
                        AccessRole::Administrator,
                        "recording_delete",
                    )
                    .map_err(|_| {
                        anyhow::anyhow!("recording maintenance authorization is unavailable")
                    })?;
                anyhow::ensure!(
                    current.id() == principal.id(),
                    "recording maintenance principal changed"
                );
            }
            WorkerCaller::Mcp(_) => authorize_mcp_worker(state, principal)?,
        }
        if unstaged {
            let exports = super::related_exports(state, &job.snapshot)
                .map_err(|_| anyhow::anyhow!("export relationships are unavailable"))?;
            anyhow::ensure!(
                exports == job.export_ids,
                "export relationships changed; preview again"
            );
        }
        Ok(())
    };
    if let Some(manager) = &state.storage_config.volume_runtime {
        catalog.execute_named_recording_deletion_authorized(
            &principal.id(),
            &job.id,
            manager,
            authorize,
        )
    } else {
        let archive = Archive::open(&state.storage_config.long_term_path)?;
        catalog.execute_recording_deletion_authorized(&principal.id(), &job.id, &archive, authorize)
    }
}

pub(super) fn check_restore(state: &ServerState) -> anyhow::Result<()> {
    if let Some(config_path) = &state.camera_config_path {
        let restore = crate::backup::active_restore(config_path, super::super::unix_time_ms())?;
        anyhow::ensure!(
            restore.is_none_or(|record| matches!(
                record.state,
                crate::backup::RestoreState::Complete | crate::backup::RestoreState::RolledBack
            )),
            "restore is active"
        );
    }
    Ok(())
}
