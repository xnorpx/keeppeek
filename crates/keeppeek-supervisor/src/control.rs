//! Live runtime IPC primitives shared across CLI and Windows SCM service hosts.
//!
//! All live supervisor coordination lives under `<supervisor_root>/runtime/`:
//! - `supervisor.lock`: exclusive OS file lock held for [`crate::supervisor::SupervisorHandle`]'s lifetime.
//! - `supervisor-status.json`: bounded atomic snapshot of live worker phases, PIDs, and control IDs.
//! - `control-<component>.json`: bounded atomic command file read and unlinked before child drain.

use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::acl::create_private_dir_all;
use crate::manifest::{CURRENT_RUNNER_PROTOCOL_VERSION, ComponentKind};
use crate::slots::{CachedUpdateCheck, write_atomically};
use crate::supervisor::{ComponentPhase, ComponentSnapshot};
use crate::version::{SlotId, UpdateChannel, current_supervisor_version};

/// Schema version for `runtime/supervisor-status.json` and `runtime/control-*.json`.
pub const CONTROL_SCHEMA_VERSION_V1: u32 = 1;

/// Maximum serialized byte size allowed for `runtime/supervisor-status.json`.
pub const MAX_STATUS_FILE_BYTES: u64 = 64 * 1024;

/// Maximum serialized byte size allowed for `runtime/control-<component>.json`.
pub const MAX_CONTROL_FILE_BYTES: u64 = 4 * 1024;

/// Maximum length of a `request_id` string in bytes.
pub const MAX_REQUEST_ID_BYTES: usize = 64;

/// Maximum `config.toml` size read by the lightweight `[updates]` policy loader (2 MiB).
pub const MAX_CONFIG_POLICY_FILE_BYTES: u64 = 2 * 1024 * 1024;

const SUPERVISOR_LOCK_FILE: &str = "supervisor.lock";
const LIVE_STATUS_FILE: &str = "supervisor-status.json";
const WAIT_POLL_INTERVAL_MS: u64 = 40;

static CONTROL_REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

const _: () = {
    assert!(MAX_CONTROL_FILE_BYTES > 0);
    assert!(MAX_STATUS_FILE_BYTES >= MAX_CONTROL_FILE_BYTES);
    assert!(MAX_REQUEST_ID_BYTES >= 16);
};

/// Configured background update policy mode read from `[updates].mode` in `config.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePolicyMode {
    /// Disable background checks and downloads; only explicit operator actions run.
    Manual,
    /// Periodically check for updates and cache metadata without staging or restarting.
    #[default]
    Notify,
    /// Periodically check, verify, stage, and apply compatible signed updates automatically.
    Auto,
}

impl UpdatePolicyMode {
    /// Returns the canonical lowercase mode identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Notify => "notify",
            Self::Auto => "auto",
        }
    }
}

impl fmt::Display for UpdatePolicyMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for UpdatePolicyMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim() {
            "manual" => Ok(Self::Manual),
            "notify" => Ok(Self::Notify),
            "auto" => Ok(Self::Auto),
            other => Err(format!(
                "invalid update policy mode `{other}` (expected `manual`, `notify`, or `auto`)"
            )),
        }
    }
}

/// Supervisor update policy parsed from `[updates]` in `config.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePolicy {
    /// Configured remote update channel (`release` or `main`), or `None` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<UpdateChannel>,
    /// Configured update automation mode (`manual`, `notify`, or `auto`).
    #[serde(default)]
    pub mode: UpdatePolicyMode,
}

impl UpdatePolicy {
    /// Resolves the remote update channel to poll for `running_slot`, or `None` for unmanaged
    /// `local` developer slots without an explicit remote channel override.
    #[must_use]
    pub const fn effective_remote_channel(
        &self,
        running_slot: Option<&SlotId>,
    ) -> Option<UpdateChannel> {
        if let Some(channel) = self.channel
            && channel.is_remote()
        {
            return Some(channel);
        }
        if let Some(slot) = running_slot {
            return match slot.channel() {
                UpdateChannel::Release => Some(UpdateChannel::Release),
                UpdateChannel::Main => Some(UpdateChannel::Main),
                UpdateChannel::Local => None,
            };
        }
        Some(UpdateChannel::Release)
    }
}

/// Loads `[updates]` policy from `config_path`, returning defaults when the file does not exist.
///
/// # Errors
/// Returns an I/O error if reading fails or the file exceeds [`MAX_CONFIG_POLICY_FILE_BYTES`].
pub fn load_update_policy_from_config(config_path: &Path) -> std::io::Result<UpdatePolicy> {
    let file = match File::open(config_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(UpdatePolicy::default());
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_POLICY_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CONFIG_POLICY_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("config file exceeds {MAX_CONFIG_POLICY_FILE_BYTES} bytes"),
        ));
    }
    let content = String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(parse_update_policy_toml(&content))
}

/// Parses the minimal `[updates]` `channel` and `mode` keys from a TOML configuration document.
///
/// Rejects `"local"` for `channel` so remote policy never activates local unsigned slots.
#[must_use]
pub fn parse_update_policy_toml(content: &str) -> UpdatePolicy {
    // ponytail: Minimal stdlib `[updates]` reader keeps zero extra crates in `keeppeek-supervisor`;
    // upgrade to workspace `toml` if `[updates]` ever grows nested tables or arrays.
    let mut policy = UpdatePolicy::default();
    let mut in_updates_table = false;
    let mut multiline_delim: Option<&'static str> = None;

    for raw_line in content.strip_prefix('\u{feff}').unwrap_or(content).lines() {
        let line = raw_line.trim();
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        let cleaned = strip_toml_comment(line).trim();
        if cleaned.is_empty() {
            continue;
        }
        if let Some(delim) = opens_unclosed_multiline_string(cleaned) {
            multiline_delim = Some(delim);
            continue;
        }
        if cleaned.starts_with('[') && cleaned.ends_with(']') {
            let header = cleaned.trim_start_matches('[').trim_end_matches(']').trim();
            in_updates_table = !cleaned.starts_with("[[") && header == "updates";
            continue;
        }
        let Some((raw_key, raw_value)) = cleaned.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let target_key = if in_updates_table {
            Some(key)
        } else {
            key.strip_prefix("updates.").map(str::trim)
        };
        let Some(field) = target_key else {
            continue;
        };
        let Some(value) = parse_toml_basic_string(raw_value.trim()) else {
            continue;
        };
        apply_policy_field(&mut policy, field, value);
    }
    policy
}

fn apply_policy_field(policy: &mut UpdatePolicy, field: &str, value: &str) {
    match field {
        "channel" => match value {
            "release" => policy.channel = Some(UpdateChannel::Release),
            "main" => policy.channel = Some(UpdateChannel::Main),
            _ => {}
        },
        "mode" => {
            if let Ok(mode) = UpdatePolicyMode::from_str(value) {
                policy.mode = mode;
            }
        }
        _ => {}
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn opens_unclosed_multiline_string(line: &str) -> Option<&'static str> {
    for delim in ["\"\"\"", "'''"] {
        if let Some(pos) = line.find(delim)
            && !line[pos + 3..].contains(delim)
        {
            return Some(delim);
        }
    }
    None
}

fn parse_toml_basic_string(raw: &str) -> Option<&str> {
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(inner.trim());
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(inner.trim());
    }
    None
}

/// Live state of the supervisor background runtime auto-update engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorUpdateState {
    /// No check, download, or slot cutover is active.
    #[default]
    Idle,
    /// Querying the remote release feed and verifying the signed manifest.
    Checking,
    /// Downloading and verifying a signed executable binary.
    Downloading,
    /// A verified update is staged in an A/B slot awaiting cutover.
    Staged,
    /// Draining and restarting the child process onto the staged slot.
    Applying,
    /// The most recent check, download, or cutover attempt failed.
    Error,
}

impl SupervisorUpdateState {
    /// Returns the canonical lowercase state name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Downloading => "downloading",
            Self::Staged => "staged",
            Self::Applying => "applying",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for SupervisorUpdateState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

fn default_supervisor_version_string() -> String {
    current_supervisor_version().to_string()
}

const fn default_runner_protocol_version() -> u32 {
    CURRENT_RUNNER_PROTOCOL_VERSION
}

/// External live action delivered to a running supervisor via `<root>/runtime/control-<component>.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    /// Drain and restart only when a `pending` slot exists for the target component.
    ApplyPending,
    /// Unconditionally drain and restart the target component.
    Restart,
    /// Check, download, verify, stage, and apply a signed remote update for `channel`.
    ApplyUpdate {
        /// Remote release channel (`release` or `main`) to install.
        channel: UpdateChannel,
    },
    /// Reload `[updates]` policy from `config.toml` and trigger a prompt check when `auto`.
    ReloadPolicy,
}

/// Bounded command payload written by CLI tools and consumed once by the live supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlRequest {
    /// Control schema version (must be [`CONTROL_SCHEMA_VERSION_V1`]).
    pub schema_version: u32,
    /// Unique identifier echoed into `last_control_id` when the request completes.
    pub request_id: String,
    /// Requested supervisor action.
    pub action: ControlAction,
    /// Unix timestamp in milliseconds when the caller issued the request.
    pub requested_at_unix_ms: u64,
}

/// Live supervisor status snapshot written atomically to `<root>/runtime/supervisor-status.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSupervisorStatus {
    /// Status schema version (must be [`CONTROL_SCHEMA_VERSION_V1`]).
    pub schema_version: u32,
    /// Operating system process identifier of the owning supervisor host.
    pub supervisor_pid: u32,
    /// Compiled semantic version of the running supervisor host (`CARGO_PKG_VERSION`).
    #[serde(default = "default_supervisor_version_string")]
    pub supervisor_version: String,
    /// Runner/supervisor contract revision supported by the running supervisor host.
    #[serde(default = "default_runner_protocol_version")]
    pub runner_protocol_version: u32,
    /// True when the running supervisor host opted into `--allow-local`.
    pub allow_local: bool,
    /// Unix timestamp in milliseconds when the supervisor persisted this snapshot.
    pub updated_at_unix_ms: u64,
    /// Active `[updates]` policy currently enforced by the supervisor.
    #[serde(default)]
    pub update_policy: UpdatePolicy,
    /// Live state of the background runtime auto-update engine.
    #[serde(default)]
    pub update_state: SupervisorUpdateState,
    /// Most recent error reported by the background update engine, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_error: Option<String>,
    /// Most recent remote update check metadata observed by the supervisor, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<CachedUpdateCheck>,
    /// Core `keeppeek` component runtime status.
    pub core: ComponentSnapshot,
    /// Optional `keeppeek-vision` component runtime status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<ComponentSnapshot>,
}

impl LiveSupervisorStatus {
    /// Returns the component snapshot for `component`, if enabled.
    #[must_use]
    pub const fn component(&self, component: ComponentKind) -> Option<&ComponentSnapshot> {
        match component {
            ComponentKind::Core => Some(&self.core),
            ComponentKind::Vision => self.vision.as_ref(),
        }
    }
}

/// Errors produced when coordinating live supervisor lock, status, or control IPC.
#[derive(Debug)]
pub enum ControlError {
    /// Another supervisor process already holds `<root>/runtime/supervisor.lock`.
    AlreadyRunning { lock_path: PathBuf },
    /// No live supervisor currently holds `<root>/runtime/supervisor.lock`.
    SupervisorNotRunning { root: PathBuf },
    /// Requested component is not enabled in the live supervisor.
    ComponentNotEnabled(ComponentKind),
    /// A pending upgrade triggered by this control request failed probation and rolled back.
    RolledBack { snapshot: Box<ComponentSnapshot> },
    /// Target component entered [`ComponentPhase::Failed`] while processing the control request.
    ApplyFailed {
        component: ComponentKind,
        detail: String,
    },
    /// Timed out waiting for the live supervisor to finish processing `request_id`.
    WaitTimedOut {
        component: ComponentKind,
        request_id: String,
        timeout_ms: u64,
    },
    /// Invalid or unsupported status/control payload.
    InvalidPayload(String),
    /// Filesystem I/O failed.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning { lock_path } => write!(
                formatter,
                "another KeepPeek supervisor is already running on {}",
                lock_path.display()
            ),
            Self::SupervisorNotRunning { root } => write!(
                formatter,
                "no live KeepPeek supervisor is running on {}",
                root.display()
            ),
            Self::ComponentNotEnabled(component) => write!(
                formatter,
                "component `{component}` is not enabled in the running supervisor"
            ),
            Self::RolledBack { snapshot } => write!(
                formatter,
                "component `{}` rolled back after failed probation (running slot: {:?}, detail: {})",
                snapshot.component,
                snapshot.running_slot,
                snapshot
                    .last_error
                    .as_deref()
                    .unwrap_or("pending release failed health check")
            ),
            Self::ApplyFailed { component, detail } => {
                write!(
                    formatter,
                    "component `{component}` failed during apply: {detail}"
                )
            }
            Self::WaitTimedOut {
                component,
                request_id,
                timeout_ms,
            } => write!(
                formatter,
                "timed out after {timeout_ms} ms waiting for `{component}` control request `{request_id}`"
            ),
            Self::InvalidPayload(detail) => {
                write!(formatter, "invalid supervisor IPC payload: {detail}")
            }
            Self::Io { path, source } => write!(
                formatter,
                "supervisor runtime IPC I/O failed at {}: {source}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for ControlError {}

/// Exclusive OS lock held for the lifetime of a live [`crate::supervisor::SupervisorHandle`].
pub struct SupervisorProcessLock {
    _file: File,
}

impl SupervisorProcessLock {
    /// Acquires `<runtime_dir>/supervisor.lock` without blocking.
    ///
    /// # Errors
    /// Returns [`ControlError::AlreadyRunning`] if another supervisor owns `runtime_dir`, or
    /// [`ControlError::Io`] on filesystem failure.
    pub fn try_acquire(runtime_dir: &Path) -> Result<Self, ControlError> {
        create_private_dir_all(runtime_dir).map_err(|source| ControlError::Io {
            path: runtime_dir.to_path_buf(),
            source,
        })?;
        let lock_path = runtime_dir.join(SUPERVISOR_LOCK_FILE);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|source| ControlError::Io {
                path: lock_path.clone(),
                source,
            })?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(ControlError::AlreadyRunning { lock_path }),
            Err(TryLockError::Error(source)) => Err(ControlError::Io {
                path: lock_path,
                source,
            }),
        }
    }
}

/// Returns true when a live supervisor currently holds `<root>/runtime/supervisor.lock`.
#[must_use]
pub fn is_supervisor_running(root: &Path) -> bool {
    let lock_path = root.join("runtime").join(SUPERVISOR_LOCK_FILE);
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&lock_path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// Returns the control file path `<root>/runtime/control-<component>.json`.
#[must_use]
pub fn control_file_path(root: &Path, component: ComponentKind) -> PathBuf {
    root.join("runtime")
        .join(format!("control-{}.json", component.as_str()))
}

/// Returns the live status file path `<root>/runtime/supervisor-status.json`.
#[must_use]
pub fn live_status_path(root: &Path) -> PathBuf {
    root.join("runtime").join(LIVE_STATUS_FILE)
}

/// Removes any leftover `control-<component>.json` file on supervisor startup.
pub fn cleanup_stale_control_file(root: &Path, component: ComponentKind) {
    let _ = fs::remove_file(control_file_path(root, component));
}

/// Persists `status` atomically to `<root>/runtime/supervisor-status.json`.
///
/// # Errors
/// Returns [`ControlError`] if serialization or atomic file replacement fails.
pub fn write_live_status(root: &Path, status: &LiveSupervisorStatus) -> Result<(), ControlError> {
    let bytes = serde_json::to_vec_pretty(status)
        .map_err(|error| ControlError::InvalidPayload(error.to_string()))?;
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if len > MAX_STATUS_FILE_BYTES {
        return Err(ControlError::InvalidPayload(format!(
            "live status size {len} exceeds {MAX_STATUS_FILE_BYTES} bytes"
        )));
    }
    let path = live_status_path(root);
    write_atomically(&path, &bytes).map_err(|error| ControlError::Io {
        path,
        source: std::io::Error::other(error),
    })
}

/// Reads `<root>/runtime/supervisor-status.json` if present and valid.
///
/// # Errors
/// Returns [`ControlError`] when an existing file is oversized, unreadable, or malformed.
pub fn read_live_status(root: &Path) -> Result<Option<LiveSupervisorStatus>, ControlError> {
    let path = live_status_path(root);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ControlError::Io { path, source }),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATUS_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| ControlError::Io {
            path: path.clone(),
            source,
        })?;
    let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if len > MAX_STATUS_FILE_BYTES {
        return Err(ControlError::InvalidPayload(format!(
            "live status file is {len} bytes, exceeding {MAX_STATUS_FILE_BYTES} bytes"
        )));
    }
    let status: LiveSupervisorStatus = serde_json::from_slice(&bytes)
        .map_err(|error| ControlError::InvalidPayload(error.to_string()))?;
    if status.schema_version != CONTROL_SCHEMA_VERSION_V1 {
        return Err(ControlError::InvalidPayload(format!(
            "unsupported live status schema {}",
            status.schema_version
        )));
    }
    Ok(Some(status))
}

/// Atomically writes a new control request to `<root>/runtime/control-<component>.json`.
///
/// # Errors
/// Returns [`ControlError`] if serialization or atomic persistence fails.
pub fn write_control_request(
    root: &Path,
    component: ComponentKind,
    action: ControlAction,
) -> Result<ControlRequest, ControlError> {
    let now_ms = current_unix_time_ms();
    let seq = CONTROL_REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let request_id = format!("req-{}-{now_ms}-{seq}", std::process::id());
    debug_assert!(is_valid_request_id(&request_id));
    let request = ControlRequest {
        schema_version: CONTROL_SCHEMA_VERSION_V1,
        request_id,
        action,
        requested_at_unix_ms: now_ms,
    };
    let bytes = serde_json::to_vec(&request)
        .map_err(|error| ControlError::InvalidPayload(error.to_string()))?;
    create_private_dir_all(root).map_err(|source| ControlError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let path = control_file_path(root, component);
    write_atomically(&path, &bytes).map_err(|error| ControlError::Io {
        path,
        source: std::io::Error::other(error),
    })?;
    Ok(request)
}

/// Atomically claims and removes `<root>/runtime/control-<component>.json` if present.
///
/// Renames to a private claim path before reading so concurrent writes survive.
/// Removes the claim before draining to prevent crash replay loops.
#[must_use]
pub fn take_control_request(root: &Path, component: ComponentKind) -> Option<ControlRequest> {
    let path = control_file_path(root, component);
    let seq = CONTROL_REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let claimed = root.join("runtime").join(format!(
        ".control-{}.claim-{}-{seq}.tmp",
        component.as_str(),
        std::process::id()
    ));
    if fs::rename(&path, &claimed).is_err() {
        return None;
    }
    let mut bytes = Vec::new();
    let read_ok = File::open(&claimed).ok().is_some_and(|file| {
        file.take(MAX_CONTROL_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_ok()
    });
    let _ = fs::remove_file(&claimed);
    if !read_ok || u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_CONTROL_FILE_BYTES {
        return None;
    }
    let request: ControlRequest = serde_json::from_slice(&bytes).ok()?;
    if request.schema_version != CONTROL_SCHEMA_VERSION_V1
        || !is_valid_request_id(&request.request_id)
    {
        return None;
    }
    Some(request)
}

/// Waits until the live supervisor finishes processing `request_id` for `component`.
///
/// Fails fast when no supervisor holds `runtime/supervisor.lock`, on rollback, or on
/// [`ComponentPhase::Failed`].
///
/// # Errors
/// Returns [`ControlError`] on missing supervisor, disabled component, rollback, terminal failure,
/// or timeout.
pub fn wait_for_control_completion(
    root: &Path,
    component: ComponentKind,
    request_id: &str,
    timeout_ms: u64,
) -> Result<ComponentSnapshot, ControlError> {
    if !is_supervisor_running(root) {
        return Err(ControlError::SupervisorNotRunning {
            root: root.to_path_buf(),
        });
    }
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    while Instant::now() < deadline {
        if !is_supervisor_running(root) {
            return Err(ControlError::SupervisorNotRunning {
                root: root.to_path_buf(),
            });
        }
        if let Ok(Some(live)) = read_live_status(root) {
            let Some(comp) = live.component(component) else {
                return Err(ControlError::ComponentNotEnabled(component));
            };
            if comp.last_control_id.as_deref() == Some(request_id) {
                if comp.phase == ComponentPhase::Failed {
                    return Err(ControlError::ApplyFailed {
                        component,
                        detail: comp
                            .last_error
                            .clone()
                            .unwrap_or_else(|| "component failed during apply".to_owned()),
                    });
                }
                if comp.last_control_rolled_back {
                    return Err(ControlError::RolledBack {
                        snapshot: Box::new(comp.clone()),
                    });
                }
                if comp.phase == ComponentPhase::Running {
                    return Ok(comp.clone());
                }
            }
        }
        thread::sleep(Duration::from_millis(WAIT_POLL_INTERVAL_MS));
    }
    Err(ControlError::WaitTimedOut {
        component,
        request_id: request_id.to_owned(),
        timeout_ms,
    })
}

/// Returns current whole-millisecond Unix timestamp (saturating to `u64::MAX`).
#[must_use]
pub fn current_unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

fn is_valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::ReleaseVersion;

    #[test]
    fn parses_updates_policy_toml_safely_and_rejects_local_channel() {
        let toml = "\u{feff}\
            [server]\n\
            note = \"\"\"\n\
            [updates]\n\
            channel = \"release\"\n\
            mode = \"manual\"\n\
            \"\"\"\n\
            \n\
            [updates] # policy section\n\
            channel = \"main\" # master builds\n\
            mode = 'auto'\n\
            \n\
            [logging]\n\
            mode = \"manual\"\n";
        let policy = parse_update_policy_toml(toml);
        assert_eq!(policy.channel, Some(UpdateChannel::Main));
        assert_eq!(policy.mode, UpdatePolicyMode::Auto);

        let local_rejected =
            parse_update_policy_toml("[updates]\nchannel = \"local\"\nmode = \"manual\"\n");
        assert_eq!(local_rejected.channel, None);
        assert_eq!(local_rejected.mode, UpdatePolicyMode::Manual);

        let dotted =
            parse_update_policy_toml("updates.channel = \"release\"\nupdates.mode = \"notify\"\n");
        assert_eq!(dotted.channel, Some(UpdateChannel::Release));
        assert_eq!(dotted.mode, UpdatePolicyMode::Notify);

        let empty = parse_update_policy_toml("");
        assert_eq!(empty.channel, None);
        assert_eq!(empty.mode, UpdatePolicyMode::Notify);
    }

    #[test]
    fn control_actions_and_effective_channels_round_trip() {
        for action in [
            ControlAction::ApplyPending,
            ControlAction::Restart,
            ControlAction::ReloadPolicy,
            ControlAction::ApplyUpdate {
                channel: UpdateChannel::Main,
            },
            ControlAction::ApplyUpdate {
                channel: UpdateChannel::Release,
            },
        ] {
            let json = serde_json::to_string(&action).unwrap();
            let decoded: ControlAction = serde_json::from_str(&json).unwrap();
            assert_eq!(decoded, action);
        }

        let local_slot = SlotId::new(
            UpdateChannel::Local,
            ReleaseVersion::new(0, 1, 0),
            None,
            &"ab".repeat(32),
        )
        .unwrap();
        let unset_policy = UpdatePolicy::default();
        assert_eq!(
            unset_policy.effective_remote_channel(Some(&local_slot)),
            None
        );
        assert_eq!(
            unset_policy.effective_remote_channel(None),
            Some(UpdateChannel::Release)
        );
        let main_policy = UpdatePolicy {
            channel: Some(UpdateChannel::Main),
            mode: UpdatePolicyMode::Auto,
        };
        assert_eq!(
            main_policy.effective_remote_channel(Some(&local_slot)),
            Some(UpdateChannel::Main)
        );
    }
}
