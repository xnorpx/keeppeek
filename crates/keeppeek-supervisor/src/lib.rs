//! Multi-executable A/B supervisor and update channels for KeepPeek and KeepPeek Vision.
//!
//! Manages content-addressed child executables in an immutable slot layout and verifies Ed25519
//! Manifest v2 signatures and streaming SHA-256 digests.
//! Enforces same-major in-place updates (requiring a fresh install across major increments),
//! isolates child processes, coordinates live IPC under `<root>/runtime/`, and rolls back failing
//! upgrades automatically.
//!
//! Both slim host shells (`keeppeek-service` and `keeppeek-supervisor`) embed this crate.

pub mod acl;
pub mod control;
pub mod fetch;
pub mod manifest;
pub mod process;
pub mod slots;
pub mod supervisor;
mod updater;
pub mod version;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use version::{ReleaseVersion, SlotId};

/// Exit code returned by a supervised child to request a clean supervisor restart.
///
/// The supervisor waits for the child process to exit so file locks and sockets
/// release cleanly before launching a pending upgrade or restarting the slot.
pub const EXIT_CODE_RESTART_REQUESTED: u8 = 75;

/// Environment variable set to `"1"` when a child process runs under a supervisor.
pub const ENV_SUPERVISED: &str = "KEEPPEEK_SUPERVISED";

/// Environment variable naming the supervisor root directory for the current child process.
pub const ENV_SUPERVISOR_ROOT: &str = "KEEPPEEK_SUPERVISOR_ROOT";

/// Environment variable naming the readiness marker file written by a child process.
pub const ENV_READY_FILE: &str = "KEEPPEEK_SUPERVISOR_READY_FILE";

/// Environment variable naming the stop sentinel file created by the supervisor.
pub const ENV_STOP_FILE: &str = "KEEPPEEK_SUPERVISOR_STOP_FILE";

/// Environment variable passing the active slot semantic version string to a child process.
pub const ENV_ACTIVE_VERSION: &str = "KEEPPEEK_SUPERVISOR_VERSION";

/// Environment variable passing the host supervisor binary semantic version to a child process.
pub const ENV_HOST_SUPERVISOR_VERSION: &str = "KEEPPEEK_SUPERVISOR_HOST_VERSION";

/// Environment variable passing the supported runner protocol revision to a child process.
pub const ENV_RUNNER_PROTOCOL_VERSION: &str = "KEEPPEEK_RUNNER_PROTOCOL_VERSION";

/// Environment variable passing the active content-addressed `SlotId` to a child process.
pub const ENV_ACTIVE_SLOT: &str = "KEEPPEEK_SUPERVISOR_SLOT";

/// Environment variable passing the supervised component name to a child process.
pub const ENV_COMPONENT: &str = "KEEPPEEK_SUPERVISOR_COMPONENT";

/// JSON payload written atomically by a child process when startup reaches readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyMarker {
    /// Operating system process identifier of the ready child.
    pub pid: u32,
    /// Application version reported by the child process.
    pub version: String,
    /// Confirmation flag that startup completed cleanly.
    pub ready: bool,
}

/// Returns true when the current process runs under a KeepPeek supervisor.
#[must_use]
pub fn is_supervised_process() -> bool {
    std::env::var(ENV_SUPERVISED)
        .map(|value| value.trim() == "1")
        .unwrap_or(false)
}

/// Returns the supervisor root directory from environment variables when supervised.
#[must_use]
pub fn supervisor_root_from_env() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os(ENV_SUPERVISOR_ROOT).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(root));
    }
    let sentinel = std::env::var_os(ENV_READY_FILE)
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os(ENV_STOP_FILE).filter(|value| !value.is_empty()))?;
    let runtime_dir = Path::new(&sentinel).parent()?;
    if runtime_dir.file_name().and_then(|name| name.to_str()) != Some("runtime") {
        return None;
    }
    runtime_dir
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// Returns the active [`SlotId`] passed to the child process, if present and valid.
#[must_use]
pub fn active_slot_from_env() -> Option<SlotId> {
    let raw = std::env::var(ENV_ACTIVE_SLOT).ok()?;
    SlotId::from_str(raw.trim()).ok()
}

/// Returns the active [`ReleaseVersion`] passed to the child process, if present and valid.
#[must_use]
pub fn active_version_from_env() -> Option<ReleaseVersion> {
    let raw = std::env::var(ENV_ACTIVE_VERSION).ok()?;
    ReleaseVersion::from_str(raw.trim()).ok()
}

/// Returns the running host supervisor [`ReleaseVersion`] passed to the child process, if valid.
#[must_use]
pub fn host_supervisor_version_from_env() -> Option<ReleaseVersion> {
    let raw = std::env::var(ENV_HOST_SUPERVISOR_VERSION).ok()?;
    ReleaseVersion::from_str(raw.trim()).ok()
}

/// Returns the runner protocol version passed by the running supervisor, if present and valid.
#[must_use]
pub fn runner_protocol_version_from_env() -> Option<u32> {
    let raw = std::env::var(ENV_RUNNER_PROTOCOL_VERSION).ok()?;
    raw.trim().parse::<u32>().ok().filter(|&value| value >= 1)
}

/// Returns the stop sentinel path configured for the current child process, if any.
#[must_use]
pub fn stop_file_from_env() -> Option<PathBuf> {
    std::env::var_os(ENV_STOP_FILE)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Returns true when the supervisor created the stop sentinel file.
#[must_use]
pub fn stop_requested(stop_file: Option<&Path>) -> bool {
    stop_file.is_some_and(Path::exists)
}

/// Writes the child readiness marker atomically when the `KEEPPEEK_SUPERVISOR_READY_FILE` env var
/// is set (non-empty).
///
/// Returns `Ok(())` without writing when the environment variable is unset.
///
/// # Errors
/// Returns an I/O error if creating parent directories, writing, syncing, or renaming fails.
pub fn signal_ready_from_env(version: &str) -> std::io::Result<()> {
    let Some(path) = std::env::var_os(ENV_READY_FILE).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    write_ready_marker(Path::new(&path), std::process::id(), version)
}

/// Writes a [`ReadyMarker`] atomically to `path`.
///
/// # Errors
/// Returns an I/O error if serialization, file creation, syncing, or rename fails.
pub fn write_ready_marker(path: &Path, pid: u32, version: &str) -> std::io::Result<()> {
    let marker = ReadyMarker {
        pid,
        version: version.to_owned(),
        ready: true,
    };
    let payload = serde_json::to_vec(&marker).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp_path = path.with_extension(format!("ready-{pid}.tmp"));
    let mut file = fs::File::create(&temp_path)?;
    file.write_all(&payload)?;
    file.sync_all()?;
    drop(file);
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    Ok(())
}
