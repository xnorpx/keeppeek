use super::{ApiPrincipal, ControlCommandError, ServerState, record_access_audit, unix_time_ms};
use crate::{
    access::ClientClassificationReason,
    api::proto::{self, ok as control_ok},
    config::{UpdatesChannel, UpdatesConfig, UpdatesMode},
    health::{SupervisorChannelStatus, SupervisorModeStatus, SupervisorUpdateStatus},
};
use keeppeek_supervisor::{
    control::read_live_status,
    fetch::{ChannelCheckReport, ComponentReleaseSource, check_remote_channel},
    manifest::{ComponentKind, current_platform},
    slots::SlotStore,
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

struct RealUpdateChecker;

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
        let supervisor_version = current_supervisor_version();
        check_remote_channel(
            &store,
            ComponentKind::Core,
            channel,
            &source,
            &platform,
            supervisor_version,
            now_unix_secs,
        )
        .map_err(|error| error.to_string())
    }
}

#[derive(Clone)]
pub(super) struct SupervisorRuntime {
    supervised: bool,
    supervisor_root: Option<PathBuf>,
    active_slot: Option<SlotId>,
    active_version: Option<ReleaseVersion>,
    configured_channel: Option<UpdatesChannel>,
    update_mode: UpdatesMode,
    checker: Arc<dyn UpdateChecker>,
    check_lock: Arc<Mutex<()>>,
}

impl SupervisorRuntime {
    #[must_use]
    pub(super) fn from_env_and_config(updates: &UpdatesConfig) -> Self {
        Self {
            supervised: keeppeek_supervisor::is_supervised_process(),
            supervisor_root: keeppeek_supervisor::supervisor_root_from_env(),
            active_slot: keeppeek_supervisor::active_slot_from_env(),
            active_version: keeppeek_supervisor::active_version_from_env(),
            configured_channel: updates.channel,
            update_mode: updates.mode,
            checker: Arc::new(RealUpdateChecker),
            check_lock: Arc::new(Mutex::new(())),
        }
    }

    #[must_use]
    pub(super) fn standalone(updates: &UpdatesConfig) -> Self {
        Self {
            supervised: false,
            supervisor_root: None,
            active_slot: None,
            active_version: None,
            configured_channel: updates.channel,
            update_mode: updates.mode,
            checker: Arc::new(RealUpdateChecker),
            check_lock: Arc::new(Mutex::new(())),
        }
    }

    #[must_use]
    pub(super) fn status(&self) -> SupervisorUpdateStatus {
        let state = self
            .supervisor_root
            .as_deref()
            .and_then(|root| SlotStore::new(root).load_state().ok());
        let live = self
            .supervisor_root
            .as_deref()
            .and_then(|root| read_live_status(root).ok().flatten());
        let running_slot = self.active_slot.clone().or_else(|| {
            live.as_ref()
                .and_then(|status| status.core.running_slot.clone())
        });
        let active_channel = resolve_active_channel(
            self.supervised,
            running_slot.as_ref(),
            self.configured_channel,
            state.as_ref().and_then(|s| s.core.fetch_cache.last_channel),
        );
        let configured_channel = self.configured_channel.map(channel_from_config);
        let (update_check_supported, update_check_unavailable_reason) = update_check_availability(
            self.supervised,
            self.supervisor_root.as_deref(),
            active_channel,
            configured_channel,
        );
        let running_version = self.supervised.then(|| {
            self.active_version
                .or_else(|| live.as_ref().and_then(|status| status.core.running_version))
                .map_or_else(|| env!("CARGO_PKG_VERSION").to_owned(), |v| v.to_string())
        });
        let pending = state.as_ref().and_then(|s| s.core.pending.as_ref());
        let last_checked_unix_ms = state
            .as_ref()
            .and_then(|s| s.core.fetch_cache.last_checked_unix_secs)
            .map(|secs| secs.saturating_mul(1_000));
        let status_detail = build_status_detail(
            self.supervised,
            pending.map(|p| p.version),
            update_check_unavailable_reason.as_deref(),
        );
        SupervisorUpdateStatus {
            supervised: self.supervised,
            active_channel,
            configured_channel,
            update_mode: mode_from_config(self.update_mode),
            update_check_supported,
            update_check_unavailable_reason,
            running_slot: running_slot.map(|slot| slot.to_string()),
            running_version,
            pending_slot: pending.map(|p| p.slot.to_string()),
            pending_version: pending.map(|p| p.version.to_string()),
            last_checked_unix_ms,
            allow_local: live.is_some_and(|status| status.allow_local),
            status_detail,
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
        if !self.supervised {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "update checks require KeepPeek to run under a KeepPeek supervisor",
            ));
        }
        let Some(root) = self.supervisor_root.as_deref() else {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "supervisor root directory is unavailable",
            ));
        };
        let status_before = self.status();
        let target_channel = resolve_remote_target_channel(
            requested_channel,
            status_before.active_channel,
            self.configured_channel,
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
        let current_version = self
            .active_version
            .unwrap_or_else(current_supervisor_version);
        let update_available = is_update_available(&report, target_channel, current_version);
        let supervisor_snapshot = proto_supervisor_status(&self.status());
        Ok(proto::CheckForUpdatesResult {
            channel: proto_channel(Some(channel_from_supervisor(target_channel))),
            current_version: current_version.to_string(),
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
        })
    }
}

pub(super) fn dispatch_check_for_updates(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: &proto::CheckForUpdates,
    now_ms: i64,
) -> Result<control_ok::Result, ControlCommandError> {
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
    }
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
        UpdatesMode::Notify => SupervisorModeStatus::Notify,
        UpdatesMode::Auto => SupervisorModeStatus::Auto,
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
        SupervisorModeStatus::Notify => proto::SupervisorUpdateMode::Notify as i32,
        SupervisorModeStatus::Auto => proto::SupervisorUpdateMode::Auto as i32,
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
            "remote update checks only support release or main channels",
        )),
        Err(_) => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "unknown supervisor update channel",
        )),
    }
}

fn resolve_remote_target_channel(
    requested: Option<UpdateChannel>,
    active_channel: Option<SupervisorChannelStatus>,
    configured_channel: Option<UpdatesChannel>,
) -> Result<UpdateChannel, ControlCommandError> {
    if let Some(channel) = requested {
        return Ok(channel);
    }
    match active_channel {
        Some(SupervisorChannelStatus::Release) => Ok(UpdateChannel::Release),
        Some(SupervisorChannelStatus::Main) => Ok(UpdateChannel::Main),
        Some(SupervisorChannelStatus::Local) | None => match configured_channel {
            Some(UpdatesChannel::Release) => Ok(UpdateChannel::Release),
            Some(UpdatesChannel::Main) => Ok(UpdateChannel::Main),
            None => Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "local development builds do not use remote release checks",
            )),
        },
    }
}

fn is_update_available(
    report: &ChannelCheckReport,
    channel: UpdateChannel,
    current_version: ReleaseVersion,
) -> bool {
    if report.not_modified {
        return false;
    }
    match channel {
        UpdateChannel::Release => report
            .compatible_version
            .is_some_and(|candidate| candidate > current_version),
        UpdateChannel::Main => {
            report.compatible_tag.is_some()
                && (report.signed_manifest_available || report.standalone_binary_available)
        }
        UpdateChannel::Local => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::AccessRole;
    use crate::api::proto::request as control_request;
    use crate::server::server_health;
    use crate::webrtc::ControlRequestHandler as _;
    use keeppeek_supervisor::slots::PendingUpgrade;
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

    #[test]
    fn standalone_status_reports_unsupervised_and_rejects_update_check() {
        let state = ServerState::empty();
        let status = state.supervisor_runtime.status();
        assert!(!status.supervised);
        assert_eq!(status.active_channel, None);
        assert!(!status.update_check_supported);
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
        let checker = Arc::new(StubChecker {
            calls: AtomicUsize::new(0),
            report: Ok(ChannelCheckReport {
                component: ComponentKind::Core,
                channel: UpdateChannel::Release,
                supervisor_version: ReleaseVersion::new(0, 1, 0),
                not_modified: false,
                compatible_tag: Some("0.1.2".to_owned()),
                compatible_version: Some(ReleaseVersion::new(0, 1, 2)),
                signed_manifest_available: true,
                standalone_binary_available: true,
                newer_major_available: Some(ReleaseVersion::new(1, 0, 0)),
                requires_fresh_install: true,
                manifest_asset_url: None,
                binary_asset_url: None,
                sha256_asset_url: None,
                etag: Some("\"etag-1\"".to_owned()),
            }),
        });
        let runtime = SupervisorRuntime {
            supervised: true,
            supervisor_root: Some(root.clone()),
            active_slot: Some(slot.clone()),
            active_version: Some(ReleaseVersion::new(0, 1, 0)),
            configured_channel: Some(UpdatesChannel::Release),
            update_mode: UpdatesMode::Notify,
            checker: checker.clone(),
            check_lock: Arc::new(Mutex::new(())),
        };
        let state = super::super::tests::secured_test_state().with_supervisor_runtime(runtime);
        let status = state.supervisor_runtime.status();
        assert!(status.supervised);
        assert_eq!(
            status.active_channel,
            Some(SupervisorChannelStatus::Release)
        );
        assert!(status.update_check_supported);
        assert_eq!(status.running_slot.as_deref(), Some(slot.as_str()));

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
        assert!(res.update_available);
        assert!(res.requires_fresh_install);
        assert_eq!(res.newer_major_version.as_deref(), Some("1.0.0"));
        assert_eq!(checker.calls.load(Ordering::Relaxed), 1);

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
        let runtime = SupervisorRuntime {
            supervised: true,
            supervisor_root: Some(root.clone()),
            active_slot: Some(slot),
            active_version: Some(ReleaseVersion::new(0, 1, 0)),
            configured_channel: None,
            update_mode: UpdatesMode::Notify,
            checker: Arc::new(RealUpdateChecker),
            check_lock: Arc::new(Mutex::new(())),
        };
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

        let runtime = SupervisorRuntime {
            supervised: true,
            supervisor_root: Some(root.clone()),
            active_slot: None,
            active_version: Some(ReleaseVersion::new(0, 1, 0)),
            configured_channel: Some(UpdatesChannel::Main),
            update_mode: UpdatesMode::Notify,
            checker: Arc::new(RealUpdateChecker),
            check_lock: Arc::new(Mutex::new(())),
        };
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
}
