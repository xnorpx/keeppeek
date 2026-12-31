//! Embeddable parent supervisor controller shared by CLI and Windows SCM service hosts.
//!
//! Runs each enabled component (`keeppeek` core and optional `keeppeek-vision`) on its own worker
//! thread so Vision crashes, restarts, or upgrades never interrupt core NVR recording.
//! Coordinates live status and external control requests through `<root>/runtime/` so both hosts
//! support atomic `apply` and `--wait` workflows identically.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::ChildPanicReport;
use crate::acl::{AclError, verify_supervisor_root_acl};
use crate::control::{
    CONTROL_SCHEMA_VERSION_V1, ControlAction, ControlError, LiveSupervisorStatus,
    SupervisorProcessLock, SupervisorUpdateState, UpdatePolicy, UpdatePolicyMode,
    cleanup_stale_control_file, current_unix_time_ms, take_control_request, write_live_status,
};
use crate::degraded::{
    CrashRecord, DegradedHttpServer, DegradedReason, DegradedReport, DegradedServerConfig,
    MAX_RECENT_CRASHES, SlotSummary, current_utc_timestamp, format_exit_code_hex,
    format_unix_secs_utc, load_lenient_secrets_and_access_key, local_probe_addr_for_bind,
    probe_http_health, read_sanitized_log_tail, resolve_degraded_bind_addr, scrub_diagnostic_text,
    scrub_panic_report,
};
use crate::fetch::{ComponentReleaseSource, ReleaseTransport};
use crate::manifest::{CURRENT_RUNNER_PROTOCOL_VERSION, ComponentKind};
use crate::process::{ChildExitStatus, ChildSpawnSpec, ManagedChild, cleanup_stale_sentinels};
use crate::slots::{
    CachedUpdateCheck, DEFAULT_POST_PROBATION_ROLLBACK_WINDOW_SECS, LaunchPlan, LaunchPolicy,
    RollbackNotice, SlotError, SlotStore,
};
use crate::updater::{
    AutoUpdateHandle, SharedUpdateState, UpdaterSpawnArgs, load_initial_policy, spawn_auto_updater,
};
use crate::version::{ReleaseVersion, SlotId, UpdateChannel, current_supervisor_version};

/// Default maximum wait for a child executable to signal readiness (30 seconds).
pub const DEFAULT_READINESS_TIMEOUT_MS: u64 = 30_000;

/// Default probation window after readiness before committing a pending upgrade (5 seconds).
pub const DEFAULT_PROBATION_MS: u64 = 5_000;

/// Default graceful shutdown wait before terminating a child process (15 seconds).
pub const DEFAULT_STOP_GRACE_MS: u64 = 15_000;

/// Default delay before respawning a crashed non-pending child process (1 second).
pub const DEFAULT_RESTART_BACKOFF_MS: u64 = 1_000;

/// Default supervisor control-loop polling cadence (50 milliseconds).
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 50;

/// Default crash-loop exit threshold within the crash-loop window.
pub const DEFAULT_CRASH_LOOP_MAX_EXITS: u32 = 3;

/// Default rolling crash-loop window duration (180 seconds, covering three 30-second readiness timeouts).
pub const DEFAULT_CRASH_LOOP_WINDOW_MS: u64 = 180_000;

/// Maximum consecutive child-initiated immediate restarts (exit code 75) allowed inside the crash-loop window.
pub const MAX_IMMEDIATE_RESTARTS_IN_WINDOW: u32 = 5;

/// Default interval between live HTTP health probes while supervising a child (10 seconds).
pub const DEFAULT_HEALTH_PROBE_INTERVAL_MS: u64 = 10_000;

/// Default consecutive failed HTTP health probes before treating a server as unhealthy.
pub const DEFAULT_HEALTH_PROBE_MAX_FAILURES: u32 = 3;

const DEFAULT_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Callback invoked whenever the supervisor triggers an automatic upgrade downgrade.
#[derive(Clone)]
pub struct RollbackCallback(Arc<dyn Fn(&RollbackNotice) + Send + Sync>);

impl RollbackCallback {
    /// Wraps a host callback notified whenever an automatic downgrade occurs.
    #[must_use]
    pub fn new(callback: impl Fn(&RollbackNotice) + Send + Sync + 'static) -> Self {
        Self(Arc::new(callback))
    }

    pub(crate) fn notify(&self, notice: &RollbackNotice) {
        (self.0)(notice);
    }
}

impl fmt::Debug for RollbackCallback {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RollbackCallback(..)")
    }
}

/// Default delay after supervisor startup before the first periodic update check (30 seconds).
///
/// Gives the supervised child time to finish camera startup before issuing background HTTP checks.
pub const DEFAULT_AUTO_UPDATE_STARTUP_DELAY_SECS: u64 = 30;

/// Default interval between periodic background update checks (1 hour).
pub const DEFAULT_AUTO_UPDATE_CHECK_INTERVAL_SECS: u64 = 3_600;

/// Default interval between periodic background update checks on the `main` channel (5 minutes).
pub const DEFAULT_AUTO_UPDATE_MAIN_CHECK_INTERVAL_SECS: u64 = 5 * 60;

/// Default local-only disk policy re-read interval while in `manual` mode (60 seconds).
///
/// Heals any missed `ReloadPolicy` IPC without performing any network requests in `manual` mode.
pub const DEFAULT_MANUAL_POLICY_POLL_INTERVAL_SECS: u64 = 60;

/// Default initial backoff after a failed remote update check or download (5 minutes).
pub const DEFAULT_AUTO_UPDATE_BACKOFF_INITIAL_SECS: u64 = 5 * 60;

/// Default maximum backoff after repeated failed remote update checks (60 minutes).
pub const DEFAULT_AUTO_UPDATE_BACKOFF_MAX_SECS: u64 = 60 * 60;

/// Transport backend used by the supervisor background auto-update coordinator.
///
/// Defaults to the production GitHub HTTPS transport enforcing
/// [`crate::fetch::validate_github_download_url`].
#[derive(Clone, Default)]
pub struct UpdateBackend {
    custom: Option<Arc<dyn ReleaseTransport>>,
}

impl UpdateBackend {
    /// Uses the production GitHub HTTPS transport with strict allowlist enforcement.
    #[must_use]
    pub const fn github_production() -> Self {
        Self { custom: None }
    }

    /// Wraps a custom [`ReleaseTransport`] implementation (for deterministic integration tests).
    #[must_use]
    pub fn custom(transport: impl ReleaseTransport + 'static) -> Self {
        Self {
            custom: Some(Arc::new(transport)),
        }
    }

    pub(crate) fn custom_transport(&self) -> Option<&dyn ReleaseTransport> {
        self.custom.as_deref()
    }
}

impl fmt::Debug for UpdateBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.custom.is_some() {
            formatter.write_str("UpdateBackend::Custom(..)")
        } else {
            formatter.write_str("UpdateBackend::GitHubProduction")
        }
    }
}

/// Configuration for the supervisor background runtime auto-update coordinator.
#[derive(Debug, Clone)]
pub struct AutoUpdateConfig {
    /// Optional path to `config.toml` from which `[updates]` policy is loaded and reloaded.
    pub config_path: Option<PathBuf>,
    /// Fallback policy used when `config_path` is `None` (defaults to `manual`, zero network I/O).
    pub default_policy: UpdatePolicy,
    /// GitHub repository release source for `keeppeek` core.
    pub core_source: ComponentReleaseSource,
    /// Delay after supervisor startup before the first periodic check.
    pub startup_delay: Duration,
    /// Interval between periodic background update checks on the `release` channel.
    pub check_interval: Duration,
    /// Interval between periodic background update checks on the `main` channel.
    pub main_check_interval: Duration,
    /// Local-only disk policy re-read interval while in `manual` mode (zero network requests).
    pub manual_policy_poll_interval: Duration,
    /// Initial error backoff delay after a failed network check or download.
    pub error_backoff_initial: Duration,
    /// Maximum error backoff delay after repeated failures.
    pub error_backoff_max: Duration,
    /// Runner/supervisor contract revision enforced during compatibility checks.
    pub runner_protocol_version: u32,
    /// Supervisor semantic version used during compatibility checks.
    pub supervisor_version: ReleaseVersion,
    /// HTTP transport backend (defaults to production GitHub HTTPS).
    pub backend: UpdateBackend,
}

impl Default for AutoUpdateConfig {
    fn default() -> Self {
        Self {
            config_path: None,
            default_policy: UpdatePolicy {
                channel: None,
                mode: UpdatePolicyMode::Manual,
            },
            core_source: ComponentReleaseSource::keeppeek_core(),
            startup_delay: Duration::from_secs(DEFAULT_AUTO_UPDATE_STARTUP_DELAY_SECS),
            check_interval: Duration::from_secs(DEFAULT_AUTO_UPDATE_CHECK_INTERVAL_SECS),
            main_check_interval: Duration::from_secs(DEFAULT_AUTO_UPDATE_MAIN_CHECK_INTERVAL_SECS),
            manual_policy_poll_interval: Duration::from_secs(
                DEFAULT_MANUAL_POLICY_POLL_INTERVAL_SECS,
            ),
            error_backoff_initial: Duration::from_secs(DEFAULT_AUTO_UPDATE_BACKOFF_INITIAL_SECS),
            error_backoff_max: Duration::from_secs(DEFAULT_AUTO_UPDATE_BACKOFF_MAX_SECS),
            runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
            supervisor_version: current_supervisor_version(),
            backend: UpdateBackend::github_production(),
        }
    }
}

impl AutoUpdateConfig {
    /// Returns the periodic background update check interval for `channel`.
    #[must_use]
    pub fn check_interval_for_channel(&self, channel: Option<UpdateChannel>) -> Duration {
        match channel {
            Some(UpdateChannel::Main) => self.check_interval.min(self.main_check_interval),
            Some(UpdateChannel::Release | UpdateChannel::Local) | None => self.check_interval,
        }
    }
}

/// Supervision settings for one managed child executable component.
#[derive(Debug, Clone)]
pub struct ComponentConfig {
    /// Component managed by this worker.
    pub component: ComponentKind,
    /// Unmanaged fallback executable used until an A/B slot stages.
    pub fallback_binary: Option<PathBuf>,
    /// Arguments passed to the child executable on every spawn.
    pub args: Vec<OsString>,
    /// Additional environment variables supplied to the child process.
    pub extra_env: Vec<(String, String)>,
    /// Maximum time to wait for child readiness before treating boot as failed.
    pub readiness_timeout_ms: u64,
    /// Healthy uptime required after readiness before promoting a `pending` slot.
    pub probation_ms: u64,
    /// Maximum graceful drain duration before forced child termination.
    pub stop_grace_ms: u64,
    /// Delay before restarting an unexpected exit of a stable `active` child.
    pub restart_backoff_ms: u64,
    /// Maximum unexpected exits allowed within `crash_loop_window_ms` before halting.
    pub crash_loop_max_exits: u32,
    /// Rolling time window for crash-loop detection.
    pub crash_loop_window_ms: u64,
    /// Post-probation window (seconds) during which a crash loop auto-rolls back to `previous`.
    pub post_probation_rollback_window_secs: u64,
    /// Optional local HTTP address probed during probation and live supervision.
    pub health_probe_addr: Option<SocketAddr>,
    /// Interval between live HTTP health probes in milliseconds.
    pub health_probe_interval_ms: u64,
    /// Consecutive HTTP health probe failures before treating the server as unhealthy.
    pub health_probe_max_failures: u32,
    /// Suppresses console windows when spawning child executables on Windows.
    pub hide_console_window: bool,
}

impl ComponentConfig {
    /// Creates default component supervision settings for `component`.
    #[must_use]
    pub const fn new(component: ComponentKind) -> Self {
        Self {
            component,
            fallback_binary: None,
            args: Vec::new(),
            extra_env: Vec::new(),
            readiness_timeout_ms: DEFAULT_READINESS_TIMEOUT_MS,
            probation_ms: DEFAULT_PROBATION_MS,
            stop_grace_ms: DEFAULT_STOP_GRACE_MS,
            restart_backoff_ms: DEFAULT_RESTART_BACKOFF_MS,
            crash_loop_max_exits: DEFAULT_CRASH_LOOP_MAX_EXITS,
            crash_loop_window_ms: DEFAULT_CRASH_LOOP_WINDOW_MS,
            post_probation_rollback_window_secs: DEFAULT_POST_PROBATION_ROLLBACK_WINDOW_SECS,
            health_probe_addr: None,
            health_probe_interval_ms: DEFAULT_HEALTH_PROBE_INTERVAL_MS,
            health_probe_max_failures: DEFAULT_HEALTH_PROBE_MAX_FAILURES,
            hide_console_window: false,
        }
    }
}

/// Top-level configuration passed to [`SupervisorHandle::start`].
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Root directory containing `supervisor-state.json`, `versions/`, `vision/`, and `runtime/`.
    pub root: PathBuf,
    /// Core `keeppeek` child supervision settings.
    pub core: ComponentConfig,
    /// Optional independent `keeppeek-vision` child supervision settings.
    pub vision: Option<ComponentConfig>,
    /// Polling cadence for child exit, readiness, and control checks.
    pub poll_interval_ms: u64,
    /// Slot launch trust policy (pinned channel keys, `--allow-local`, `--allow-unsigned-main`).
    pub launch_policy: LaunchPolicy,
    /// Enforces fail-closed root directory ACL validation at startup (always true with
    /// `allow_local`).
    pub enforce_root_acl: bool,
    /// Background runtime auto-update coordinator configuration.
    pub auto_update: AutoUpdateConfig,
    /// Optional degraded HTTP diagnostic server configuration for core failure states.
    pub degraded_server: Option<DegradedServerConfig>,
    /// Optional callback invoked when an automatic upgrade downgrade occurs.
    pub on_automatic_rollback: Option<RollbackCallback>,
}

impl SupervisorConfig {
    /// Creates a supervisor configuration rooted at `root` for core supervision only.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            core: ComponentConfig::new(ComponentKind::Core),
            vision: None,
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
            launch_policy: LaunchPolicy::default(),
            enforce_root_acl: false,
            auto_update: AutoUpdateConfig::default(),
            degraded_server: None,
            on_automatic_rollback: None,
        }
    }
}

/// Lifecycle phase reported for one supervised component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentPhase {
    /// Component worker is not running.
    Stopped,
    /// Child process spawned and waiting for readiness signal.
    Starting,
    /// Pending upgrade signaled readiness and is completing its probation window.
    Probation,
    /// Child process is healthy and running.
    Running,
    /// Child is draining for a requested restart or staged upgrade cutover.
    Restarting,
    /// Pending upgrade failed and is rolling back to the previous known-good slot.
    RollingBack,
    /// Component entered a terminal failure state (for example crash loop or missing binary).
    Failed,
}

/// Point-in-time status snapshot for one supervised component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSnapshot {
    /// Supervised component identifier.
    pub component: ComponentKind,
    /// Current lifecycle phase.
    pub phase: ComponentPhase,
    /// Operating system process identifier of the live child, if running.
    pub pid: Option<u32>,
    /// Content-addressed slot identifier of the live child, or `None` for fallback binaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_slot: Option<SlotId>,
    /// Version of the currently running child, or `None` for fallback binaries.
    pub running_version: Option<ReleaseVersion>,
    /// Currently promoted active slot in `supervisor-state.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_slot: Option<SlotId>,
    /// Currently promoted active version in `supervisor-state.json`.
    pub active_version: Option<ReleaseVersion>,
    /// Last known-good previous slot recorded in `supervisor-state.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_slot: Option<SlotId>,
    /// Last known-good previous version recorded in `supervisor-state.json`.
    pub previous_version: Option<ReleaseVersion>,
    /// Pending slot undergoing or awaiting probation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_slot: Option<SlotId>,
    /// Pending version undergoing or awaiting probation.
    pub pending_version: Option<ReleaseVersion>,
    /// Total restarts performed by this supervisor instance.
    pub restart_count: u64,
    /// Total automatic rollbacks performed by this supervisor instance.
    pub rollback_count: u64,
    /// Active external control request identifier, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_control_id: Option<String>,
    /// Most recently completed external control request identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_control_id: Option<String>,
    /// True when the most recent external control request ended in a rollback.
    #[serde(default)]
    pub last_control_rolled_back: bool,
    /// Most recent error message recorded for this component, if any.
    pub last_error: Option<String>,
    /// Most recent non-zero OS exit code observed for this component, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
    /// Bounded timeline of recent child crashes or boot failures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_crashes: Vec<CrashRecord>,
    /// Most recent panic report written by a supervised child before exiting, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_panic: Option<ChildPanicReport>,
}

impl ComponentSnapshot {
    const fn initial(component: ComponentKind) -> Self {
        Self {
            component,
            phase: ComponentPhase::Stopped,
            pid: None,
            running_slot: None,
            running_version: None,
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
        }
    }
}

/// Combined status snapshot for all components managed by a [`SupervisorHandle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisorSnapshot {
    /// Supervisor root directory path.
    pub root: String,
    /// Compiled semantic version of the running supervisor host.
    pub supervisor_version: String,
    /// Runner/supervisor contract revision supported by the running supervisor host.
    pub runner_protocol_version: u32,
    /// Active `[updates]` policy enforced by the background update coordinator.
    pub update_policy: UpdatePolicy,
    /// Live state of the background runtime auto-update engine.
    pub update_state: SupervisorUpdateState,
    /// Most recent error reported by the background update engine, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_error: Option<String>,
    /// Most recent remote update check metadata observed by the supervisor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<CachedUpdateCheck>,
    /// Core `keeppeek` component status.
    pub core: ComponentSnapshot,
    /// Optional `keeppeek-vision` component status.
    pub vision: Option<ComponentSnapshot>,
}

/// Errors returned while starting or waiting on a [`SupervisorHandle`].
#[derive(Debug)]
pub enum SupervisorError {
    /// Root directory ACL validation failed.
    Acl(AclError),
    /// Live runtime lock or IPC setup failed (for example another supervisor already owns `root`).
    Control(ControlError),
    /// Supervisor state failed to load before launch.
    Slot(SlotError),
    /// Requested component is not enabled in this supervisor instance.
    ComponentNotEnabled(ComponentKind),
    /// Component entered [`ComponentPhase::Failed`] while waiting for readiness.
    ComponentFailed {
        component: ComponentKind,
        detail: String,
    },
    /// Timed out waiting for a component to reach [`ComponentPhase::Running`].
    WaitTimedOut {
        component: ComponentKind,
        timeout_ms: u64,
    },
    /// Spawning the internal supervisor worker thread failed.
    ThreadSpawn(std::io::Error),
}

impl fmt::Display for SupervisorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Acl(error) => error.fmt(formatter),
            Self::Control(error) => error.fmt(formatter),
            Self::Slot(error) => error.fmt(formatter),
            Self::ComponentNotEnabled(component) => write!(
                formatter,
                "component `{component}` is not enabled in this supervisor"
            ),
            Self::ComponentFailed { component, detail } => {
                write!(formatter, "component `{component}` failed: {detail}")
            }
            Self::WaitTimedOut {
                component,
                timeout_ms,
            } => write!(
                formatter,
                "component `{component}` did not reach running state within {timeout_ms} ms"
            ),
            Self::ThreadSpawn(error) => write!(
                formatter,
                "unable to spawn supervisor worker thread: {error}"
            ),
        }
    }
}

impl std::error::Error for SupervisorError {}

impl From<AclError> for SupervisorError {
    fn from(error: AclError) -> Self {
        Self::Acl(error)
    }
}

impl From<ControlError> for SupervisorError {
    fn from(error: ControlError) -> Self {
        Self::Control(error)
    }
}

impl From<SlotError> for SupervisorError {
    fn from(error: SlotError) -> Self {
        Self::Slot(error)
    }
}

pub(crate) struct StatusPublisher {
    root: PathBuf,
    supervisor_version: String,
    runner_protocol_version: u32,
    allow_local: bool,
    write_lock: Mutex<()>,
    core: Arc<SharedWorkerState>,
    vision: Option<Arc<SharedWorkerState>>,
    updater: Arc<SharedUpdateState>,
}

impl StatusPublisher {
    pub(crate) fn publish(&self) {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let update_snap = self.updater.snapshot();
        let status = LiveSupervisorStatus {
            schema_version: CONTROL_SCHEMA_VERSION_V1,
            supervisor_pid: std::process::id(),
            supervisor_version: self.supervisor_version.clone(),
            runner_protocol_version: self.runner_protocol_version,
            allow_local: self.allow_local,
            updated_at_unix_ms: current_unix_time_ms(),
            update_policy: update_snap.policy,
            update_state: update_snap.state,
            last_update_error: update_snap.last_error,
            last_check: update_snap.last_check,
            core: self.core.snapshot(),
            vision: self.vision.as_ref().map(|worker| worker.snapshot()),
        };
        let _ = write_live_status(&self.root, &status);
    }
}

pub(crate) struct SharedWorkerState {
    stop_requested: AtomicBool,
    restart_requested: AtomicBool,
    apply_pending_requested: AtomicBool,
    pending_apply_control_id: Mutex<Option<String>>,
    snapshot: Mutex<ComponentSnapshot>,
    changed: Condvar,
    publisher: Mutex<Option<Arc<StatusPublisher>>>,
}

impl SharedWorkerState {
    const fn new(component: ComponentKind) -> Self {
        Self {
            stop_requested: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            apply_pending_requested: AtomicBool::new(false),
            pending_apply_control_id: Mutex::new(None),
            snapshot: Mutex::new(ComponentSnapshot::initial(component)),
            changed: Condvar::new(),
            publisher: Mutex::new(None),
        }
    }

    fn attach_publisher(&self, publisher: Arc<StatusPublisher>) {
        let mut guard = self
            .publisher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(publisher);
    }

    fn update(&self, mutate: impl FnOnce(&mut ComponentSnapshot)) {
        {
            let mut guard = self
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mutate(&mut guard);
            self.changed.notify_all();
        }
        let publisher = self
            .publisher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(publisher) = publisher {
            publisher.publish();
        }
    }

    fn signal_stop(&self) {
        let _guard = self
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.stop_requested.store(true, Ordering::Release);
        self.changed.notify_all();
    }

    fn signal_restart(&self) {
        self.update(|snapshot| {
            if snapshot.phase == ComponentPhase::Failed {
                snapshot.phase = ComponentPhase::Starting;
                snapshot.last_error = None;
            }
            self.restart_requested.store(true, Ordering::Release);
        });
    }

    pub(crate) fn signal_apply_pending(&self, control_id: Option<String>) {
        {
            let mut id_guard = self
                .pending_apply_control_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if control_id.is_some() {
                *id_guard = control_id;
            }
        }
        self.update(|snapshot| {
            if snapshot.phase == ComponentPhase::Failed {
                snapshot.phase = ComponentPhase::Starting;
                snapshot.last_error = None;
            }
            self.apply_pending_requested.store(true, Ordering::Release);
        });
    }

    fn take_pending_apply_signal(&self) -> Option<Option<String>> {
        if !self.apply_pending_requested.swap(false, Ordering::AcqRel) {
            return None;
        }
        let control_id = self
            .pending_apply_control_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        Some(control_id)
    }

    pub(crate) fn begin_external_control(&self, request_id: String) {
        self.update(|snapshot| {
            if snapshot.active_control_id.is_none() {
                snapshot.active_control_id = Some(request_id);
            }
        });
    }

    pub(crate) fn complete_control_without_restart(&self, request_id: String) {
        self.update(|snapshot| {
            if snapshot.active_control_id.as_deref() == Some(request_id.as_str()) {
                snapshot.active_control_id = None;
            }
            snapshot.last_control_id = Some(request_id);
            snapshot.last_control_rolled_back = false;
        });
    }

    pub(crate) fn snapshot(&self) -> ComponentSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

struct ComponentWorkerHandle {
    shared: Arc<SharedWorkerState>,
    join_handle: Option<JoinHandle<()>>,
}

impl ComponentWorkerHandle {
    fn request_stop(&self) {
        self.shared.signal_stop();
    }

    fn join(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Active handle owning background supervision threads and live IPC lock for `keeppeek` and optional `keeppeek-vision`.
pub struct SupervisorHandle {
    root: PathBuf,
    supervisor_version: String,
    runner_protocol_version: u32,
    core: ComponentWorkerHandle,
    vision: Option<ComponentWorkerHandle>,
    updater: AutoUpdateHandle,
    update_shared: Arc<SharedUpdateState>,
    publisher: Arc<StatusPublisher>,
    process_lock: Option<SupervisorProcessLock>,
}

impl SupervisorHandle {
    /// Starts supervising configured components under `config`.
    ///
    /// Validates root directory ACLs when `enforce_root_acl` or `launch_policy.allow_local` is
    /// true.
    /// Acquires `<root>/runtime/supervisor.lock` exclusively and publishes live snapshots to
    /// `<root>/runtime/supervisor-status.json`.
    ///
    /// # Errors
    /// Returns [`SupervisorError`] on ACL rejection, duplicate supervisor lock, invalid initial
    /// state, or worker thread spawn failure.
    pub fn start(config: SupervisorConfig) -> Result<Self, SupervisorError> {
        // Create missing supervisor root with owner-only permissions before ACL verification
        // so first-run directories under inherited locations (e.g. C:\ProgramData) start locked down.
        if !config.root.exists() {
            crate::acl::create_private_dir_all(&config.root).map_err(|source| {
                SupervisorError::Acl(AclError::Io {
                    path: config.root.clone(),
                    source,
                })
            })?;
        }
        if config.enforce_root_acl || config.launch_policy.allow_local {
            verify_supervisor_root_acl(&config.root)?;
        }
        let store = SlotStore::new(&config.root);
        let core_fallback_sha256 = reconcile_component_fallback(
            &store,
            ComponentKind::Core,
            config.core.fallback_binary.as_deref(),
        )?;
        if let Some(vision_cfg) = config.vision.as_ref() {
            let _ = reconcile_component_fallback(
                &store,
                ComponentKind::Vision,
                vision_cfg.fallback_binary.as_deref(),
            )?;
        }
        let initial_state = store.load_state()?;
        let runtime_dir = config.root.join("runtime");
        let process_lock = SupervisorProcessLock::try_acquire(&runtime_dir)?;

        cleanup_stale_sentinels(&runtime_dir, ComponentKind::Core);
        cleanup_stale_control_file(&config.root, ComponentKind::Core);
        store.cleanup_stale_staging_dirs(ComponentKind::Core);
        let poll_interval = Duration::from_millis(config.poll_interval_ms.clamp(10, 500));

        let core_shared = Arc::new(SharedWorkerState::new(ComponentKind::Core));
        seed_initial_snapshot(&core_shared, &initial_state.core);
        let vision_shared = config.vision.as_ref().map(|_| {
            cleanup_stale_sentinels(&runtime_dir, ComponentKind::Vision);
            cleanup_stale_control_file(&config.root, ComponentKind::Vision);
            store.cleanup_stale_staging_dirs(ComponentKind::Vision);
            let shared = Arc::new(SharedWorkerState::new(ComponentKind::Vision));
            seed_initial_snapshot(&shared, &initial_state.vision);
            shared
        });

        let initial_policy = load_initial_policy(&config.auto_update);
        let initial_update_state = if initial_state.core.pending.is_some() {
            SupervisorUpdateState::Staged
        } else {
            SupervisorUpdateState::Idle
        };
        let update_shared = Arc::new(SharedUpdateState::new(
            initial_policy,
            initial_update_state,
            initial_state.core.fetch_cache.last_check,
        ));
        let supervisor_version = config.auto_update.supervisor_version.to_string();
        let runner_protocol_version = config.auto_update.runner_protocol_version;

        let publisher = Arc::new(StatusPublisher {
            root: config.root.clone(),
            supervisor_version: supervisor_version.clone(),
            runner_protocol_version,
            allow_local: config.launch_policy.allow_local,
            write_lock: Mutex::new(()),
            core: Arc::clone(&core_shared),
            vision: vision_shared.clone(),
            updater: Arc::clone(&update_shared),
        });
        core_shared.attach_publisher(Arc::clone(&publisher));
        update_shared.attach_publisher(Arc::clone(&publisher));
        if let Some(vision) = vision_shared.as_ref() {
            vision.attach_publisher(Arc::clone(&publisher));
        }
        publisher.publish();

        let core = spawn_component_worker(
            store.clone(),
            config.core,
            config.launch_policy.clone(),
            poll_interval,
            Arc::clone(&core_shared),
            Some(Arc::clone(&update_shared)),
            config.degraded_server,
            config.on_automatic_rollback,
        )?;
        let vision = match (config.vision, vision_shared) {
            (Some(vision_config), Some(shared)) => Some(spawn_component_worker(
                store.clone(),
                vision_config,
                config.launch_policy.clone(),
                poll_interval,
                shared,
                None,
                None,
                None,
            )?),
            _ => None,
        };
        let updater = spawn_auto_updater(UpdaterSpawnArgs {
            store,
            config: config.auto_update,
            launch_policy: config.launch_policy,
            fallback_sha256: core_fallback_sha256,
            core_shared,
            update_shared: Arc::clone(&update_shared),
        })?;

        Ok(Self {
            root: config.root,
            supervisor_version,
            runner_protocol_version,
            core,
            vision,
            updater,
            update_shared,
            publisher,
            process_lock: Some(process_lock),
        })
    }

    /// Returns a current status snapshot across all supervised components.
    #[must_use]
    pub fn snapshot(&self) -> SupervisorSnapshot {
        let update_snap = self.update_shared.snapshot();
        SupervisorSnapshot {
            root: self.root.display().to_string(),
            supervisor_version: self.supervisor_version.clone(),
            runner_protocol_version: self.runner_protocol_version,
            update_policy: update_snap.policy,
            update_state: update_snap.state,
            last_update_error: update_snap.last_error,
            last_check: update_snap.last_check,
            core: self.core.shared.snapshot(),
            vision: self.vision.as_ref().map(|worker| worker.shared.snapshot()),
        }
    }

    /// Requests a clean restart of `component` so newly staged slots activate.
    ///
    /// Returns false when `component` is not enabled in this supervisor.
    #[must_use]
    pub fn request_restart(&self, component: ComponentKind) -> bool {
        let Some(shared) = self.shared_for(component) else {
            return false;
        };
        shared.signal_restart();
        true
    }

    /// Blocks until `component` reaches [`ComponentPhase::Running`] or fails.
    ///
    /// # Errors
    /// Returns [`SupervisorError`] if the component is disabled, enters [`ComponentPhase::Failed`],
    /// or times out after `timeout_ms`.
    pub fn wait_until_running(
        &self,
        component: ComponentKind,
        timeout_ms: u64,
    ) -> Result<ComponentSnapshot, SupervisorError> {
        self.wait_for_condition(component, timeout_ms, |snap| {
            snap.phase == ComponentPhase::Running
        })
    }

    /// Blocks until `component` finishes a restart beyond `prior_restart_count` and runs.
    ///
    /// # Errors
    /// Returns [`SupervisorError`] if the component is disabled, fails, or times out.
    pub fn wait_until_restarted_running(
        &self,
        component: ComponentKind,
        prior_restart_count: u64,
        timeout_ms: u64,
    ) -> Result<ComponentSnapshot, SupervisorError> {
        self.wait_for_condition(component, timeout_ms, |snap| {
            snap.phase == ComponentPhase::Running && snap.restart_count > prior_restart_count
        })
    }

    /// Gracefully stops all supervised child processes in parallel and joins worker threads.
    pub fn stop(&mut self) {
        self.updater.request_stop();
        self.core.request_stop();
        if let Some(vision) = self.vision.as_ref() {
            vision.request_stop();
        }
        self.updater.join();
        if let Some(vision) = self.vision.as_mut() {
            vision.join();
        }
        self.core.join();
        self.publisher.publish();
        let _ = self.process_lock.take();
    }

    fn wait_for_condition(
        &self,
        component: ComponentKind,
        timeout_ms: u64,
        predicate: impl Fn(&ComponentSnapshot) -> bool,
    ) -> Result<ComponentSnapshot, SupervisorError> {
        let Some(shared) = self.shared_for(component) else {
            return Err(SupervisorError::ComponentNotEnabled(component));
        };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
        let mut guard = shared
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if predicate(&guard) {
                return Ok(guard.clone());
            }
            if guard.phase == ComponentPhase::Failed {
                return Err(SupervisorError::ComponentFailed {
                    component,
                    detail: guard
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "component stopped unexpectedly".to_owned()),
                });
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(SupervisorError::WaitTimedOut {
                    component,
                    timeout_ms,
                });
            }
            let wait_for = deadline.saturating_duration_since(now);
            let (next_guard, _) = shared
                .changed
                .wait_timeout(guard, wait_for)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next_guard;
        }
    }

    fn shared_for(&self, component: ComponentKind) -> Option<&Arc<SharedWorkerState>> {
        match component {
            ComponentKind::Core => Some(&self.core.shared),
            ComponentKind::Vision => self.vision.as_ref().map(|worker| &worker.shared),
        }
    }
}

impl Drop for SupervisorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn reconcile_component_fallback(
    store: &SlotStore,
    component: ComponentKind,
    fallback_binary: Option<&Path>,
) -> Result<Option<String>, SupervisorError> {
    let Some(path) = fallback_binary else {
        return Ok(None);
    };
    let outcome = store.reconcile_fallback_binary(component, path)?;
    if outcome.superseded_slots {
        info!(
            component = component.as_str(),
            fallback = %path.display(),
            "detected updated installer fallback binary; superseded stale active/pending slots"
        );
    }
    Ok(outcome.fallback_sha256_hex)
}

fn seed_initial_snapshot(shared: &Arc<SharedWorkerState>, slot: &crate::slots::ComponentSlotState) {
    shared.update(|snapshot| {
        snapshot.phase = ComponentPhase::Starting;
        snapshot.active_slot = slot.active.clone();
        snapshot.active_version = slot.active.as_ref().map(SlotId::version);
        snapshot.previous_slot = slot.previous.clone();
        snapshot.previous_version = slot.previous.as_ref().map(SlotId::version);
        snapshot.pending_slot = slot.pending.as_ref().map(|item| item.slot.clone());
        snapshot.pending_version = slot.pending.as_ref().map(|item| item.version);
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "worker spawn forwards explicit owned handles into the component thread"
)]
fn spawn_component_worker(
    store: SlotStore,
    config: ComponentConfig,
    launch_policy: LaunchPolicy,
    poll_interval: Duration,
    shared: Arc<SharedWorkerState>,
    updater: Option<Arc<SharedUpdateState>>,
    degraded_server: Option<DegradedServerConfig>,
    on_rollback: Option<RollbackCallback>,
) -> Result<ComponentWorkerHandle, SupervisorError> {
    let worker_shared = Arc::clone(&shared);
    let thread_name = format!("supervisor-{}", config.component.as_str());
    let join_handle = thread::Builder::new()
        .name(thread_name)
        .spawn(move || {
            run_component_loop(
                store,
                config,
                launch_policy,
                poll_interval,
                worker_shared,
                updater,
                degraded_server,
                on_rollback,
            );
        })
        .map_err(SupervisorError::ThreadSpawn)?;
    Ok(ComponentWorkerHandle {
        shared,
        join_handle: Some(join_handle),
    })
}

enum CycleOutcome {
    Stop,
    RestartRequestedByHost,
    RestartRequestedByChild,
    BackoffThenRestart,
    UnhealthyHealthProbe(String),
    TerminalFailure(String),
}

struct ControlTracker {
    active_request_id: Option<String>,
    rolled_back: bool,
}

impl ControlTracker {
    const fn new() -> Self {
        Self {
            active_request_id: None,
            rolled_back: false,
        }
    }

    fn begin(&mut self, request_id: String, shared: &Arc<SharedWorkerState>) {
        self.active_request_id = Some(request_id.clone());
        self.rolled_back = false;
        shared.update(|snapshot| {
            snapshot.active_control_id = Some(request_id);
        });
    }

    const fn note_rollback(&mut self) {
        if self.active_request_id.is_some() {
            self.rolled_back = true;
        }
    }

    fn complete(&mut self, shared: &Arc<SharedWorkerState>) {
        if let Some(request_id) = self.active_request_id.take() {
            let rolled_back = self.rolled_back;
            self.rolled_back = false;
            shared.update(|snapshot| {
                snapshot.active_control_id = None;
                snapshot.last_control_id = Some(request_id);
                snapshot.last_control_rolled_back = rolled_back;
            });
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "component worker loop owns explicit supervisor configuration and state handles"
)]
fn run_component_loop(
    store: SlotStore,
    config: ComponentConfig,
    launch_policy: LaunchPolicy,
    poll_interval: Duration,
    shared: Arc<SharedWorkerState>,
    updater: Option<Arc<SharedUpdateState>>,
    degraded_server: Option<DegradedServerConfig>,
    on_rollback: Option<RollbackCallback>,
) {
    let mut crash_timestamps: VecDeque<Instant> = VecDeque::new();
    let mut immediate_restart_timestamps: VecDeque<Instant> = VecDeque::new();
    let mut control_tracker = ControlTracker::new();
    let mut launches: u64 = 0;
    let mut recovering_from_failed = false;

    // Runs until a stop request or terminal failure. Each iteration bounds one child lifecycle.
    while !shared.stop_requested.load(Ordering::Acquire) {
        shared.restart_requested.store(false, Ordering::Release);
        let plan = match store.prepare_launch(
            config.component,
            config.fallback_binary.as_deref(),
            &launch_policy,
        ) {
            Ok(plan) => plan,
            Err(error @ (SlotError::Io { .. } | SlotError::SlotIntegrityFailed { .. })) => {
                warn!(
                    component = config.component.as_str(),
                    %error,
                    "transient slot launch preparation error; backing off before retry"
                );
                shared.update(|snapshot| snapshot.last_error = Some(error.to_string()));
                if record_window_exceeds_limit(
                    &mut crash_timestamps,
                    config.crash_loop_max_exits,
                    config.crash_loop_window_ms,
                ) {
                    if !enter_failed_and_wait(
                        &shared,
                        &store,
                        config.component,
                        DegradedReason::ChildFailed,
                        error.to_string(),
                        poll_interval,
                        &mut control_tracker,
                        updater.as_deref(),
                        degraded_server.as_ref(),
                    ) {
                        break;
                    }
                    recovering_from_failed = true;
                    crash_timestamps.clear();
                    immediate_restart_timestamps.clear();
                    continue;
                }
                sleep_until_stopped_or_control(
                    &shared,
                    &store,
                    config.component,
                    Duration::from_millis(config.restart_backoff_ms),
                    poll_interval,
                    &mut control_tracker,
                    updater.as_deref(),
                );
                continue;
            }
            Err(error) => {
                if !enter_failed_and_wait(
                    &shared,
                    &store,
                    config.component,
                    DegradedReason::ChildFailed,
                    error.to_string(),
                    poll_interval,
                    &mut control_tracker,
                    updater.as_deref(),
                    degraded_server.as_ref(),
                ) {
                    break;
                }
                recovering_from_failed = true;
                crash_timestamps.clear();
                immediate_restart_timestamps.clear();
                continue;
            }
        };
        if launches > 0 || recovering_from_failed {
            recovering_from_failed = false;
            shared.update(|snapshot| {
                snapshot.restart_count = snapshot.restart_count.saturating_add(1);
            });
        }
        launches = launches.saturating_add(1);

        let outcome = run_single_child(
            &store,
            &config,
            &plan,
            poll_interval,
            &shared,
            &mut control_tracker,
            updater.as_deref(),
            degraded_server.as_ref(),
            on_rollback.as_ref(),
        );
        match outcome {
            CycleOutcome::Stop => break,
            CycleOutcome::RestartRequestedByHost => {}
            CycleOutcome::RestartRequestedByChild => {
                if record_window_exceeds_limit(
                    &mut immediate_restart_timestamps,
                    MAX_IMMEDIATE_RESTARTS_IN_WINDOW,
                    config.crash_loop_window_ms,
                ) {
                    let message = format!(
                        "{} exceeded {MAX_IMMEDIATE_RESTARTS_IN_WINDOW} rapid child restarts within {} ms",
                        config.component, config.crash_loop_window_ms
                    );
                    if try_post_probation_rollback(
                        &store,
                        &config,
                        &launch_policy,
                        &shared,
                        &message,
                        on_rollback.as_ref(),
                    ) {
                        crash_timestamps.clear();
                        immediate_restart_timestamps.clear();
                        continue;
                    }
                    if !enter_failed_and_wait(
                        &shared,
                        &store,
                        config.component,
                        DegradedReason::ChildCrashLoop,
                        message,
                        poll_interval,
                        &mut control_tracker,
                        updater.as_deref(),
                        degraded_server.as_ref(),
                    ) {
                        break;
                    }
                    recovering_from_failed = true;
                    crash_timestamps.clear();
                    immediate_restart_timestamps.clear();
                }
            }
            CycleOutcome::UnhealthyHealthProbe(detail) => {
                if try_post_probation_rollback(
                    &store,
                    &config,
                    &launch_policy,
                    &shared,
                    &detail,
                    on_rollback.as_ref(),
                ) {
                    crash_timestamps.clear();
                    immediate_restart_timestamps.clear();
                    continue;
                }
                if record_window_exceeds_limit(
                    &mut crash_timestamps,
                    config.crash_loop_max_exits,
                    config.crash_loop_window_ms,
                ) {
                    if !enter_failed_and_wait(
                        &shared,
                        &store,
                        config.component,
                        DegradedReason::ChildCrashLoop,
                        detail,
                        poll_interval,
                        &mut control_tracker,
                        updater.as_deref(),
                        degraded_server.as_ref(),
                    ) {
                        break;
                    }
                    recovering_from_failed = true;
                    crash_timestamps.clear();
                    immediate_restart_timestamps.clear();
                    continue;
                }
                sleep_until_stopped_or_control(
                    &shared,
                    &store,
                    config.component,
                    Duration::from_millis(config.restart_backoff_ms),
                    poll_interval,
                    &mut control_tracker,
                    updater.as_deref(),
                );
            }
            CycleOutcome::BackoffThenRestart => {
                if record_window_exceeds_limit(
                    &mut crash_timestamps,
                    config.crash_loop_max_exits,
                    config.crash_loop_window_ms,
                ) {
                    let message = format!(
                        "{} exceeded {} unexpected exits within {} ms",
                        config.component, config.crash_loop_max_exits, config.crash_loop_window_ms
                    );
                    if try_post_probation_rollback(
                        &store,
                        &config,
                        &launch_policy,
                        &shared,
                        &message,
                        on_rollback.as_ref(),
                    ) {
                        crash_timestamps.clear();
                        immediate_restart_timestamps.clear();
                        continue;
                    }
                    if !enter_failed_and_wait(
                        &shared,
                        &store,
                        config.component,
                        DegradedReason::ChildCrashLoop,
                        message,
                        poll_interval,
                        &mut control_tracker,
                        updater.as_deref(),
                        degraded_server.as_ref(),
                    ) {
                        break;
                    }
                    recovering_from_failed = true;
                    crash_timestamps.clear();
                    immediate_restart_timestamps.clear();
                    continue;
                }
                sleep_until_stopped_or_control(
                    &shared,
                    &store,
                    config.component,
                    Duration::from_millis(config.restart_backoff_ms),
                    poll_interval,
                    &mut control_tracker,
                    updater.as_deref(),
                );
            }
            CycleOutcome::TerminalFailure(detail) => {
                if !enter_failed_and_wait(
                    &shared,
                    &store,
                    config.component,
                    DegradedReason::ChildFailed,
                    detail,
                    poll_interval,
                    &mut control_tracker,
                    updater.as_deref(),
                    degraded_server.as_ref(),
                ) {
                    break;
                }
                recovering_from_failed = true;
                crash_timestamps.clear();
                immediate_restart_timestamps.clear();
            }
        }
    }

    refresh_slot_pointers(&shared, &store, config.component);
    shared.update(|snapshot| {
        snapshot.phase = ComponentPhase::Stopped;
        snapshot.pid = None;
        snapshot.running_slot = None;
        snapshot.running_version = None;
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-child lifecycle forwards explicit borrowed handles instead of bundling single-use structs"
)]
fn run_single_child(
    store: &SlotStore,
    config: &ComponentConfig,
    plan: &LaunchPlan,
    poll_interval: Duration,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    degraded_server: Option<&DegradedServerConfig>,
    on_rollback: Option<&RollbackCallback>,
) -> CycleOutcome {
    let spec = ChildSpawnSpec {
        component: plan.component,
        binary_path: plan.binary_path.clone(),
        slot_id: plan.slot_id.clone(),
        version: plan.version,
        args: config.args.clone(),
        extra_env: config.extra_env.clone(),
        runtime_dir: store.root().join("runtime"),
        hide_console_window: config.hide_console_window,
    };
    let started_at = Instant::now();
    let mut child = match ManagedChild::spawn(&spec) {
        Ok(child) => child,
        Err(error) => {
            record_crash_in_snapshot(shared, None, 0, None, error.to_string());
            return handle_pending_or_active_failure(
                store,
                plan,
                shared,
                control_tracker,
                updater,
                on_rollback,
                error.to_string(),
            );
        }
    };
    record_child_started(store, plan, child.pid(), shared);
    monitor_child_until_exit(
        store,
        config,
        plan,
        &mut child,
        started_at,
        poll_interval,
        shared,
        control_tracker,
        updater,
        degraded_server,
        on_rollback,
    )
}

fn record_child_started(
    store: &SlotStore,
    plan: &LaunchPlan,
    pid: u32,
    shared: &Arc<SharedWorkerState>,
) {
    info!(
        component = plan.component.as_str(),
        pid,
        slot = ?plan.slot_id,
        version = ?plan.version,
        pending = plan.is_pending_probation,
        "launched supervised child executable"
    );
    refresh_slot_pointers(shared, store, plan.component);
    shared.update(|snapshot| {
        snapshot.phase = ComponentPhase::Starting;
        snapshot.pid = Some(pid);
        snapshot.running_slot = plan.slot_id.clone();
        snapshot.running_version = plan.version;
        snapshot.last_error = None;
    });
}

struct ChildLifecycleState {
    readiness_deadline: Instant,
    ready_at: Option<Instant>,
    pending_committed: bool,
    next_health_probe_at: Option<Instant>,
    consecutive_health_failures: u32,
}

#[expect(
    clippy::too_many_arguments,
    reason = "child monitor loop forwards explicit borrowed handles instead of bundling single-use structs"
)]
fn monitor_child_until_exit(
    store: &SlotStore,
    config: &ComponentConfig,
    plan: &LaunchPlan,
    child: &mut ManagedChild,
    started_at: Instant,
    poll_interval: Duration,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    degraded_server: Option<&DegradedServerConfig>,
    on_rollback: Option<&RollbackCallback>,
) -> CycleOutcome {
    let mut lifecycle = ChildLifecycleState {
        readiness_deadline: Instant::now()
            + Duration::from_millis(config.readiness_timeout_ms.max(1)),
        ready_at: None,
        pending_committed: !plan.is_pending_probation,
        next_health_probe_at: None,
        consecutive_health_failures: 0,
    };

    loop {
        if let Some(outcome) = poll_control_and_exit(
            store,
            config,
            plan,
            child,
            started_at,
            lifecycle.pending_committed,
            shared,
            control_tracker,
            updater,
            on_rollback,
        ) {
            return outcome;
        }
        if let Some(outcome) = advance_readiness_and_probation(
            store,
            config,
            plan,
            child,
            started_at,
            &mut lifecycle,
            shared,
            control_tracker,
            updater,
            degraded_server,
            on_rollback,
        ) {
            return outcome;
        }
        thread::sleep(poll_interval);
    }
}

/// Processes a claimed control request; returns `true` when the component should drain/restart now.
fn dispatch_control_request(
    store: &SlotStore,
    component: ComponentKind,
    request: crate::control::ControlRequest,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
) -> bool {
    match request.action {
        ControlAction::Restart => {
            control_tracker.begin(request.request_id, shared);
            true
        }
        ControlAction::ApplyPending => {
            let has_pending = store
                .load_state()
                .ok()
                .is_some_and(|state| state.component(component).pending.is_some());
            if has_pending {
                control_tracker.begin(request.request_id, shared);
                true
            } else {
                shared.complete_control_without_restart(request.request_id);
                false
            }
        }
        ControlAction::ReloadPolicy => {
            if let Some(updater) = updater {
                shared.begin_external_control(request.request_id.clone());
                updater.enqueue_reload_policy(request.request_id);
            } else {
                shared.complete_control_without_restart(request.request_id);
            }
            false
        }
        ControlAction::ApplyUpdate { channel } => {
            if let Some(updater) = updater {
                shared.begin_external_control(request.request_id.clone());
                updater.enqueue_apply_update(channel, Some(request.request_id));
            } else {
                shared.complete_control_without_restart(request.request_id);
            }
            false
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "worker control poll forwards explicit borrowed handles instead of bundling single-use structs"
)]
fn poll_control_and_exit(
    store: &SlotStore,
    config: &ComponentConfig,
    plan: &LaunchPlan,
    child: &mut ManagedChild,
    started_at: Instant,
    pending_committed: bool,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    on_rollback: Option<&RollbackCallback>,
) -> Option<CycleOutcome> {
    if shared.stop_requested.load(Ordering::Acquire) {
        shared.update(|snapshot| snapshot.phase = ComponentPhase::Stopped);
        let _ = child.stop_and_wait(config.stop_grace_ms);
        return Some(CycleOutcome::Stop);
    }
    if let Some(request) = take_control_request(store.root(), plan.component)
        && dispatch_control_request(
            store,
            plan.component,
            request,
            shared,
            control_tracker,
            updater,
        )
    {
        shared.update(|snapshot| snapshot.phase = ComponentPhase::Restarting);
        let _ = child.stop_and_wait(config.stop_grace_ms);
        return Some(CycleOutcome::RestartRequestedByHost);
    }
    if let Some(control_id) = shared.take_pending_apply_signal() {
        if let Some(req_id) = control_id {
            control_tracker.begin(req_id, shared);
        }
        shared.update(|snapshot| snapshot.phase = ComponentPhase::Restarting);
        let _ = child.stop_and_wait(config.stop_grace_ms);
        return Some(CycleOutcome::RestartRequestedByHost);
    }
    if shared.restart_requested.swap(false, Ordering::AcqRel) {
        shared.update(|snapshot| snapshot.phase = ComponentPhase::Restarting);
        let _ = child.stop_and_wait(config.stop_grace_ms);
        return Some(CycleOutcome::RestartRequestedByHost);
    }
    match child.try_wait() {
        Ok(Some(status)) => {
            let panic_report = child.take_panic_report();
            Some(handle_child_exit(
                store,
                plan,
                child.pid(),
                started_at,
                status,
                panic_report,
                pending_committed,
                shared,
                control_tracker,
                updater,
                on_rollback,
            ))
        }
        Ok(None) => None,
        Err(error) => {
            let _ = child.force_kill();
            let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            record_crash_in_snapshot(
                shared,
                Some(child.pid()),
                uptime_ms,
                None,
                error.to_string(),
            );
            Some(handle_pending_or_active_failure(
                store,
                plan,
                shared,
                control_tracker,
                updater,
                on_rollback,
                error.to_string(),
            ))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "readiness and probation loop step forwards explicit borrowed handles"
)]
fn advance_readiness_and_probation(
    store: &SlotStore,
    config: &ComponentConfig,
    plan: &LaunchPlan,
    child: &mut ManagedChild,
    started_at: Instant,
    lifecycle: &mut ChildLifecycleState,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    degraded_server: Option<&DegradedServerConfig>,
    on_rollback: Option<&RollbackCallback>,
) -> Option<CycleOutcome> {
    if lifecycle.ready_at.is_none() {
        if child.is_ready() {
            lifecycle.ready_at = Some(Instant::now());
            if plan.is_pending_probation {
                shared.update(|snapshot| snapshot.phase = ComponentPhase::Probation);
            } else {
                persist_last_known_bind(store, plan.component, degraded_server);
                schedule_next_health_probe(lifecycle, config);
                shared.update(|snapshot| snapshot.phase = ComponentPhase::Running);
                control_tracker.complete(shared);
            }
        } else if Instant::now() >= lifecycle.readiness_deadline {
            let detail = format!(
                "child PID {} did not signal readiness within {} ms",
                child.pid(),
                config.readiness_timeout_ms
            );
            warn!(
                component = plan.component.as_str(),
                pid = child.pid(),
                "{detail}"
            );
            let _ = child.stop_and_wait(config.stop_grace_ms);
            let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            record_crash_in_snapshot(shared, Some(child.pid()), uptime_ms, None, detail.clone());
            return Some(handle_pending_or_active_failure(
                store,
                plan,
                shared,
                control_tracker,
                updater,
                on_rollback,
                detail,
            ));
        }
        return None;
    }

    if let Some(became_ready) = lifecycle.ready_at
        && !lifecycle.pending_committed
        && became_ready.elapsed() >= Duration::from_millis(config.probation_ms)
    {
        return advance_pending_commit_with_health(
            store,
            config,
            plan,
            child,
            started_at,
            lifecycle,
            shared,
            control_tracker,
            updater,
            degraded_server,
            on_rollback,
        );
    }

    if lifecycle.pending_committed {
        return poll_running_http_health(config, plan, child, started_at, lifecycle, shared);
    }
    None
}

fn schedule_next_health_probe(lifecycle: &mut ChildLifecycleState, config: &ComponentConfig) {
    if config.health_probe_addr.is_some() {
        lifecycle.next_health_probe_at =
            Some(Instant::now() + Duration::from_millis(config.health_probe_interval_ms.max(50)));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "probation commit forwards explicit borrowed handles"
)]
fn advance_pending_commit_with_health(
    store: &SlotStore,
    config: &ComponentConfig,
    plan: &LaunchPlan,
    child: &mut ManagedChild,
    started_at: Instant,
    lifecycle: &mut ChildLifecycleState,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    degraded_server: Option<&DegradedServerConfig>,
    on_rollback: Option<&RollbackCallback>,
) -> Option<CycleOutcome> {
    if let Some(probe_addr) = config.health_probe_addr {
        if lifecycle
            .next_health_probe_at
            .is_some_and(|next| Instant::now() < next)
        {
            return None;
        }
        let target = local_probe_addr_for_bind(probe_addr);
        if let Err(err) = probe_http_health(target, DEFAULT_HEALTH_PROBE_TIMEOUT) {
            lifecycle.consecutive_health_failures =
                lifecycle.consecutive_health_failures.saturating_add(1);
            let max_failures = config.health_probe_max_failures.max(1);
            if lifecycle.consecutive_health_failures < max_failures {
                let retry_ms = config.health_probe_interval_ms.clamp(50, 500);
                lifecycle.next_health_probe_at =
                    Some(Instant::now() + Duration::from_millis(retry_ms));
                return None;
            }
            let detail = format!(
                "upgraded server failed HTTP health probe on {target} ({max_failures} attempts): {err}"
            );
            warn!(
                component = plan.component.as_str(),
                pid = child.pid(),
                "{detail}"
            );
            let _ = child.stop_and_wait(config.stop_grace_ms);
            let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            record_crash_in_snapshot(shared, Some(child.pid()), uptime_ms, None, detail.clone());
            return Some(handle_pending_or_active_failure(
                store,
                plan,
                shared,
                control_tracker,
                updater,
                on_rollback,
                detail,
            ));
        }
        lifecycle.consecutive_health_failures = 0;
    }

    if let Some(slot_id) = plan.slot_id.as_ref() {
        if let Err(error) = store.commit_healthy(plan.component, slot_id) {
            let _ = child.stop_and_wait(config.stop_grace_ms);
            return Some(CycleOutcome::TerminalFailure(error.to_string()));
        }
        info!(
            component = plan.component.as_str(),
            %slot_id,
            "committed healthy pending slot as active"
        );
    }
    lifecycle.pending_committed = true;
    schedule_next_health_probe(lifecycle, config);
    persist_last_known_bind(store, plan.component, degraded_server);
    refresh_slot_pointers(shared, store, plan.component);
    if let Some(updater) = updater {
        updater.mark_apply_succeeded();
    }
    shared.update(|snapshot| snapshot.phase = ComponentPhase::Running);
    control_tracker.complete(shared);
    None
}

fn poll_running_http_health(
    config: &ComponentConfig,
    plan: &LaunchPlan,
    child: &mut ManagedChild,
    started_at: Instant,
    lifecycle: &mut ChildLifecycleState,
    shared: &Arc<SharedWorkerState>,
) -> Option<CycleOutcome> {
    let probe_addr = config.health_probe_addr?;
    if lifecycle
        .next_health_probe_at
        .is_some_and(|next| Instant::now() < next)
    {
        return None;
    }
    let target = local_probe_addr_for_bind(probe_addr);
    match probe_http_health(target, DEFAULT_HEALTH_PROBE_TIMEOUT) {
        Ok(()) => {
            lifecycle.consecutive_health_failures = 0;
            schedule_next_health_probe(lifecycle, config);
            None
        }
        Err(err) => {
            lifecycle.consecutive_health_failures =
                lifecycle.consecutive_health_failures.saturating_add(1);
            let max_failures = config.health_probe_max_failures.max(1);
            warn!(
                component = plan.component.as_str(),
                pid = child.pid(),
                failures = lifecycle.consecutive_health_failures,
                max_failures,
                %err,
                "live HTTP health probe failed"
            );
            if lifecycle.consecutive_health_failures < max_failures {
                schedule_next_health_probe(lifecycle, config);
                return None;
            }
            let detail = format!(
                "server failed {max_failures} consecutive HTTP health probes on {target}: {err}"
            );
            let _ = child.stop_and_wait(config.stop_grace_ms);
            let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            record_crash_in_snapshot(shared, Some(child.pid()), uptime_ms, None, detail.clone());
            Some(CycleOutcome::UnhealthyHealthProbe(detail))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "child exit handler forwards explicit borrowed handles"
)]
fn handle_child_exit(
    store: &SlotStore,
    plan: &LaunchPlan,
    pid: u32,
    started_at: Instant,
    status: ChildExitStatus,
    panic_report: Option<ChildPanicReport>,
    pending_committed: bool,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    on_rollback: Option<&RollbackCallback>,
) -> CycleOutcome {
    if status == ChildExitStatus::RestartRequested {
        info!(
            component = plan.component.as_str(),
            "child requested clean supervised restart"
        );
        shared.update(|snapshot| {
            snapshot.phase = ComponentPhase::Restarting;
            snapshot.pid = None;
        });
        return CycleOutcome::RestartRequestedByChild;
    }
    if status == ChildExitStatus::CleanExit && pending_committed {
        info!(
            component = plan.component.as_str(),
            "supervised child exited cleanly"
        );
        return CycleOutcome::Stop;
    }
    let exit_code = match status {
        ChildExitStatus::FailedCode(code) => Some(code),
        _ => None,
    };
    let uptime_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    let detail = panic_report.as_ref().map_or_else(
        || format!("child exited before completing lifecycle: {status:?}"),
        |panic| {
            error!(
                component = plan.component.as_str(),
                pid,
                thread = panic.thread.as_deref().unwrap_or("unnamed"),
                location = panic.location.as_deref().unwrap_or("unknown"),
                message = %panic.message,
                backtrace = panic.backtrace.as_deref().unwrap_or(""),
                "supervised child panicked"
            );
            format_panic_summary(panic, status)
        },
    );
    if let Some(panic) = panic_report {
        shared.update(|snapshot| {
            snapshot.last_panic = Some(panic);
        });
    }
    record_crash_in_snapshot(shared, Some(pid), uptime_ms, exit_code, detail.clone());
    if !pending_committed {
        return handle_pending_or_active_failure(
            store,
            plan,
            shared,
            control_tracker,
            updater,
            on_rollback,
            detail,
        );
    }
    warn!(component = plan.component.as_str(), "{detail}");
    shared.update(|snapshot| {
        snapshot.pid = None;
        snapshot.last_error = Some(detail);
    });
    CycleOutcome::BackoffThenRestart
}

fn format_panic_summary(panic: &ChildPanicReport, status: ChildExitStatus) -> String {
    let thread = panic.thread.as_deref().unwrap_or("unnamed");
    let location = panic.location.as_deref().unwrap_or("unknown");
    format!(
        "child panicked on thread `{thread}` at {location}: {} ({status:?})",
        panic.message
    )
}

fn handle_pending_or_active_failure(
    store: &SlotStore,
    plan: &LaunchPlan,
    shared: &Arc<SharedWorkerState>,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    on_rollback: Option<&RollbackCallback>,
    detail: String,
) -> CycleOutcome {
    if plan.is_pending_probation {
        control_tracker.note_rollback();
        if let Some(updater) = updater {
            updater.mark_apply_failed(detail.clone());
        }
        shared.update(|snapshot| {
            snapshot.phase = ComponentPhase::RollingBack;
            snapshot.pid = None;
            snapshot.last_error = Some(detail.clone());
        });
        match store.rollback_failed_pending_with_reason(plan.component, &detail) {
            Ok(Some(outcome)) => {
                warn!(
                    component = plan.component.as_str(),
                    quarantined = %outcome.quarantined_slot,
                    fallback = ?outcome.fallback_active,
                    "rolled back failed pending slot"
                );
                refresh_slot_pointers(shared, store, plan.component);
                shared.update(|snapshot| {
                    snapshot.rollback_count = snapshot.rollback_count.saturating_add(1);
                });
                if let Some(callback) = on_rollback {
                    callback.notify(&outcome.notice);
                }
                return CycleOutcome::RestartRequestedByHost;
            }
            Ok(None) => return CycleOutcome::BackoffThenRestart,
            Err(error) => return CycleOutcome::TerminalFailure(error.to_string()),
        }
    }
    shared.update(|snapshot| {
        snapshot.pid = None;
        snapshot.last_error = Some(detail);
    });
    CycleOutcome::BackoffThenRestart
}

fn record_window_exceeds_limit(
    timestamps: &mut VecDeque<Instant>,
    max_events: u32,
    window_ms: u64,
) -> bool {
    let now = Instant::now();
    let window = Duration::from_millis(window_ms.max(1));
    while let Some(&oldest) = timestamps.front() {
        if now.saturating_duration_since(oldest) > window {
            timestamps.pop_front();
        } else {
            break;
        }
    }
    timestamps.push_back(now);
    let limit = usize::try_from(max_events.max(1)).unwrap_or(usize::MAX);
    timestamps.len() >= limit
}

fn refresh_slot_pointers(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
) {
    if let Ok(state) = store.load_state() {
        let slot = state.component(component);
        shared.update(|snapshot| {
            snapshot.active_slot = slot.active.clone();
            snapshot.active_version = slot.active.as_ref().map(SlotId::version);
            snapshot.previous_slot = slot.previous.clone();
            snapshot.previous_version = slot.previous.as_ref().map(SlotId::version);
            snapshot.pending_slot = slot.pending.as_ref().map(|item| item.slot.clone());
            snapshot.pending_version = slot.pending.as_ref().map(|item| item.version);
        });
    }
}

fn mark_failed(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
    detail: String,
) {
    error!(component = component.as_str(), "{detail}");
    refresh_slot_pointers(shared, store, component);
    shared.update(|snapshot| {
        snapshot.phase = ComponentPhase::Failed;
        snapshot.pid = None;
        snapshot.running_slot = None;
        snapshot.running_version = None;
        snapshot.last_error = Some(detail);
    });
}

fn sleep_until_stopped_or_control(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
    duration: Duration,
    poll_interval: Duration,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
) {
    let deadline = Instant::now() + duration;
    let mut guard = shared
        .snapshot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !shared.stop_requested.load(Ordering::Acquire) {
        if shared.restart_requested.swap(false, Ordering::AcqRel) {
            break;
        }
        if let Some(control_id) = shared.take_pending_apply_signal() {
            drop(guard);
            if let Some(req_id) = control_id {
                control_tracker.begin(req_id, shared);
            }
            return;
        }
        drop(guard);
        if let Some(request) = take_control_request(store.root(), component)
            && dispatch_control_request(store, component, request, shared, control_tracker, updater)
        {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remaining = deadline.saturating_duration_since(now).min(poll_interval);
        guard = shared
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (next_guard, _) = shared
            .changed
            .wait_timeout(guard, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
    }
}

/// Waits in `Failed` phase. Returns `false` on stop, or `true` when a control request or host
/// restart triggers a retry.
fn wait_in_failed_state_for_control(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
    poll_interval: Duration,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
) -> bool {
    while !shared.stop_requested.load(Ordering::Acquire) {
        if shared.restart_requested.swap(false, Ordering::AcqRel) {
            return true;
        }
        if let Some(control_id) = shared.take_pending_apply_signal() {
            if let Some(req_id) = control_id {
                control_tracker.begin(req_id, shared);
            }
            clear_failed_phase_for_retry(shared);
            return true;
        }
        if let Some(request) = take_control_request(store.root(), component)
            && dispatch_control_request(store, component, request, shared, control_tracker, updater)
        {
            clear_failed_phase_for_retry(shared);
            return true;
        }
        let guard = shared
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if shared.stop_requested.load(Ordering::Acquire) {
            return false;
        }
        let _ = shared
            .changed
            .wait_timeout(guard, poll_interval)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    false
}

fn clear_failed_phase_for_retry(shared: &Arc<SharedWorkerState>) {
    shared.update(|snapshot| {
        if snapshot.phase == ComponentPhase::Failed {
            snapshot.phase = ComponentPhase::Starting;
            snapshot.last_error = None;
        }
    });
}

fn record_crash_in_snapshot(
    shared: &Arc<SharedWorkerState>,
    pid: Option<u32>,
    uptime_ms: u64,
    exit_code: Option<i32>,
    detail: String,
) {
    let occurred_at_unix_ms = current_unix_time_ms();
    let record = CrashRecord {
        occurred_at_unix_ms,
        occurred_at_utc: format_unix_secs_utc(occurred_at_unix_ms / 1_000),
        pid,
        uptime_ms,
        exit_code,
        exit_hex: exit_code.map(format_exit_code_hex),
        detail,
    };
    shared.update(|snapshot| {
        if exit_code.is_some() {
            snapshot.last_exit_code = exit_code;
        }
        if snapshot.recent_crashes.len() >= MAX_RECENT_CRASHES {
            snapshot.recent_crashes.remove(0);
        }
        snapshot.recent_crashes.push(record);
        assert!(
            snapshot.recent_crashes.len() <= MAX_RECENT_CRASHES,
            "recent crash timeline exceeded maximum capacity"
        );
    });
}

fn persist_last_known_bind(
    store: &SlotStore,
    component: ComponentKind,
    degraded_server: Option<&DegradedServerConfig>,
) {
    if component != ComponentKind::Core {
        return;
    }
    let Some(cfg) = degraded_server else {
        return;
    };
    let last_saved = store
        .load_state()
        .ok()
        .and_then(|state| state.last_known_bind);
    let addr = resolve_degraded_bind_addr(
        cfg.bind_addr,
        cfg.config_path.as_deref(),
        last_saved.as_deref(),
    );
    let _ = store.record_last_known_bind(&addr.to_string());
}

fn try_post_probation_rollback(
    store: &SlotStore,
    config: &ComponentConfig,
    launch_policy: &LaunchPolicy,
    shared: &Arc<SharedWorkerState>,
    reason: &str,
    on_rollback: Option<&RollbackCallback>,
) -> bool {
    let now_unix_secs = current_unix_time_ms() / 1_000;
    let outcome = match store.rollback_post_probation_active(
        config.component,
        launch_policy,
        config.fallback_binary.as_deref(),
        now_unix_secs,
        config.post_probation_rollback_window_secs,
        reason,
    ) {
        Ok(Some(outcome)) => outcome,
        Ok(None) => return false,
        Err(error) => {
            warn!(
                component = config.component.as_str(),
                %error,
                "post-probation automatic rollback failed"
            );
            return false;
        }
    };
    warn!(
        component = config.component.as_str(),
        quarantined = %outcome.quarantined_slot,
        fallback = ?outcome.fallback_active,
        "recently promoted active slot became unhealthy; downgraded to previous version"
    );
    refresh_slot_pointers(shared, store, config.component);
    shared.update(|snapshot| {
        snapshot.phase = ComponentPhase::RollingBack;
        snapshot.rollback_count = snapshot.rollback_count.saturating_add(1);
    });
    if let Some(callback) = on_rollback {
        callback.notify(&outcome.notice);
    }
    true
}

#[expect(
    clippy::too_many_arguments,
    reason = "degraded failure transition forwards explicit borrowed handles"
)]
fn enter_failed_and_wait(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
    reason: DegradedReason,
    detail: String,
    poll_interval: Duration,
    control_tracker: &mut ControlTracker,
    updater: Option<&SharedUpdateState>,
    degraded_server: Option<&DegradedServerConfig>,
) -> bool {
    control_tracker.complete(shared);
    mark_failed(shared, store, component, detail.clone());
    let mut server = start_degraded_server_for_failure(
        shared,
        store,
        component,
        reason,
        &detail,
        degraded_server,
    );
    let should_retry = wait_in_failed_state_for_control(
        shared,
        store,
        component,
        poll_interval,
        control_tracker,
        updater,
    );
    // Explicitly stop and drop the temporary TcpListener before respawning the child.
    if let Some(active_server) = server.as_mut() {
        active_server.stop();
    }
    drop(server);
    should_retry
}

fn start_degraded_server_for_failure(
    shared: &Arc<SharedWorkerState>,
    store: &SlotStore,
    component: ComponentKind,
    reason: DegradedReason,
    detail: &str,
    degraded_server: Option<&DegradedServerConfig>,
) -> Option<DegradedHttpServer> {
    if component != ComponentKind::Core {
        return None;
    }
    let cfg = degraded_server?;
    let state = store.load_state().unwrap_or_default();
    let bind_addr = resolve_degraded_bind_addr(
        cfg.bind_addr,
        cfg.config_path.as_deref(),
        state.last_known_bind.as_deref(),
    );
    let (extra_secrets, fallback_key) = cfg
        .config_path
        .as_deref()
        .map(load_lenient_secrets_and_access_key)
        .unwrap_or_default();
    let access_key = cfg.access_key.clone().or(fallback_key);
    let redactor = cfg.redactor.as_ref();
    let snap = shared.snapshot();
    let recent_crashes = snap
        .recent_crashes
        .into_iter()
        .map(|mut crash| {
            crash.detail = scrub_diagnostic_text(&crash.detail, redactor, &extra_secrets);
            crash
        })
        .collect();
    let log_tail = cfg
        .log_file_path
        .as_deref()
        .map(|path| read_sanitized_log_tail(path, redactor, &extra_secrets))
        .unwrap_or_default();
    let last_panic = snap
        .last_panic
        .as_ref()
        .map(|panic| scrub_panic_report(panic, redactor, &extra_secrets));
    let report = DegradedReport {
        reason,
        detail: scrub_diagnostic_text(detail, redactor, &extra_secrets),
        last_exit_code: snap.last_exit_code,
        last_exit_hex: snap.last_exit_code.map(format_exit_code_hex),
        service_version: cfg.service_version.clone(),
        supervisor_root: store.root().display().to_string(),
        slots: SlotSummary::from_state(&state),
        recent_crashes,
        last_panic,
        log_tail,
        occurred_at_utc: current_utc_timestamp(),
    };
    match DegradedHttpServer::start(bind_addr, report, access_key) {
        Ok(server) => Some(server),
        Err(error) => {
            warn!(
                bind = %bind_addr,
                %error,
                "unable to bind degraded diagnostic HTTP server"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_initial_snapshot_marks_component_starting() {
        let shared = Arc::new(SharedWorkerState::new(ComponentKind::Core));
        assert_eq!(shared.snapshot().phase, ComponentPhase::Stopped);

        seed_initial_snapshot(&shared, &crate::slots::ComponentSlotState::default());

        assert_eq!(shared.snapshot().phase, ComponentPhase::Starting);
    }

    #[test]
    fn signal_restart_clears_failed_phase_before_waiters_observe_it() {
        let shared = SharedWorkerState::new(ComponentKind::Core);
        shared.update(|snapshot| {
            snapshot.phase = ComponentPhase::Failed;
            snapshot.last_error = Some("boot crash".to_owned());
        });

        shared.signal_restart();

        let snap = shared.snapshot();
        assert_eq!(snap.phase, ComponentPhase::Starting);
        assert_eq!(snap.last_error, None);
        assert!(shared.restart_requested.load(Ordering::Acquire));
    }

    #[test]
    fn load_initial_policy_fails_closed_to_default_manual_on_read_error() {
        let bad_path = std::env::temp_dir().join(format!(
            "keeppeek-supervisor-invalid-utf8-{}.toml",
            std::process::id()
        ));
        std::fs::write(&bad_path, [0xff_u8, 0xfe_u8, 0x00_u8]).unwrap();
        let cfg = AutoUpdateConfig {
            config_path: Some(bad_path.clone()),
            ..Default::default()
        };
        let policy = load_initial_policy(&cfg);
        assert_eq!(policy.mode, UpdatePolicyMode::Manual);
        assert_eq!(policy, cfg.default_policy);
        let _ = std::fs::remove_file(&bad_path);
    }
}
