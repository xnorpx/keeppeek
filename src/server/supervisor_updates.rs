use super::{ApiPrincipal, ControlCommandError, ServerState, record_access_audit, unix_time_ms};
use crate::{
    access::{AccessRole, ClientClassificationReason},
    api::proto::{self, ok as control_ok},
    config::{UpdatesChannel, UpdatesConfig, UpdatesMode},
    health::{
        SupervisorChannelStatus, SupervisorModeStatus, SupervisorUpdateStateStatus,
        SupervisorUpdateStatus,
    },
};
use keeppeek_supervisor::{
    control::{
        ControlAction, LiveSupervisorStatus, SupervisorUpdateState, UpdatePolicy, UpdatePolicyMode,
        control_file_path, read_live_status, write_control_request,
    },
    fetch::{
        ChannelCheckReport, ComponentReleaseSource, check_remote_channel,
        is_cached_check_up_to_date, is_running_build_up_to_date,
    },
    manifest::{CURRENT_RUNNER_PROTOCOL_VERSION, ComponentKind, current_platform},
    slots::{CachedUpdateCheck, SlotStore, SupervisorState},
    version::{ReleaseVersion, SlotId, UpdateChannel, current_supervisor_version},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const MAX_CONFIG_PATH_DISPLAY_BYTES: usize = 4_096;

pub(super) trait UpdateChecker: Send + Sync {
    fn check_channel(
        &self,
        supervisor_root: &Path,
        channel: UpdateChannel,
        now_unix_secs: u64,
    ) -> Result<ChannelCheckReport, String>;
}

struct RealUpdateChecker {
    supervisor_version: ReleaseVersion,
}

impl UpdateChecker for RealUpdateChecker {
    fn check_channel(
        &self,
        supervisor_root: &Path,
        channel: UpdateChannel,
        now_unix_secs: u64,
    ) -> Result<ChannelCheckReport, String> {
        let store = SlotStore::new(supervisor_root);
        let source = ComponentReleaseSource::keeppeek_core();
        let platform = current_platform();
        check_remote_channel(
            &store,
            ComponentKind::Core,
            channel,
            &source,
            &platform,
            self.supervisor_version,
            now_unix_secs,
        )
        .map_err(|error| error.to_string())
    }
}

#[derive(Debug, Clone, Default)]
struct BuildProvenance {
    commit_sha: Option<String>,
    build_seq: Option<u64>,
    channel: Option<String>,
}

impl BuildProvenance {
    fn compiled() -> Self {
        let commit_sha = option_env!("KEEPPEEK_BUILD_COMMIT_SHA")
            .map(str::trim)
            .filter(|raw| !raw.is_empty() && !raw.eq_ignore_ascii_case("unknown"))
            .map(str::to_owned);
        let build_seq = option_env!("KEEPPEEK_BUILD_SEQ")
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|&seq| seq > 0);
        let channel = option_env!("KEEPPEEK_BUILD_CHANNEL")
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
            .map(str::to_owned);
        Self {
            commit_sha,
            build_seq,
            channel,
        }
    }
}

struct RunningBuildIdentity {
    version: ReleaseVersion,
    build_seq: Option<u64>,
    commit_sha: Option<String>,
    sha256_hex: Option<String>,
}

#[derive(Default)]
struct CachedCheckProjection {
    up_to_date: Option<bool>,
    update_available: Option<bool>,
    remote_tag: Option<String>,
    remote_version: Option<String>,
    remote_build_seq: Option<u64>,
    remote_commit_sha: Option<String>,
    requires_fresh_install: bool,
    breaking_runner_reason: Option<String>,
    installer_url: Option<String>,
}

#[derive(Clone)]
struct PolicyState {
    config: UpdatesConfig,
    updated_at_unix_ms: Option<u64>,
}

#[derive(Clone)]
pub(super) struct SupervisorRuntime {
    supervised: bool,
    supervisor_root: Option<PathBuf>,
    active_slot: Option<SlotId>,
    active_version: Option<ReleaseVersion>,
    host_supervisor_version: Option<ReleaseVersion>,
    runner_protocol_version: u32,
    build_provenance: BuildProvenance,
    policy: Arc<Mutex<PolicyState>>,
    checker: Arc<dyn UpdateChecker>,
    check_lock: Arc<Mutex<()>>,
    control_lock: Arc<Mutex<()>>,
}

impl SupervisorRuntime {
    #[must_use]
    pub(super) fn from_env_and_config(updates: &UpdatesConfig) -> Self {
        let host_supervisor_version = keeppeek_supervisor::host_supervisor_version_from_env();
        let runner_protocol_version = keeppeek_supervisor::runner_protocol_version_from_env()
            .unwrap_or(CURRENT_RUNNER_PROTOCOL_VERSION);
        let checker = Arc::new(RealUpdateChecker {
            supervisor_version: host_supervisor_version.unwrap_or_else(current_supervisor_version),
        });
        Self {
            supervised: keeppeek_supervisor::is_supervised_process(),
            supervisor_root: keeppeek_supervisor::supervisor_root_from_env(),
            active_slot: keeppeek_supervisor::active_slot_from_env(),
            active_version: keeppeek_supervisor::active_version_from_env(),
            host_supervisor_version,
            runner_protocol_version,
            build_provenance: BuildProvenance::compiled(),
            policy: Arc::new(Mutex::new(PolicyState {
                config: updates.clone(),
                updated_at_unix_ms: None,
            })),
            checker,
            check_lock: Arc::new(Mutex::new(())),
            control_lock: Arc::new(Mutex::new(())),
        }
    }

    #[must_use]
    pub(super) fn standalone(updates: &UpdatesConfig) -> Self {
        let checker = Arc::new(RealUpdateChecker {
            supervisor_version: current_supervisor_version(),
        });
        Self {
            supervised: false,
            supervisor_root: None,
            active_slot: None,
            active_version: None,
            host_supervisor_version: None,
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            build_provenance: BuildProvenance::compiled(),
            policy: Arc::new(Mutex::new(PolicyState {
                config: updates.clone(),
                updated_at_unix_ms: None,
            })),
            checker,
            check_lock: Arc::new(Mutex::new(())),
            control_lock: Arc::new(Mutex::new(())),
        }
    }

    const fn is_supervised(&self) -> bool {
        self.supervised
    }

    fn current_policy(&self) -> UpdatesConfig {
        self.policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    fn effective_policy(&self, live: Option<&LiveSupervisorStatus>) -> UpdatesConfig {
        let local = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if !self.supervised {
            return local.config;
        }
        let Some(live_status) = live else {
            return local.config;
        };
        if local
            .updated_at_unix_ms
            .is_some_and(|updated_at| live_status.updated_at_unix_ms < updated_at)
        {
            return local.config;
        }
        updates_config_from_live_policy(live_status.update_policy)
    }

    pub(super) fn set_policy(&self, config: UpdatesConfig, updated_at_unix_ms: u64) {
        let mut guard = self
            .policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.config = config;
        guard.updated_at_unix_ms = Some(updated_at_unix_ms);
    }

    fn standalone_status(&self, policy: &UpdatesConfig) -> SupervisorUpdateStatus {
        let configured_channel = policy.channel.map(channel_from_config);
        let (update_check_supported, update_check_unavailable_reason) =
            update_check_availability(false, None, None, configured_channel);
        let status_detail = build_status_detail(
            false,
            None,
            None,
            None,
            update_check_unavailable_reason.as_deref(),
        );
        SupervisorUpdateStatus {
            supervised: false,
            active_channel: None,
            configured_channel,
            update_mode: mode_from_config(policy.mode),
            update_check_supported,
            update_check_unavailable_reason,
            running_slot: None,
            running_version: None,
            pending_slot: None,
            pending_version: None,
            last_checked_unix_ms: None,
            allow_local: false,
            status_detail,
            build_commit_sha: self.build_provenance.commit_sha.clone(),
            build_seq: self.build_provenance.build_seq,
            build_channel: self.build_provenance.channel.clone(),
            supervisor_version: None,
            runner_protocol_version: self.runner_protocol_version,
            up_to_date: None,
            update_available: None,
            remote_tag: None,
            remote_version: None,
            remote_build_seq: None,
            remote_commit_sha: None,
            requires_fresh_install: false,
            breaking_runner_reason: None,
            installer_url: None,
            update_state: SupervisorUpdateStateStatus::Idle,
            last_update_error: None,
        }
    }

    fn resolve_running_identity(
        &self,
        running_slot: Option<&SlotId>,
        state: Option<&SupervisorState>,
        live: Option<&LiveSupervisorStatus>,
    ) -> RunningBuildIdentity {
        let provenance =
            self.supervisor_root
                .as_deref()
                .zip(running_slot)
                .and_then(|(root, slot)| {
                    SlotStore::new(root).read_slot_provenance(ComponentKind::Core, slot)
                });
        if let Some(prov) = provenance {
            return RunningBuildIdentity {
                version: prov.version,
                build_seq: prov
                    .build_seq
                    .or_else(|| running_slot.and_then(SlotId::build_seq))
                    .or(self.build_provenance.build_seq),
                commit_sha: prov
                    .commit_sha
                    .or_else(|| self.build_provenance.commit_sha.clone()),
                sha256_hex: Some(prov.sha256_hex),
            };
        }
        let version = self
            .active_version
            .or_else(|| live.and_then(|status| status.core.running_version))
            .or_else(|| running_slot.map(SlotId::version))
            .unwrap_or_else(compiled_package_version);
        let build_seq = running_slot
            .and_then(SlotId::build_seq)
            .or(self.build_provenance.build_seq);
        let sha256_hex = running_slot
            .map(|slot| slot.digest_prefix().to_owned())
            .or_else(|| state.and_then(|persisted| persisted.core.last_fallback_sha256.clone()));
        RunningBuildIdentity {
            version,
            build_seq,
            commit_sha: self.build_provenance.commit_sha.clone(),
            sha256_hex,
        }
    }

    fn load_disk_snapshots(&self) -> (Option<SupervisorState>, Option<LiveSupervisorStatus>) {
        let state = self
            .supervisor_root
            .as_deref()
            .and_then(|root| SlotStore::new(root).load_state().ok());
        let live = self
            .supervisor_root
            .as_deref()
            .and_then(|root| read_live_status(root).ok().flatten());
        (state, live)
    }

    #[must_use]
    pub(super) fn status(&self) -> SupervisorUpdateStatus {
        if !self.supervised {
            return self.standalone_status(&self.current_policy());
        }
        let (state, live) = self.load_disk_snapshots();
        let policy = self.effective_policy(live.as_ref());
        let running_slot = self.active_slot.clone().or_else(|| {
            live.as_ref()
                .and_then(|status| status.core.running_slot.clone())
        });
        let active_channel = resolve_active_channel(
            true,
            running_slot.as_ref(),
            policy.channel,
            state.as_ref().and_then(|s| s.core.fetch_cache.last_channel),
        );
        let configured_channel = policy.channel.map(channel_from_config);
        let (update_check_supported, update_check_unavailable_reason) = update_check_availability(
            true,
            self.supervisor_root.as_deref(),
            active_channel,
            configured_channel,
        );
        let running =
            self.resolve_running_identity(running_slot.as_ref(), state.as_ref(), live.as_ref());
        let active_check = resolve_active_cached_check(
            resolve_target_channel_option(active_channel, policy.channel),
            live.as_ref(),
            state.as_ref(),
        );
        let projected = project_cached_check(&running, active_check);
        let pending = state.as_ref().and_then(|s| s.core.pending.as_ref());
        let last_checked_unix_ms = active_check
            .map(|check| check.checked_at_unix_secs)
            .or_else(|| {
                state
                    .as_ref()
                    .and_then(|s| s.core.fetch_cache.last_checked_unix_secs)
            })
            .map(|secs| secs.saturating_mul(1_000));
        let last_update_error = live
            .as_ref()
            .and_then(|status| status.last_update_error.clone());
        let status_detail = build_status_detail(
            true,
            pending.map(|p| p.version),
            projected.breaking_runner_reason.as_deref(),
            last_update_error.as_deref(),
            update_check_unavailable_reason.as_deref(),
        );
        SupervisorUpdateStatus {
            supervised: true,
            active_channel,
            configured_channel,
            update_mode: mode_from_config(policy.mode),
            update_check_supported,
            update_check_unavailable_reason,
            running_slot: running_slot.map(|slot| slot.to_string()),
            running_version: Some(running.version.to_string()),
            pending_slot: pending.map(|p| p.slot.to_string()),
            pending_version: pending.map(|p| p.version.to_string()),
            last_checked_unix_ms,
            allow_local: live.as_ref().is_some_and(|status| status.allow_local),
            status_detail,
            build_commit_sha: running.commit_sha,
            build_seq: running.build_seq,
            build_channel: self.build_provenance.channel.clone(),
            supervisor_version: live
                .as_ref()
                .map(|status| status.supervisor_version.clone())
                .or_else(|| self.host_supervisor_version.map(|v| v.to_string())),
            runner_protocol_version: live
                .as_ref()
                .map_or(self.runner_protocol_version, |s| s.runner_protocol_version),
            up_to_date: projected.up_to_date,
            update_available: projected.update_available,
            remote_tag: projected.remote_tag,
            remote_version: projected.remote_version,
            remote_build_seq: projected.remote_build_seq,
            remote_commit_sha: projected.remote_commit_sha,
            requires_fresh_install: projected.requires_fresh_install,
            breaking_runner_reason: projected.breaking_runner_reason,
            installer_url: projected.installer_url,
            update_state: resolve_update_state(live.as_ref(), pending.is_some()),
            last_update_error,
        }
    }

    pub(super) fn check_updates(
        &self,
        requested_channel: Option<UpdateChannel>,
    ) -> Result<proto::CheckForUpdatesResult, ControlCommandError> {
        let _guard = self
            .check_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = self.require_supervised_root(
            "update checks require KeepPeek to run under a KeepPeek supervisor",
        )?;
        let (_, live_before) = self.load_disk_snapshots();
        let policy = self.effective_policy(live_before.as_ref());
        let status_before = self.status();
        let target_channel = resolve_remote_target_channel(
            requested_channel,
            status_before.active_channel,
            policy.channel,
        )?;
        let now_ms = unix_time_ms();
        let now_secs = now_ms / 1_000;
        let report = self
            .checker
            .check_channel(root, target_channel, now_secs)
            .map_err(|detail| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    502,
                    format!("update check failed: {detail}"),
                )
            })?;
        let _ = SlotStore::new(root).record_fetch_check_result(
            ComponentKind::Core,
            target_channel,
            report.etag.clone(),
            report.to_cached_check(now_secs),
        );
        let (state, live) = self.load_disk_snapshots();
        let running_slot = self.active_slot.clone().or_else(|| {
            live.as_ref()
                .and_then(|status| status.core.running_slot.clone())
        });
        let running =
            self.resolve_running_identity(running_slot.as_ref(), state.as_ref(), live.as_ref());
        let (up_to_date, update_available) = evaluate_update_availability(&running, &report);
        let supervisor_snapshot = proto_supervisor_status(&self.status());
        Ok(proto::CheckForUpdatesResult {
            channel: proto_channel(Some(channel_from_supervisor(target_channel))),
            current_version: running.version.to_string(),
            not_modified: report.not_modified,
            compatible_tag: report.compatible_tag,
            compatible_version: report.compatible_version.map(|v| v.to_string()),
            signed_manifest_available: report.signed_manifest_available,
            standalone_binary_available: report.standalone_binary_available,
            newer_major_version: report.newer_major_available.map(|v| v.to_string()),
            requires_fresh_install: report.requires_fresh_install,
            checked_at_unix_ms: now_ms,
            update_available,
            supervisor: Some(supervisor_snapshot),
            compatible_build_seq: report.compatible_build_seq,
            compatible_commit_sha: report.compatible_commit_sha,
            up_to_date,
            breaking_runner_reason: report.breaking_runner_reason,
            installer_url: report.installer_url,
            current_commit_sha: running.commit_sha,
            current_build_seq: running.build_seq,
        })
    }

    pub(super) fn apply_update(
        &self,
        requested_channel: Option<UpdateChannel>,
    ) -> Result<proto::ApplyUpdateResult, ControlCommandError> {
        let root = self.require_supervised_root(
            "applying updates requires KeepPeek to run under a KeepPeek supervisor",
        )?;
        let (state, live) = self.load_disk_snapshots();
        let policy = self.effective_policy(live.as_ref());
        let status_before = self.status();
        let target_channel = resolve_remote_target_channel(
            requested_channel,
            status_before.active_channel,
            policy.channel,
        )?;
        let running_slot = self.active_slot.clone().or_else(|| {
            live.as_ref()
                .and_then(|status| status.core.running_slot.clone())
        });
        let running =
            self.resolve_running_identity(running_slot.as_ref(), state.as_ref(), live.as_ref());
        if let Some(cached) =
            resolve_active_cached_check(Some(target_channel), live.as_ref(), state.as_ref())
        {
            let (_, in_place_available) = evaluate_cached_update_availability(&running, cached);
            if let Some(reason) = cached.breaking_runner_reason.as_ref() {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    409,
                    reason.clone(),
                ));
            }
            if cached.requires_fresh_install && !in_place_available {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    409,
                    "candidate update requires a fresh KeepPeek installer instead of an in-place update",
                ));
            }
        }
        let _control_guard = self
            .control_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if control_file_path(root, ComponentKind::Core).exists() {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "supervisor request pending, retry",
            ));
        }
        write_control_request(
            root,
            ComponentKind::Core,
            ControlAction::ApplyUpdate {
                channel: target_channel,
            },
        )
        .map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("failed to queue supervisor update: {error}"),
            )
        })?;
        drop(_control_guard);
        Ok(proto::ApplyUpdateResult {
            channel: proto_channel(Some(channel_from_supervisor(target_channel))),
            queued: true,
            detail: format!("Queued supervisor update for the {target_channel} channel."),
            supervisor: Some(proto_supervisor_status(&self.status())),
        })
    }

    fn require_supervised_root(
        &self,
        standalone_message: &'static str,
    ) -> Result<&Path, ControlCommandError> {
        if !self.supervised {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                standalone_message,
            ));
        }
        self.supervisor_root.as_deref().ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "supervisor root directory is unavailable",
            )
        })
    }

    pub(super) fn signal_reload_policy(&self) {
        if !self.supervised {
            return;
        }
        let Some(root) = self.supervisor_root.as_deref() else {
            return;
        };
        let _control_guard = self
            .control_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if control_file_path(root, ComponentKind::Core).exists() {
            tracing::warn!(
                "saved [updates] settings, but skipped supervisor reload signal because a supervisor control request is already pending"
            );
            return;
        }
        if let Err(error) =
            write_control_request(root, ComponentKind::Core, ControlAction::ReloadPolicy)
        {
            tracing::warn!(
                %error,
                "saved [updates] settings, but failed to signal supervisor policy reload"
            );
        }
    }
}

pub(super) fn dispatch_check_for_updates(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: &proto::CheckForUpdates,
    now_ms: i64,
) -> Result<control_ok::Result, ControlCommandError> {
    require_administrator(principal, "check for updates")?;
    let requested_channel = parse_requested_channel(request.channel)?;
    match state.supervisor_runtime.check_updates(requested_channel) {
        Ok(result) => {
            let channel_label = proto_channel_label(result.channel);
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_check",
                Some(channel_label),
                "success",
                classification,
            );
            Ok(control_ok::Result::CheckForUpdatesResult(result))
        }
        Err(error) => {
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_check",
                None,
                "failed",
                classification,
            );
            Err(error)
        }
    }
}

pub(super) fn dispatch_set_update_settings(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: &proto::SetUpdateSettings,
    now_ms: i64,
) -> Result<control_ok::Result, ControlCommandError> {
    require_administrator(principal, "change update settings")?;
    match apply_update_settings_locked(state, request) {
        Ok((next_policy, updated)) => {
            let target = format_policy_audit_target(&next_policy);
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_settings",
                Some(&target),
                "success",
                classification,
            );
            Ok(control_ok::Result::SetUpdateSettingsResult(
                proto::SetUpdateSettingsResult {
                    supervisor: Some(proto_supervisor_status(&updated)),
                },
            ))
        }
        Err(error) => {
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_settings",
                None,
                "failed",
                classification,
            );
            Err(error)
        }
    }
}

fn apply_update_settings_locked(
    state: &ServerState,
    request: &proto::SetUpdateSettings,
) -> Result<(UpdatesConfig, SupervisorUpdateStatus), ControlCommandError> {
    let _config_lock = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_policy = state.supervisor_runtime.current_policy();
    let next_policy = parse_update_settings_request(request, &current_policy)?;
    match state.camera_config_path.as_deref() {
        Some(config_path) => {
            crate::config::update_updates_settings(
                config_path,
                next_policy.channel,
                next_policy.mode,
            )
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to save update settings: {error}"),
                )
            })?;
        }
        None if state.supervisor_runtime.is_supervised() => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "changing update settings on a supervised server requires a persisted configuration file",
            ));
        }
        None => {}
    }
    state
        .supervisor_runtime
        .set_policy(next_policy.clone(), unix_time_ms());
    state.supervisor_runtime.signal_reload_policy();
    let updated = state.supervisor_runtime.status();
    Ok((next_policy, updated))
}

pub(super) fn dispatch_apply_update(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: &proto::ApplyUpdate,
    now_ms: i64,
) -> Result<control_ok::Result, ControlCommandError> {
    require_administrator(principal, "apply updates")?;
    let requested_channel = match parse_requested_channel(request.channel) {
        Ok(channel) => channel,
        Err(error) => {
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_apply",
                None,
                "failed",
                classification,
            );
            return Err(error);
        }
    };
    match state.supervisor_runtime.apply_update(requested_channel) {
        Ok(result) => {
            let channel_label = proto_channel_label(result.channel);
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_apply",
                Some(channel_label),
                "success",
                classification,
            );
            Ok(control_ok::Result::ApplyUpdateResult(result))
        }
        Err(error) => {
            record_access_audit(
                state,
                now_ms,
                Some(&principal.id()),
                Some(principal.role),
                "server_update_apply",
                None,
                "failed",
                classification,
            );
            Err(error)
        }
    }
}

/// Returns a display-safe configuration file path, rejecting secrets files and control chars.
#[must_use]
pub(super) fn sanitized_config_file_path(path: Option<&Path>) -> Option<String> {
    let path = path?;
    if path.as_os_str().is_empty() {
        return None;
    }
    if path.file_name().and_then(|name| name.to_str()) == Some("secrets.toml") {
        return None;
    }
    let rendered = path.display().to_string();
    if rendered.len() > MAX_CONFIG_PATH_DISPLAY_BYTES
        || rendered.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return None;
    }
    Some(rendered)
}

#[must_use]
pub(super) fn proto_supervisor_status(
    status: &SupervisorUpdateStatus,
) -> proto::SupervisorStatusSnapshot {
    proto::SupervisorStatusSnapshot {
        supervised: status.supervised,
        active_channel: proto_channel(status.active_channel),
        configured_channel: proto_channel(status.configured_channel),
        update_mode: proto_mode(status.update_mode),
        update_check_supported: status.update_check_supported,
        update_check_unavailable_reason: status.update_check_unavailable_reason.clone(),
        running_slot: status.running_slot.clone(),
        running_version: status.running_version.clone(),
        pending_slot: status.pending_slot.clone(),
        pending_version: status.pending_version.clone(),
        last_checked_unix_ms: status.last_checked_unix_ms,
        allow_local: status.allow_local,
        status_detail: status.status_detail.clone(),
        build_commit_sha: status.build_commit_sha.clone(),
        build_seq: status.build_seq,
        build_channel: status.build_channel.clone(),
        supervisor_version: status.supervisor_version.clone(),
        runner_protocol_version: status.runner_protocol_version,
        up_to_date: status.up_to_date,
        update_available: status.update_available,
        remote_tag: status.remote_tag.clone(),
        remote_version: status.remote_version.clone(),
        remote_build_seq: status.remote_build_seq,
        remote_commit_sha: status.remote_commit_sha.clone(),
        requires_fresh_install: status.requires_fresh_install,
        breaking_runner_reason: status.breaking_runner_reason.clone(),
        installer_url: status.installer_url.clone(),
        update_state: proto_update_state(status.update_state),
        last_update_error: status.last_update_error.clone(),
    }
}

fn require_administrator(
    principal: &ApiPrincipal,
    action: &str,
) -> Result<(), ControlCommandError> {
    if principal.role != AccessRole::Administrator {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            format!("administrator access is required to {action}"),
        ));
    }
    Ok(())
}

fn compiled_package_version() -> ReleaseVersion {
    env!("CARGO_PKG_VERSION")
        .parse()
        .unwrap_or_else(|_| current_supervisor_version())
}

const fn channel_from_config(channel: UpdatesChannel) -> SupervisorChannelStatus {
    match channel {
        UpdatesChannel::Release => SupervisorChannelStatus::Release,
        UpdatesChannel::Main => SupervisorChannelStatus::Main,
    }
}

const fn channel_from_supervisor(channel: UpdateChannel) -> SupervisorChannelStatus {
    match channel {
        UpdateChannel::Release => SupervisorChannelStatus::Release,
        UpdateChannel::Main => SupervisorChannelStatus::Main,
        UpdateChannel::Local => SupervisorChannelStatus::Local,
    }
}

const fn mode_from_config(mode: UpdatesMode) -> SupervisorModeStatus {
    match mode {
        UpdatesMode::Manual => SupervisorModeStatus::Manual,
        UpdatesMode::Notify => SupervisorModeStatus::Notify,
        UpdatesMode::Auto => SupervisorModeStatus::Auto,
    }
}

const fn updates_config_from_live_policy(policy: UpdatePolicy) -> UpdatesConfig {
    let channel = match policy.channel {
        Some(UpdateChannel::Release) => Some(UpdatesChannel::Release),
        Some(UpdateChannel::Main) => Some(UpdatesChannel::Main),
        Some(UpdateChannel::Local) | None => None,
    };
    let mode = match policy.mode {
        UpdatePolicyMode::Manual => UpdatesMode::Manual,
        UpdatePolicyMode::Notify => UpdatesMode::Notify,
        UpdatePolicyMode::Auto => UpdatesMode::Auto,
    };
    UpdatesConfig { channel, mode }
}

const fn update_state_from_supervisor(state: SupervisorUpdateState) -> SupervisorUpdateStateStatus {
    match state {
        SupervisorUpdateState::Idle => SupervisorUpdateStateStatus::Idle,
        SupervisorUpdateState::Checking => SupervisorUpdateStateStatus::Checking,
        SupervisorUpdateState::Downloading => SupervisorUpdateStateStatus::Downloading,
        SupervisorUpdateState::Staged => SupervisorUpdateStateStatus::Staged,
        SupervisorUpdateState::Applying => SupervisorUpdateStateStatus::Applying,
        SupervisorUpdateState::Error => SupervisorUpdateStateStatus::Error,
    }
}

const fn resolve_update_state(
    live: Option<&LiveSupervisorStatus>,
    has_pending: bool,
) -> SupervisorUpdateStateStatus {
    match live {
        Some(status) => update_state_from_supervisor(status.update_state),
        None if has_pending => SupervisorUpdateStateStatus::Staged,
        None => SupervisorUpdateStateStatus::Idle,
    }
}

const fn proto_channel(channel: Option<SupervisorChannelStatus>) -> i32 {
    match channel {
        None => proto::SupervisorUpdateChannel::Unspecified as i32,
        Some(SupervisorChannelStatus::Release) => proto::SupervisorUpdateChannel::Release as i32,
        Some(SupervisorChannelStatus::Main) => proto::SupervisorUpdateChannel::Main as i32,
        Some(SupervisorChannelStatus::Local) => proto::SupervisorUpdateChannel::Local as i32,
    }
}

const fn proto_mode(mode: SupervisorModeStatus) -> i32 {
    match mode {
        SupervisorModeStatus::Manual => proto::SupervisorUpdateMode::Manual as i32,
        SupervisorModeStatus::Notify => proto::SupervisorUpdateMode::Notify as i32,
        SupervisorModeStatus::Auto => proto::SupervisorUpdateMode::Auto as i32,
    }
}

const fn proto_update_state(state: SupervisorUpdateStateStatus) -> i32 {
    match state {
        SupervisorUpdateStateStatus::Idle => proto::SupervisorUpdateState::Idle as i32,
        SupervisorUpdateStateStatus::Checking => proto::SupervisorUpdateState::Checking as i32,
        SupervisorUpdateStateStatus::Downloading => {
            proto::SupervisorUpdateState::Downloading as i32
        }
        SupervisorUpdateStateStatus::Staged => proto::SupervisorUpdateState::Staged as i32,
        SupervisorUpdateStateStatus::Applying => proto::SupervisorUpdateState::Applying as i32,
        SupervisorUpdateStateStatus::Error => proto::SupervisorUpdateState::Error as i32,
    }
}

fn proto_channel_label(value: i32) -> &'static str {
    match proto::SupervisorUpdateChannel::try_from(value) {
        Ok(proto::SupervisorUpdateChannel::Release) => "release",
        Ok(proto::SupervisorUpdateChannel::Main) => "main",
        Ok(proto::SupervisorUpdateChannel::Local) => "local",
        _ => "unspecified",
    }
}

fn format_policy_audit_target(policy: &UpdatesConfig) -> String {
    let mode = match policy.mode {
        UpdatesMode::Manual => "manual",
        UpdatesMode::Notify => "notify",
        UpdatesMode::Auto => "auto",
    };
    match policy.channel {
        Some(UpdatesChannel::Release) => format!("release/{mode}"),
        Some(UpdatesChannel::Main) => format!("main/{mode}"),
        None => mode.to_owned(),
    }
}

const fn resolve_active_channel(
    supervised: bool,
    running_slot: Option<&SlotId>,
    configured_channel: Option<UpdatesChannel>,
    last_checked_channel: Option<UpdateChannel>,
) -> Option<SupervisorChannelStatus> {
    if !supervised {
        return None;
    }
    if let Some(slot) = running_slot {
        return Some(channel_from_supervisor(slot.channel()));
    }
    if let Some(channel) = configured_channel {
        return Some(channel_from_config(channel));
    }
    if let Some(channel) = last_checked_channel {
        return Some(channel_from_supervisor(channel));
    }
    Some(SupervisorChannelStatus::Release)
}

const fn resolve_target_channel_option(
    active_channel: Option<SupervisorChannelStatus>,
    configured_channel: Option<UpdatesChannel>,
) -> Option<UpdateChannel> {
    match configured_channel {
        Some(UpdatesChannel::Release) => Some(UpdateChannel::Release),
        Some(UpdatesChannel::Main) => Some(UpdateChannel::Main),
        None => match active_channel {
            Some(SupervisorChannelStatus::Release) => Some(UpdateChannel::Release),
            Some(SupervisorChannelStatus::Main) => Some(UpdateChannel::Main),
            Some(SupervisorChannelStatus::Local) | None => None,
        },
    }
}

fn resolve_active_cached_check<'a>(
    target_channel: Option<UpdateChannel>,
    live: Option<&'a LiveSupervisorStatus>,
    state: Option<&'a SupervisorState>,
) -> Option<&'a CachedUpdateCheck> {
    let channel = target_channel?;
    let live_check = live
        .and_then(|status| status.last_check.as_ref())
        .filter(|check| check.channel == channel);
    let state_check = state.and_then(|persisted| {
        persisted
            .core
            .fetch_cache
            .cached_check_for(channel)
            .or_else(|| {
                persisted
                    .core
                    .fetch_cache
                    .last_check
                    .as_ref()
                    .filter(|check| check.channel == channel)
            })
    });
    match (live_check, state_check) {
        (Some(live_item), Some(state_item)) => {
            if live_item.checked_at_unix_secs >= state_item.checked_at_unix_secs {
                Some(live_item)
            } else {
                Some(state_item)
            }
        }
        (Some(live_item), None) => Some(live_item),
        (None, Some(state_item)) => Some(state_item),
        (None, None) => None,
    }
}

fn project_cached_check(
    running: &RunningBuildIdentity,
    active_check: Option<&CachedUpdateCheck>,
) -> CachedCheckProjection {
    let Some(check) = active_check else {
        return CachedCheckProjection::default();
    };
    let (up_to_date, update_available) = evaluate_cached_update_availability(running, check);
    CachedCheckProjection {
        up_to_date: Some(up_to_date),
        update_available: Some(update_available),
        remote_tag: check.remote_tag.clone(),
        remote_version: check.remote_version.map(|v| v.to_string()),
        remote_build_seq: check.remote_build_seq,
        remote_commit_sha: check.remote_commit_sha.clone(),
        requires_fresh_install: check.requires_fresh_install,
        breaking_runner_reason: check.breaking_runner_reason.clone(),
        installer_url: check.installer_url.clone(),
    }
}

fn update_check_availability(
    supervised: bool,
    supervisor_root: Option<&Path>,
    active_channel: Option<SupervisorChannelStatus>,
    configured_channel: Option<SupervisorChannelStatus>,
) -> (bool, Option<String>) {
    if !supervised {
        return (
            false,
            Some(
                "Running as a standalone binary; supervisor update management is not active."
                    .to_owned(),
            ),
        );
    }
    if supervisor_root.is_none() {
        return (
            false,
            Some("Supervisor root directory is unavailable.".to_owned()),
        );
    }
    if active_channel == Some(SupervisorChannelStatus::Local) && configured_channel.is_none() {
        return (
            false,
            Some("Local development builds do not use remote release checks.".to_owned()),
        );
    }
    (true, None)
}

fn build_status_detail(
    supervised: bool,
    pending_version: Option<ReleaseVersion>,
    breaking_runner_reason: Option<&str>,
    last_update_error: Option<&str>,
    unavailable_reason: Option<&str>,
) -> Option<String> {
    if !supervised {
        return unavailable_reason.map(str::to_owned);
    }
    if let Some(version) = pending_version {
        return Some(format!(
            "Update {version} is staged and will activate on next supervisor restart."
        ));
    }
    if let Some(reason) = breaking_runner_reason {
        return Some(reason.to_owned());
    }
    if let Some(error) = last_update_error {
        return Some(error.to_owned());
    }
    unavailable_reason.map(str::to_owned)
}

fn parse_requested_channel(raw: i32) -> Result<Option<UpdateChannel>, ControlCommandError> {
    match proto::SupervisorUpdateChannel::try_from(raw) {
        Ok(proto::SupervisorUpdateChannel::Unspecified) => Ok(None),
        Ok(proto::SupervisorUpdateChannel::Release) => Ok(Some(UpdateChannel::Release)),
        Ok(proto::SupervisorUpdateChannel::Main) => Ok(Some(UpdateChannel::Main)),
        Ok(proto::SupervisorUpdateChannel::Local) => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "remote updates only support release or main channels",
        )),
        Err(_) => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "unknown supervisor update channel",
        )),
    }
}

fn parse_update_settings_request(
    request: &proto::SetUpdateSettings,
    current: &UpdatesConfig,
) -> Result<UpdatesConfig, ControlCommandError> {
    let mode = match proto::SupervisorUpdateMode::try_from(request.mode) {
        Ok(proto::SupervisorUpdateMode::Manual) => UpdatesMode::Manual,
        Ok(proto::SupervisorUpdateMode::Notify) => UpdatesMode::Notify,
        Ok(proto::SupervisorUpdateMode::Auto) => UpdatesMode::Auto,
        Ok(proto::SupervisorUpdateMode::Unspecified) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "update mode must be manual, notify, or auto",
            ));
        }
        Err(_) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "unknown supervisor update mode",
            ));
        }
    };
    let channel = match proto::SupervisorUpdateChannel::try_from(request.channel) {
        Ok(proto::SupervisorUpdateChannel::Release) => Some(UpdatesChannel::Release),
        Ok(proto::SupervisorUpdateChannel::Main) => Some(UpdatesChannel::Main),
        Ok(proto::SupervisorUpdateChannel::Local) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "update settings only support release or main channels",
            ));
        }
        Ok(proto::SupervisorUpdateChannel::Unspecified) => {
            if mode == UpdatesMode::Manual {
                current.channel
            } else {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "update channel must be release or main for notify or auto mode",
                ));
            }
        }
        Err(_) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "unknown supervisor update channel",
            ));
        }
    };
    Ok(UpdatesConfig { channel, mode })
}

fn resolve_remote_target_channel(
    requested: Option<UpdateChannel>,
    active_channel: Option<SupervisorChannelStatus>,
    configured_channel: Option<UpdatesChannel>,
) -> Result<UpdateChannel, ControlCommandError> {
    if let Some(channel) = requested {
        return Ok(channel);
    }
    resolve_target_channel_option(active_channel, configured_channel).ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "local development builds do not use remote release checks",
        )
    })
}

fn evaluate_update_availability(
    running: &RunningBuildIdentity,
    report: &ChannelCheckReport,
) -> (bool, bool) {
    let up_to_date = is_running_build_up_to_date(
        running.version,
        running.build_seq,
        running.commit_sha.as_deref(),
        running.sha256_hex.as_deref(),
        report,
    );
    let in_place_blocked = report.breaking_runner_reason.is_some()
        || !report.signed_manifest_available
        || report.compatible_tag.is_none()
        || (report.channel == UpdateChannel::Main && report.requires_fresh_install);
    if up_to_date || in_place_blocked {
        return (up_to_date, false);
    }
    let compatible_only = ChannelCheckReport {
        requires_fresh_install: false,
        ..report.clone()
    };
    let compatible_up_to_date = is_running_build_up_to_date(
        running.version,
        running.build_seq,
        running.commit_sha.as_deref(),
        running.sha256_hex.as_deref(),
        &compatible_only,
    );
    (up_to_date, !compatible_up_to_date)
}

fn evaluate_cached_update_availability(
    running: &RunningBuildIdentity,
    cached: &CachedUpdateCheck,
) -> (bool, bool) {
    let up_to_date = is_cached_check_up_to_date(
        running.version,
        running.build_seq,
        running.commit_sha.as_deref(),
        running.sha256_hex.as_deref(),
        cached,
    );
    let in_place_blocked = cached.breaking_runner_reason.is_some()
        || !cached.signed_manifest_available
        || cached.remote_tag.is_none()
        || (cached.channel == UpdateChannel::Main && cached.requires_fresh_install);
    if up_to_date || in_place_blocked {
        return (up_to_date, false);
    }
    let compatible_only = CachedUpdateCheck {
        requires_fresh_install: false,
        ..cached.clone()
    };
    let compatible_up_to_date = is_cached_check_up_to_date(
        running.version,
        running.build_seq,
        running.commit_sha.as_deref(),
        running.sha256_hex.as_deref(),
        &compatible_only,
    );
    (up_to_date, !compatible_up_to_date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::proto::request as control_request;
    use crate::server::{health_snapshot::proto_health_snapshot, server_health};
    use crate::webrtc::ControlRequestHandler as _;
    use keeppeek_supervisor::{
        control::{CONTROL_SCHEMA_VERSION_V1, take_control_request, write_live_status},
        slots::PendingUpgrade,
        supervisor::{ComponentPhase, ComponentSnapshot},
    };
    use prost::Message as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubChecker {
        calls: AtomicUsize,
        report: Result<ChannelCheckReport, String>,
    }

    impl UpdateChecker for StubChecker {
        fn check_channel(
            &self,
            _supervisor_root: &Path,
            channel: UpdateChannel,
            _now_unix_secs: u64,
        ) -> Result<ChannelCheckReport, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let mut report = self.report.clone()?;
            report.channel = channel;
            Ok(report)
        }
    }

    fn temp_supervisor_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-supervisor-updates-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_supervised_runtime(
        root: PathBuf,
        active_slot: Option<SlotId>,
        active_version: Option<ReleaseVersion>,
        updates: UpdatesConfig,
        build_provenance: BuildProvenance,
        checker: Arc<dyn UpdateChecker>,
    ) -> SupervisorRuntime {
        SupervisorRuntime {
            supervised: true,
            supervisor_root: Some(root),
            active_slot,
            active_version,
            host_supervisor_version: Some(ReleaseVersion::new(0, 1, 0)),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            build_provenance,
            policy: Arc::new(Mutex::new(PolicyState {
                config: updates,
                updated_at_unix_ms: None,
            })),
            checker,
            check_lock: Arc::new(Mutex::new(())),
            control_lock: Arc::new(Mutex::new(())),
        }
    }

    fn sample_check_report(channel: UpdateChannel) -> ChannelCheckReport {
        ChannelCheckReport {
            component: ComponentKind::Core,
            channel,
            supervisor_version: ReleaseVersion::new(0, 1, 0),
            not_modified: false,
            compatible_tag: Some("0.1.2".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 1, 2)),
            compatible_build_seq: None,
            compatible_commit_sha: Some("abcdef123456".to_owned()),
            compatible_sha256_hex: None,
            signed_manifest_available: true,
            standalone_binary_available: true,
            newer_major_available: None,
            requires_fresh_install: false,
            breaking_runner_reason: None,
            installer_url: Some("https://github.com/xnorpx/keeppeek/releases/tag/0.1.2".to_owned()),
            manifest_asset_url: None,
            binary_asset_url: None,
            sha256_asset_url: None,
            etag: Some("\"etag-1\"".to_owned()),
        }
    }

    #[test]
    fn standalone_status_reports_unsupervised_and_rejects_update_check() {
        let state = ServerState::empty();
        let status = state.supervisor_runtime.status();
        assert!(!status.supervised);
        assert_eq!(status.active_channel, None);
        assert!(!status.update_check_supported);
        assert_eq!(
            status.runner_protocol_version,
            CURRENT_RUNNER_PROTOCOL_VERSION
        );
        assert_eq!(status.update_state, SupervisorUpdateStateStatus::Idle);
        assert_eq!(status.up_to_date, None);
        assert_eq!(status.update_available, None);
        assert!(!status.requires_fresh_install);
        assert!(status.build_channel.is_some());
        assert!(
            status
                .update_check_unavailable_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("standalone"))
        );

        let err = state.supervisor_runtime.check_updates(None).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Unavailable);
    }

    fn insert_test_session(state: &ServerState, sid: crate::webrtc::SessionId, role: AccessRole) {
        let remote_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 8));
        let label = match role {
            AccessRole::User => "Viewer",
            AccessRole::Administrator => "Admin",
        };
        let cred = state
            .access_manager
            .create_credential(label, None, role, None, 1_000)
            .unwrap();
        let auth = state
            .access_manager
            .authenticate(
                remote_ip,
                &[&format!("Bearer {}", cred.access_key.canonical())],
                2_000,
                std::time::Instant::now(),
            )
            .unwrap();
        state.api_session_owners.lock().unwrap().insert(
            sid,
            super::super::tests::test_session_record(
                ApiPrincipal::credential(auth),
                remote_ip,
                ClientClassificationReason::DirectRemote,
            ),
        );
    }

    #[test]
    fn supervised_release_status_and_update_check_work_and_forbid_non_admin() {
        let root = temp_supervisor_root("release");
        let slot = SlotId::new(
            UpdateChannel::Release,
            ReleaseVersion::new(0, 1, 0),
            None,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        let mut report = sample_check_report(UpdateChannel::Release);
        report.newer_major_available = Some(ReleaseVersion::new(1, 0, 0));
        report.requires_fresh_install = true;
        let checker = Arc::new(StubChecker {
            calls: AtomicUsize::new(0),
            report: Ok(report),
        });
        let runtime = make_supervised_runtime(
            root.clone(),
            Some(slot.clone()),
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Release),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance {
                commit_sha: Some("111111122222".to_owned()),
                build_seq: None,
                channel: Some("release".to_owned()),
            },
            checker.clone(),
        );
        let state = super::super::tests::secured_test_state().with_supervisor_runtime(runtime);
        let status = state.supervisor_runtime.status();
        assert!(status.supervised);
        assert_eq!(
            status.active_channel,
            Some(SupervisorChannelStatus::Release)
        );
        assert!(status.update_check_supported);
        assert_eq!(status.running_slot.as_deref(), Some(slot.as_str()));
        assert_eq!(status.supervisor_version.as_deref(), Some("0.1.0"));
        assert_eq!(
            status.runner_protocol_version,
            CURRENT_RUNNER_PROTOCOL_VERSION
        );

        let user_sid = crate::webrtc::SessionId::from_u64(101);
        let admin_sid = crate::webrtc::SessionId::from_u64(102);
        insert_test_session(&state, user_sid, AccessRole::User);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state);

        let req = proto::Request {
            request_id: 1,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(crate::api::proto::server_command::Action::CheckForUpdates(
                        proto::CheckForUpdates::default(),
                    )),
                },
            )),
        };

        let denied = handler.handle_for_session(user_sid, req.clone());
        assert!(matches!(
            denied.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Rejected as i32
        ));
        assert_eq!(checker.calls.load(Ordering::Relaxed), 0);

        let accepted = handler.handle_for_session(admin_sid, req);
        let Some(crate::api::proto::response::Result::Ok(ok)) = accepted.response.result else {
            panic!("expected Ok response for administrator update check");
        };
        let Some(control_ok::Result::CheckForUpdatesResult(res)) = ok.result else {
            panic!("expected CheckForUpdatesResult");
        };
        assert_eq!(res.channel, proto::SupervisorUpdateChannel::Release as i32);
        assert_eq!(res.current_version, "0.1.0");
        assert_eq!(res.compatible_version.as_deref(), Some("0.1.2"));
        assert_eq!(res.compatible_commit_sha.as_deref(), Some("abcdef123456"));
        assert_eq!(res.current_commit_sha.as_deref(), Some("111111122222"));
        assert!(!res.up_to_date);
        assert!(res.update_available);
        assert!(res.requires_fresh_install);
        assert_eq!(res.newer_major_version.as_deref(), Some("1.0.0"));
        assert_eq!(checker.calls.load(Ordering::Relaxed), 1);

        let snap = res.supervisor.expect("expected supervisor snapshot");
        assert_eq!(snap.up_to_date, Some(false));
        assert_eq!(snap.update_available, Some(true));
        assert_eq!(snap.remote_tag.as_deref(), Some("0.1.2"));
        assert_eq!(snap.remote_version.as_deref(), Some("0.1.2"));
        assert!(snap.requires_fresh_install);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn supervised_local_slot_without_remote_config_reports_honest_reason() {
        let root = temp_supervisor_root("local");
        let slot = SlotId::new(
            UpdateChannel::Local,
            ReleaseVersion::new(0, 1, 0),
            None,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        let runtime = make_supervised_runtime(
            root.clone(),
            Some(slot),
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: None,
                mode: UpdatesMode::Notify,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let status = runtime.status();
        assert!(status.supervised);
        assert_eq!(status.active_channel, Some(SupervisorChannelStatus::Local));
        assert!(!status.update_check_supported);
        assert!(
            status
                .update_check_unavailable_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("Local"))
        );
        let err = runtime.check_updates(None).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Unavailable);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn main_channel_up_to_date_diff_and_breaking_runner_projection() {
        let root = temp_supervisor_root("main-compare");
        let slot = SlotId::new(
            UpdateChannel::Main,
            ReleaseVersion::new(0, 1, 0),
            Some(100),
            "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66660000111122223333",
        )
        .unwrap();
        let provenance = BuildProvenance {
            commit_sha: Some("deadbeef1234".to_owned()),
            build_seq: Some(100),
            channel: Some("main".to_owned()),
        };

        let matching_report = ChannelCheckReport {
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 1, 0)),
            compatible_build_seq: Some(100),
            compatible_commit_sha: Some("deadbeef1234".to_owned()),
            compatible_sha256_hex: Some(
                "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff66660000111122223333".to_owned(),
            ),
            ..sample_check_report(UpdateChannel::Main)
        };
        let runtime_same = make_supervised_runtime(
            root.clone(),
            Some(slot.clone()),
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            provenance.clone(),
            Arc::new(StubChecker {
                calls: AtomicUsize::new(0),
                report: Ok(matching_report),
            }),
        );
        let res_same = runtime_same.check_updates(None).unwrap();
        assert!(res_same.up_to_date);
        assert!(!res_same.update_available);
        assert_eq!(res_same.compatible_build_seq, Some(100));
        assert_eq!(res_same.current_build_seq, Some(100));
        assert_eq!(res_same.current_commit_sha.as_deref(), Some("deadbeef1234"));
        let status_same = runtime_same.status();
        assert_eq!(status_same.up_to_date, Some(true));
        assert_eq!(status_same.update_available, Some(false));
        assert_eq!(status_same.remote_build_seq, Some(100));
        assert_eq!(
            status_same.remote_commit_sha.as_deref(),
            Some("deadbeef1234")
        );

        let newer_report = ChannelCheckReport {
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 1, 0)),
            compatible_build_seq: Some(101),
            compatible_commit_sha: Some("feedface5678".to_owned()),
            compatible_sha256_hex: Some(
                "9999888877776666555544443333222211110000aaaabbbbccccddddeeeeffff".to_owned(),
            ),
            ..sample_check_report(UpdateChannel::Main)
        };
        let runtime_newer = make_supervised_runtime(
            root.clone(),
            Some(slot.clone()),
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            provenance.clone(),
            Arc::new(StubChecker {
                calls: AtomicUsize::new(0),
                report: Ok(newer_report),
            }),
        );
        let res_newer = runtime_newer.check_updates(None).unwrap();
        assert!(!res_newer.up_to_date);
        assert!(res_newer.update_available);
        assert_eq!(res_newer.compatible_build_seq, Some(101));
        assert_eq!(
            res_newer.compatible_commit_sha.as_deref(),
            Some("feedface5678")
        );

        let breaking_report = ChannelCheckReport {
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 2, 0)),
            compatible_build_seq: Some(102),
            compatible_commit_sha: Some("1234567890ab".to_owned()),
            compatible_sha256_hex: Some(
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".to_owned(),
            ),
            requires_fresh_install: true,
            breaking_runner_reason: Some(
                "Requires KeepPeek runner protocol v2 (current host supports v1).".to_owned(),
            ),
            installer_url: Some(
                "https://github.com/xnorpx/keeppeek/releases/download/master/KeepPeek-Setup.exe"
                    .to_owned(),
            ),
            ..sample_check_report(UpdateChannel::Main)
        };
        let runtime_breaking = make_supervised_runtime(
            root.clone(),
            Some(slot),
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            provenance,
            Arc::new(StubChecker {
                calls: AtomicUsize::new(0),
                report: Ok(breaking_report),
            }),
        );
        let res_breaking = runtime_breaking.check_updates(None).unwrap();
        assert!(!res_breaking.up_to_date);
        assert!(!res_breaking.update_available);
        assert!(res_breaking.requires_fresh_install);
        assert_eq!(
            res_breaking.breaking_runner_reason.as_deref(),
            Some("Requires KeepPeek runner protocol v2 (current host supports v1).")
        );
        assert_eq!(
            res_breaking.installer_url.as_deref(),
            Some("https://github.com/xnorpx/keeppeek/releases/download/master/KeepPeek-Setup.exe")
        );
        let status_breaking = runtime_breaking.status();
        assert_eq!(status_breaking.up_to_date, Some(false));
        assert_eq!(status_breaking.update_available, Some(false));
        assert!(status_breaking.requires_fresh_install);
        assert_eq!(
            status_breaking.breaking_runner_reason.as_deref(),
            Some("Requires KeepPeek runner protocol v2 (current host supports v1).")
        );
        assert_eq!(
            status_breaking.installer_url.as_deref(),
            Some("https://github.com/xnorpx/keeppeek/releases/download/master/KeepPeek-Setup.exe")
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn set_update_settings_enforces_admin_persists_config_and_signals_reload() {
        let root = temp_supervisor_root("set-settings");
        let config_path = root.join("config.toml");
        crate::config::write_private_file(
            &crate::config::secrets_path(&config_path),
            b"API_TOKEN = \"top-secret\"\n",
        )
        .unwrap();
        std::fs::write(
            &config_path,
            "host = \"127.0.0.1\"\nport = 8081\n\n[cameras.lobby]\nip = \"192.0.2.10\"\nusername = \"admin\"\npassword = \"{secret:API_TOKEN}\"\n",
        )
        .unwrap();

        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Release),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let state = super::super::tests::secured_test_state()
            .with_camera_config_path(config_path.clone())
            .with_supervisor_runtime(runtime);
        let user_sid = crate::webrtc::SessionId::from_u64(201);
        let admin_sid = crate::webrtc::SessionId::from_u64(202);
        insert_test_session(&state, user_sid, AccessRole::User);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state);

        let req = |channel: i32, mode: i32| proto::Request {
            request_id: 7,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(
                        crate::api::proto::server_command::Action::SetUpdateSettings(
                            proto::SetUpdateSettings { channel, mode },
                        ),
                    ),
                },
            )),
        };

        let denied = handler.handle_for_session(
            user_sid,
            req(
                proto::SupervisorUpdateChannel::Main as i32,
                proto::SupervisorUpdateMode::Auto as i32,
            ),
        );
        assert!(matches!(
            denied.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Rejected as i32
        ));
        assert!(take_control_request(&root, ComponentKind::Core).is_none());

        for bad_req in [
            req(
                proto::SupervisorUpdateChannel::Release as i32,
                proto::SupervisorUpdateMode::Unspecified as i32,
            ),
            req(
                proto::SupervisorUpdateChannel::Local as i32,
                proto::SupervisorUpdateMode::Auto as i32,
            ),
            req(
                proto::SupervisorUpdateChannel::Unspecified as i32,
                proto::SupervisorUpdateMode::Notify as i32,
            ),
            req(
                proto::SupervisorUpdateChannel::Unspecified as i32,
                proto::SupervisorUpdateMode::Auto as i32,
            ),
        ] {
            let err = handler.handle_for_session(admin_sid, bad_req);
            assert!(matches!(
                err.response.result,
                Some(crate::api::proto::response::Result::Error(e))
                    if e.code == proto::ErrorCode::InvalidRequest as i32
            ));
        }

        let ok_auto = handler.handle_for_session(
            admin_sid,
            req(
                proto::SupervisorUpdateChannel::Main as i32,
                proto::SupervisorUpdateMode::Auto as i32,
            ),
        );
        let Some(crate::api::proto::response::Result::Ok(ok)) = ok_auto.response.result else {
            panic!("expected Ok response for SetUpdateSettings");
        };
        let Some(control_ok::Result::SetUpdateSettingsResult(res)) = ok.result else {
            panic!("expected SetUpdateSettingsResult");
        };
        let snap = res.supervisor.expect("expected supervisor status");
        assert_eq!(
            snap.configured_channel,
            proto::SupervisorUpdateChannel::Main as i32
        );
        assert_eq!(snap.update_mode, proto::SupervisorUpdateMode::Auto as i32);

        let raw_cfg = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw_cfg.contains("{secret:API_TOKEN}"));
        assert!(!raw_cfg.contains("top-secret"));
        let reloaded = crate::config::load_config(&config_path).unwrap();
        assert_eq!(reloaded.updates.channel, Some(UpdatesChannel::Main));
        assert_eq!(reloaded.updates.mode, UpdatesMode::Auto);

        let ctrl = take_control_request(&root, ComponentKind::Core)
            .expect("expected ReloadPolicy control file");
        assert_eq!(ctrl.action, ControlAction::ReloadPolicy);

        let ok_manual = handler.handle_for_session(
            admin_sid,
            req(
                proto::SupervisorUpdateChannel::Unspecified as i32,
                proto::SupervisorUpdateMode::Manual as i32,
            ),
        );
        let Some(crate::api::proto::response::Result::Ok(ok)) = ok_manual.response.result else {
            panic!("expected Ok response for manual mode without explicit channel");
        };
        let Some(control_ok::Result::SetUpdateSettingsResult(res_manual)) = ok.result else {
            panic!("expected SetUpdateSettingsResult");
        };
        let snap_manual = res_manual.supervisor.unwrap();
        assert_eq!(
            snap_manual.configured_channel,
            proto::SupervisorUpdateChannel::Main as i32
        );
        assert_eq!(
            snap_manual.update_mode,
            proto::SupervisorUpdateMode::Manual as i32
        );
        assert_eq!(
            take_control_request(&root, ComponentKind::Core)
                .unwrap()
                .action,
            ControlAction::ReloadPolicy
        );

        let mem_only = super::super::tests::secured_test_state();
        insert_test_session(&mem_only, admin_sid, AccessRole::Administrator);
        let mem_handler = super::super::tests::test_control_handler(mem_only.clone());
        let mem_ok = mem_handler.handle_for_session(
            admin_sid,
            req(
                proto::SupervisorUpdateChannel::Release as i32,
                proto::SupervisorUpdateMode::Manual as i32,
            ),
        );
        assert!(matches!(
            mem_ok.response.result,
            Some(crate::api::proto::response::Result::Ok(_))
        ));
        assert_eq!(
            mem_only.supervisor_runtime.status().update_mode,
            SupervisorModeStatus::Manual
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn apply_update_enforces_admin_supervised_channel_and_fresh_install_guards() {
        let admin_sid = crate::webrtc::SessionId::from_u64(301);
        let user_sid = crate::webrtc::SessionId::from_u64(302);
        let make_req = |channel: i32| proto::Request {
            request_id: 9,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(crate::api::proto::server_command::Action::ApplyUpdate(
                        proto::ApplyUpdate { channel },
                    )),
                },
            )),
        };

        let standalone = super::super::tests::secured_test_state();
        insert_test_session(&standalone, admin_sid, AccessRole::Administrator);
        let standalone_handler = super::super::tests::test_control_handler(standalone);
        let standalone_res = standalone_handler.handle_for_session(
            admin_sid,
            make_req(proto::SupervisorUpdateChannel::Release as i32),
        );
        assert!(matches!(
            standalone_res.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Unavailable as i32
        ));

        let root = temp_supervisor_root("apply");
        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let state = super::super::tests::secured_test_state().with_supervisor_runtime(runtime);
        insert_test_session(&state, user_sid, AccessRole::User);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state);

        let denied = handler.handle_for_session(
            user_sid,
            make_req(proto::SupervisorUpdateChannel::Main as i32),
        );
        assert!(matches!(
            denied.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Rejected as i32
        ));
        assert!(take_control_request(&root, ComponentKind::Core).is_none());

        let local_err = handler.handle_for_session(
            admin_sid,
            make_req(proto::SupervisorUpdateChannel::Local as i32),
        );
        assert!(matches!(
            local_err.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::InvalidRequest as i32
        ));

        let ok_apply = handler.handle_for_session(
            admin_sid,
            make_req(proto::SupervisorUpdateChannel::Unspecified as i32),
        );
        let Some(crate::api::proto::response::Result::Ok(ok)) = ok_apply.response.result else {
            panic!("expected Ok response for supervised ApplyUpdate");
        };
        let Some(control_ok::Result::ApplyUpdateResult(res)) = ok.result else {
            panic!("expected ApplyUpdateResult");
        };
        assert_eq!(res.channel, proto::SupervisorUpdateChannel::Main as i32);
        assert!(res.queued);
        assert!(!res.detail.is_empty());
        assert!(res.supervisor.is_some());

        let ctrl = take_control_request(&root, ComponentKind::Core)
            .expect("expected ApplyUpdate control file");
        assert_eq!(
            ctrl.action,
            ControlAction::ApplyUpdate {
                channel: UpdateChannel::Main
            }
        );

        let store = SlotStore::new(&root);
        let breaking_check = ChannelCheckReport {
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 2, 0)),
            compatible_build_seq: Some(200),
            compatible_commit_sha: Some("abcdef012345".to_owned()),
            compatible_sha256_hex: None,
            requires_fresh_install: true,
            breaking_runner_reason: Some("Requires runner protocol v2.".to_owned()),
            installer_url: Some("https://github.com/xnorpx/keeppeek/releases".to_owned()),
            ..sample_check_report(UpdateChannel::Main)
        }
        .to_cached_check(1_750_000_999);
        store
            .record_fetch_check_result(
                ComponentKind::Core,
                UpdateChannel::Main,
                None,
                breaking_check,
            )
            .unwrap();
        let blocked = handler.handle_for_session(
            admin_sid,
            make_req(proto::SupervisorUpdateChannel::Main as i32),
        );
        assert!(matches!(
            blocked.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Unavailable as i32
                    && err.message.contains("runner protocol v2")
        ));
        assert!(take_control_request(&root, ComponentKind::Core).is_none());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn health_exposes_timezone_sanitized_config_path_and_pending_supervisor_state() {
        let root = temp_supervisor_root("pending");
        let store = SlotStore::new(&root);
        let pending_slot = SlotId::new(
            UpdateChannel::Main,
            ReleaseVersion::new(0, 1, 0),
            Some(42),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        let mut persisted = keeppeek_supervisor::slots::SupervisorState::default();
        persisted.core.pending = Some(PendingUpgrade {
            slot: pending_slot.clone(),
            channel: UpdateChannel::Main,
            version: ReleaseVersion::new(0, 1, 0),
            build_seq: 42,
            storage_schema: 1,
            staged_at_unix_secs: 1_750_000_000,
            boot_attempts: 0,
            max_boot_attempts: 3,
            schema_compatibility:
                keeppeek_supervisor::manifest::SchemaCompatibility::ExpandContract,
        });
        persisted.core.fetch_cache.last_checked_unix_secs = Some(1_750_000_100);
        persisted.core.fetch_cache.last_channel = Some(UpdateChannel::Main);
        store.save_state(&persisted).unwrap();

        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance {
                commit_sha: Some("1234567890ab".to_owned()),
                build_seq: Some(41),
                channel: Some("main".to_owned()),
            },
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let config_path = root.join("config.toml");
        let state = ServerState::empty()
            .with_camera_config_path(config_path.clone())
            .with_supervisor_runtime(runtime);
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let health = server_health(&router_tx, &state);
        assert!(health.system.timezone_offset_seconds.is_some());
        assert_eq!(
            health.system.config_file_path.as_deref(),
            Some(config_path.display().to_string().as_str())
        );
        let sup = health.system.supervisor.as_ref().unwrap();
        assert!(sup.supervised);
        assert_eq!(sup.active_channel, Some(SupervisorChannelStatus::Main));
        assert_eq!(sup.pending_slot.as_deref(), Some(pending_slot.as_str()));
        assert_eq!(sup.last_checked_unix_ms, Some(1_750_000_100_000));
        assert_eq!(sup.update_state, SupervisorUpdateStateStatus::Staged);
        assert_eq!(sup.build_commit_sha.as_deref(), Some("1234567890ab"));
        assert_eq!(sup.build_seq, Some(41));
        assert_eq!(sup.build_channel.as_deref(), Some("main"));

        assert_eq!(
            sanitized_config_file_path(Some(Path::new("/etc/keeppeek/secrets.toml"))),
            None
        );
        assert_eq!(
            sanitized_config_file_path(Some(Path::new("/etc/keeppeek/bad\nconfig.toml"))),
            None
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn live_status_and_protobuf_round_trip_preserve_all_additive_fields() {
        let root = temp_supervisor_root("proto-roundtrip");
        let live_check = ChannelCheckReport {
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some(ReleaseVersion::new(0, 1, 0)),
            compatible_build_seq: Some(88),
            compatible_commit_sha: Some("fedcba987654".to_owned()),
            compatible_sha256_hex: Some(
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned(),
            ),
            requires_fresh_install: true,
            breaking_runner_reason: Some("Host supervisor 0.1.0 is too old.".to_owned()),
            installer_url: Some(
                "https://github.com/xnorpx/keeppeek/releases/tag/master".to_owned(),
            ),
            ..sample_check_report(UpdateChannel::Main)
        }
        .to_cached_check(1_750_000_500);
        let live_status = LiveSupervisorStatus {
            schema_version: CONTROL_SCHEMA_VERSION_V1,
            supervisor_pid: 4242,
            supervisor_version: "0.1.5".to_owned(),
            runner_protocol_version: 2,
            allow_local: false,
            updated_at_unix_ms: 1_750_000_500_000,
            update_policy: UpdatePolicy {
                channel: Some(UpdateChannel::Main),
                mode: UpdatePolicyMode::Manual,
            },
            update_state: SupervisorUpdateState::Error,
            last_update_error: Some("download failed".to_owned()),
            last_check: Some(live_check),
            core: ComponentSnapshot {
                component: ComponentKind::Core,
                phase: ComponentPhase::Running,
                pid: Some(9001),
                running_slot: None,
                running_version: Some(ReleaseVersion::new(0, 1, 0)),
                active_slot: None,
                active_version: None,
                previous_slot: None,
                previous_version: None,
                pending_slot: None,
                pending_version: None,
                restart_count: 0,
                rollback_count: 0,
                active_control_id: None,
                last_control_id: None,
                last_control_rolled_back: false,
                last_error: None,
                last_exit_code: None,
                recent_crashes: Vec::new(),
                last_panic: None,
            },
            vision: None,
        };
        write_live_status(&root, &live_status).unwrap();

        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Manual,
            },
            BuildProvenance {
                commit_sha: Some("112233445566".to_owned()),
                build_seq: Some(80),
                channel: Some("main".to_owned()),
            },
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let state = ServerState::empty().with_supervisor_runtime(runtime);
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let health_snap = proto_health_snapshot(&state, server_health(&router_tx, &state));
        let health_bytes = health_snap.encode_to_vec();
        let decoded_health = proto::ServerHealthSnapshot::decode(health_bytes.as_slice()).unwrap();
        let sup = decoded_health
            .system
            .unwrap()
            .supervisor
            .expect("expected supervisor status in health snapshot");

        assert!(sup.supervised);
        assert_eq!(sup.update_mode, proto::SupervisorUpdateMode::Manual as i32);
        assert_eq!(sup.build_commit_sha.as_deref(), Some("112233445566"));
        assert_eq!(sup.build_seq, Some(80));
        assert_eq!(sup.build_channel.as_deref(), Some("main"));
        assert_eq!(sup.supervisor_version.as_deref(), Some("0.1.5"));
        assert_eq!(sup.runner_protocol_version, 2);
        assert_eq!(sup.up_to_date, Some(false));
        assert_eq!(sup.update_available, Some(false));
        assert_eq!(sup.remote_tag.as_deref(), Some("master"));
        assert_eq!(sup.remote_version.as_deref(), Some("0.1.0"));
        assert_eq!(sup.remote_build_seq, Some(88));
        assert_eq!(sup.remote_commit_sha.as_deref(), Some("fedcba987654"));
        assert!(sup.requires_fresh_install);
        assert_eq!(
            sup.breaking_runner_reason.as_deref(),
            Some("Host supervisor 0.1.0 is too old.")
        );
        assert_eq!(
            sup.installer_url.as_deref(),
            Some("https://github.com/xnorpx/keeppeek/releases/tag/master")
        );
        assert_eq!(sup.update_state, proto::SupervisorUpdateState::Error as i32);
        assert_eq!(sup.last_update_error.as_deref(), Some("download failed"));

        let check_msg = proto::CheckForUpdatesResult {
            channel: proto::SupervisorUpdateChannel::Main as i32,
            current_version: "0.1.0".to_owned(),
            not_modified: false,
            compatible_tag: Some("master".to_owned()),
            compatible_version: Some("0.1.0".to_owned()),
            signed_manifest_available: true,
            standalone_binary_available: true,
            newer_major_version: None,
            requires_fresh_install: true,
            checked_at_unix_ms: 1_750_000_500_000,
            update_available: false,
            supervisor: Some(sup.clone()),
            compatible_build_seq: Some(88),
            compatible_commit_sha: Some("fedcba987654".to_owned()),
            up_to_date: false,
            breaking_runner_reason: Some("Host supervisor 0.1.0 is too old.".to_owned()),
            installer_url: Some(
                "https://github.com/xnorpx/keeppeek/releases/tag/master".to_owned(),
            ),
            current_commit_sha: Some("112233445566".to_owned()),
            current_build_seq: Some(80),
        };
        let decoded_check =
            proto::CheckForUpdatesResult::decode(check_msg.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded_check, check_msg);

        let settings_res = proto::SetUpdateSettingsResult {
            supervisor: Some(sup.clone()),
        };
        let decoded_settings =
            proto::SetUpdateSettingsResult::decode(settings_res.encode_to_vec().as_slice())
                .unwrap();
        assert_eq!(decoded_settings, settings_res);

        let apply_res = proto::ApplyUpdateResult {
            channel: proto::SupervisorUpdateChannel::Main as i32,
            queued: true,
            detail: "Queued supervisor update for the main channel.".to_owned(),
            supervisor: Some(sup),
        };
        let decoded_apply =
            proto::ApplyUpdateResult::decode(apply_res.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded_apply, apply_res);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pending_control_file_blocks_second_apply_and_is_not_overwritten_by_settings_reload() {
        let root = temp_supervisor_root("pending-control");
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, "host = \"127.0.0.1\"\nport = 8081\n").unwrap();
        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Main),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let state = super::super::tests::secured_test_state()
            .with_camera_config_path(config_path.clone())
            .with_supervisor_runtime(runtime);
        let admin_sid = crate::webrtc::SessionId::from_u64(401);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state);

        let apply_req = proto::Request {
            request_id: 11,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(crate::api::proto::server_command::Action::ApplyUpdate(
                        proto::ApplyUpdate {
                            channel: proto::SupervisorUpdateChannel::Main as i32,
                        },
                    )),
                },
            )),
        };
        let first_apply = handler.handle_for_session(admin_sid, apply_req.clone());
        assert!(matches!(
            first_apply.response.result,
            Some(crate::api::proto::response::Result::Ok(_))
        ));

        let second_apply = handler.handle_for_session(admin_sid, apply_req);
        assert!(matches!(
            second_apply.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Unavailable as i32
                    && err.message.contains("supervisor request pending")
        ));

        let settings_req = proto::Request {
            request_id: 12,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(
                        crate::api::proto::server_command::Action::SetUpdateSettings(
                            proto::SetUpdateSettings {
                                channel: proto::SupervisorUpdateChannel::Release as i32,
                                mode: proto::SupervisorUpdateMode::Auto as i32,
                            },
                        ),
                    ),
                },
            )),
        };
        let settings_res = handler.handle_for_session(admin_sid, settings_req);
        assert!(matches!(
            settings_res.response.result,
            Some(crate::api::proto::response::Result::Ok(_))
        ));
        let reloaded = crate::config::load_config(&config_path).unwrap();
        assert_eq!(reloaded.updates.channel, Some(UpdatesChannel::Release));
        assert_eq!(reloaded.updates.mode, UpdatesMode::Auto);

        let preserved = take_control_request(&root, ComponentKind::Core)
            .expect("expected pending ApplyUpdate control request to stay intact");
        assert_eq!(
            preserved.action,
            ControlAction::ApplyUpdate {
                channel: UpdateChannel::Main
            }
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn supervised_set_update_settings_requires_config_path() {
        let root = temp_supervisor_root("supervised-no-config");
        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Release),
                mode: UpdatesMode::Notify,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let state = super::super::tests::secured_test_state().with_supervisor_runtime(runtime);
        let admin_sid = crate::webrtc::SessionId::from_u64(402);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state.clone());

        let req = proto::Request {
            request_id: 13,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(
                        crate::api::proto::server_command::Action::SetUpdateSettings(
                            proto::SetUpdateSettings {
                                channel: proto::SupervisorUpdateChannel::Main as i32,
                                mode: proto::SupervisorUpdateMode::Auto as i32,
                            },
                        ),
                    ),
                },
            )),
        };
        let res = handler.handle_for_session(admin_sid, req);
        assert!(matches!(
            res.response.result,
            Some(crate::api::proto::response::Result::Error(err))
                if err.code == proto::ErrorCode::Unavailable as i32
        ));
        assert_eq!(
            state.supervisor_runtime.status().update_mode,
            SupervisorModeStatus::Notify
        );
        assert!(take_control_request(&root, ComponentKind::Core).is_none());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn status_prefers_live_supervisor_policy_and_reflects_recent_settings_save() {
        let root = temp_supervisor_root("live-policy");
        let config_path = root.join("config.toml");
        std::fs::write(&config_path, "host = \"127.0.0.1\"\nport = 8081\n").unwrap();

        let make_live = |updated_at_unix_ms: u64, policy: UpdatePolicy| LiveSupervisorStatus {
            schema_version: CONTROL_SCHEMA_VERSION_V1,
            supervisor_pid: 4242,
            supervisor_version: "0.1.0".to_owned(),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            allow_local: false,
            updated_at_unix_ms,
            update_policy: policy,
            update_state: SupervisorUpdateState::Idle,
            last_update_error: None,
            last_check: None,
            core: ComponentSnapshot {
                component: ComponentKind::Core,
                phase: ComponentPhase::Running,
                pid: Some(9001),
                running_slot: None,
                running_version: Some(ReleaseVersion::new(0, 1, 0)),
                active_slot: None,
                active_version: None,
                previous_slot: None,
                previous_version: None,
                pending_slot: None,
                pending_version: None,
                restart_count: 0,
                rollback_count: 0,
                active_control_id: None,
                last_control_id: None,
                last_control_rolled_back: false,
                last_error: None,
                last_exit_code: None,
                recent_crashes: Vec::new(),
                last_panic: None,
            },
            vision: None,
        };

        write_live_status(
            &root,
            &make_live(
                1_750_000_000_000,
                UpdatePolicy {
                    channel: None,
                    mode: UpdatePolicyMode::Manual,
                },
            ),
        )
        .unwrap();

        let runtime = make_supervised_runtime(
            root.clone(),
            None,
            Some(ReleaseVersion::new(0, 1, 0)),
            UpdatesConfig {
                channel: Some(UpdatesChannel::Release),
                mode: UpdatesMode::Auto,
            },
            BuildProvenance::default(),
            Arc::new(RealUpdateChecker {
                supervisor_version: current_supervisor_version(),
            }),
        );
        let initial = runtime.status();
        assert_eq!(initial.update_mode, SupervisorModeStatus::Manual);
        assert_eq!(initial.configured_channel, None);

        let state = super::super::tests::secured_test_state()
            .with_camera_config_path(config_path)
            .with_supervisor_runtime(runtime);
        let admin_sid = crate::webrtc::SessionId::from_u64(403);
        insert_test_session(&state, admin_sid, AccessRole::Administrator);
        let handler = super::super::tests::test_control_handler(state.clone());

        let req = proto::Request {
            request_id: 14,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(
                        crate::api::proto::server_command::Action::SetUpdateSettings(
                            proto::SetUpdateSettings {
                                channel: proto::SupervisorUpdateChannel::Main as i32,
                                mode: proto::SupervisorUpdateMode::Auto as i32,
                            },
                        ),
                    ),
                },
            )),
        };
        let saved = handler.handle_for_session(admin_sid, req);
        let Some(crate::api::proto::response::Result::Ok(ok)) = saved.response.result else {
            panic!("expected Ok response");
        };
        let Some(control_ok::Result::SetUpdateSettingsResult(res)) = ok.result else {
            panic!("expected SetUpdateSettingsResult");
        };
        let snap = res.supervisor.unwrap();
        assert_eq!(snap.update_mode, proto::SupervisorUpdateMode::Auto as i32);
        assert_eq!(
            snap.configured_channel,
            proto::SupervisorUpdateChannel::Main as i32
        );

        let future_ts = unix_time_ms().saturating_add(10_000);
        write_live_status(
            &root,
            &make_live(
                future_ts,
                UpdatePolicy {
                    channel: Some(UpdateChannel::Release),
                    mode: UpdatePolicyMode::Notify,
                },
            ),
        )
        .unwrap();
        let after_live_refresh = state.supervisor_runtime.status();
        assert_eq!(after_live_refresh.update_mode, SupervisorModeStatus::Notify);
        assert_eq!(
            after_live_refresh.configured_channel,
            Some(SupervisorChannelStatus::Release)
        );

        let _ = std::fs::remove_dir_all(root);
    }
}
