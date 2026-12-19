//! Configuration settings for the embedded KeepPeek MCP endpoint.
//!
//! All settings live under `[mcp]` in `config.toml`. The endpoint is disabled by
//! default and enforces explicit bounds on concurrency, payload sizes, timeouts,
//! and snapshot generation.

use super::{
    Config, load_secrets, usage_reporting::table_revision,
    validated_configuration_table_with_secrets, write_private_file_atomically,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Threshold (7 days, in seconds) after which an enabled MCP endpoint raises a warning.
pub const MCP_LONG_ENABLED_WARNING_AFTER_SECS: u64 = 7 * 24 * 60 * 60;

const _: () = {
    assert!(MCP_LONG_ENABLED_WARNING_AFTER_SECS == 604_800);
};

const fn is_false(value: &bool) -> bool {
    !*value
}

/// Default maximum concurrent MCP requests.
pub const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 4;
/// Minimum allowed concurrent MCP requests.
pub const MIN_MAX_CONCURRENT_REQUESTS: usize = 1;
/// Maximum allowed concurrent MCP requests.
pub const MAX_MAX_CONCURRENT_REQUESTS: usize = 32;

/// Default maximum MCP JSON-RPC response size in bytes.
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 65_536;
/// Minimum allowed MCP JSON-RPC response size in bytes.
pub const MIN_MAX_RESPONSE_BYTES: usize = 4_096;
/// Maximum allowed MCP JSON-RPC response size in bytes.
pub const MAX_MAX_RESPONSE_BYTES: usize = 262_144;

/// Default MCP request timeout in seconds.
pub const DEFAULT_REQUEST_TIMEOUT_SECONDS: u64 = 15;
/// Minimum allowed MCP request timeout in seconds.
pub const MIN_REQUEST_TIMEOUT_SECONDS: u64 = 1;
/// Maximum allowed MCP request timeout in seconds.
pub const MAX_REQUEST_TIMEOUT_SECONDS: u64 = 60;

/// Default maximum snapshot payload size in bytes.
pub const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 262_144;
/// Minimum allowed snapshot payload size in bytes.
pub const MIN_MAX_SNAPSHOT_BYTES: usize = 16_384;
/// Maximum allowed snapshot payload size in bytes.
pub const MAX_MAX_SNAPSHOT_BYTES: usize = 1_048_576;

/// Default maximum snapshot image dimension in pixels.
pub const DEFAULT_MAX_SNAPSHOT_DIMENSION: u32 = 1280;
/// Minimum allowed snapshot image dimension in pixels.
pub const MIN_MAX_SNAPSHOT_DIMENSION: u32 = 160;
/// Maximum allowed snapshot image dimension in pixels.
pub const MAX_MAX_SNAPSHOT_DIMENSION: u32 = 1920;

/// Default minimum interval between snapshots per camera in seconds.
pub const DEFAULT_SNAPSHOT_MIN_INTERVAL_SECONDS: u64 = 5;
/// Minimum allowed interval between snapshots per camera in seconds.
pub const MIN_SNAPSHOT_MIN_INTERVAL_SECONDS: u64 = 1;
/// Maximum allowed interval between snapshots per camera in seconds.
pub const MAX_SNAPSHOT_MIN_INTERVAL_SECONDS: u64 = 300;

/// Default maximum byte budget for one camera debug capture session (64 MiB).
pub const DEFAULT_MAX_DEBUG_CAPTURE_BYTES: usize = 67_108_864;
/// Minimum allowed byte budget for one camera debug capture session (1 MiB).
pub const MIN_MAX_DEBUG_CAPTURE_BYTES: usize = 1_048_576;
/// Maximum allowed byte budget for one camera debug capture session (256 MiB).
pub const MAX_MAX_DEBUG_CAPTURE_BYTES: usize = 268_435_456;

/// Default maximum retained disk storage budget for camera debug captures in bytes (512 MiB).
pub const DEFAULT_MAX_DEBUG_STORAGE_BYTES: u64 = 536_870_912;
/// Minimum allowed retained disk storage budget for camera debug captures in bytes (16 MiB).
pub const MIN_MAX_DEBUG_STORAGE_BYTES: u64 = 16_777_216;
/// Maximum allowed retained disk storage budget for camera debug captures in bytes (4 GiB).
pub const MAX_MAX_DEBUG_STORAGE_BYTES: u64 = 4_294_967_296;

/// Maximum number of camera IDs permitted in `[mcp].debug_camera_ids`.
pub const MAX_DEBUG_CAMERA_IDS: usize = 256;
/// Maximum byte length of one entry in `[mcp].debug_camera_ids`.
pub const MAX_DEBUG_CAMERA_ID_BYTES: usize = 128;

/// Maximum number of camera IDs permitted in `[mcp].data_camera_ids`.
pub const MAX_DATA_CAMERA_IDS: usize = 256;
/// Maximum byte length of one entry in `[mcp].data_camera_ids`.
pub const MAX_DATA_CAMERA_ID_BYTES: usize = 128;

/// Default maximum frames sampled by one MCP timeline frame-sampling request.
pub const DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES: u32 = 8;
/// Minimum allowed frames sampled by one MCP timeline frame-sampling request.
pub const MIN_MAX_TIMELINE_SAMPLE_FRAMES: u32 = 1;
/// Maximum allowed frames sampled by one MCP timeline frame-sampling request.
pub const MAX_MAX_TIMELINE_SAMPLE_FRAMES: u32 = 16;

const _: () = {
    assert!(MIN_MAX_DEBUG_CAPTURE_BYTES <= DEFAULT_MAX_DEBUG_CAPTURE_BYTES);
    assert!(DEFAULT_MAX_DEBUG_CAPTURE_BYTES <= MAX_MAX_DEBUG_CAPTURE_BYTES);
    assert!(MIN_MAX_DEBUG_STORAGE_BYTES <= DEFAULT_MAX_DEBUG_STORAGE_BYTES);
    assert!(DEFAULT_MAX_DEBUG_STORAGE_BYTES <= MAX_MAX_DEBUG_STORAGE_BYTES);
    assert!(MAX_DEBUG_CAMERA_IDS > 0);
    assert!(MAX_DEBUG_CAMERA_ID_BYTES > 0);
    assert!(MAX_DATA_CAMERA_IDS > 0);
    assert!(MAX_DATA_CAMERA_ID_BYTES > 0);
    assert!(MIN_MAX_TIMELINE_SAMPLE_FRAMES <= DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES);
    assert!(DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES <= MAX_MAX_TIMELINE_SAMPLE_FRAMES);
};

/// Embedded MCP server settings stored under `[mcp]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
    /// Enables the embedded `POST /mcp` endpoint when set to `true`.
    #[serde(default)]
    pub enabled: bool,
    /// Unix timestamp (seconds) of the latest MCP enable transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_at_unix_secs: Option<u64>,
    /// Suppresses the 7-day enabled MCP health/UI warning until MCP turns off or camera debugging
    /// expands.
    #[serde(default, skip_serializing_if = "is_false")]
    pub long_enabled_warning_silenced: bool,
    /// Snapshot of `debug_camera_ids` acknowledged when silencing the camera-debugging warning.
    ///
    /// `None` leaves the warning active, and `Some(vec![])` acknowledges all cameras. Expanding
    /// `debug_camera_ids` beyond this scope or enabling `allow_camera_debugging` across a restart
    /// re-arms the warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_debugging_warning_silenced_ids: Option<Vec<String>>,
    /// Snapshot of `data_camera_ids` acknowledged when silencing the data-management warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_management_warning_silenced_ids: Option<Vec<String>>,
    /// Snapshot of `data_camera_ids` acknowledged when silencing the destructive-writes warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_data_writes_warning_silenced_ids: Option<Vec<String>>,
    /// Allows Administrator write tools through MCP when set to `true`.
    #[serde(default)]
    pub allow_writes: bool,
    /// Allows Administrator on-camera hardware device setting writes through MCP when set to `true`.
    #[serde(default)]
    pub allow_camera_device_writes: bool,
    /// Allows camera snapshot tools through MCP when set to `true`.
    #[serde(default)]
    pub allow_snapshots: bool,
    /// Allows raw Administrator camera debugging captures, transcripts, and credentials when `true`.
    #[serde(default)]
    pub allow_camera_debugging: bool,
    /// Allows Administrator non-destructive data management tools through MCP when set to `true`.
    #[serde(default)]
    pub allow_data_management: bool,
    /// Allows Administrator irreversible recording and event deletion tools through MCP when `true`.
    #[serde(default)]
    pub allow_destructive_data_writes: bool,
    /// Maximum number of MCP requests that can execute at the same time.
    #[serde(default = "default_max_concurrent_requests")]
    pub max_concurrent_requests: usize,
    /// Maximum serialized JSON-RPC response payload size in bytes.
    #[serde(default = "default_max_response_bytes")]
    pub max_response_bytes: usize,
    /// Maximum execution time for one MCP request in seconds.
    #[serde(default = "default_request_timeout_seconds")]
    pub request_timeout_seconds: u64,
    /// Maximum encoded snapshot payload size in bytes.
    #[serde(default = "default_max_snapshot_bytes")]
    pub max_snapshot_bytes: usize,
    /// Maximum snapshot width or height in pixels.
    #[serde(default = "default_max_snapshot_dimension")]
    pub max_snapshot_dimension: u32,
    /// Minimum interval in seconds between consecutive snapshots for one camera.
    #[serde(default = "default_snapshot_min_interval_seconds")]
    pub snapshot_min_interval_seconds: u64,
    /// Maximum frames sampled by one `sample_timeline_frames` call.
    #[serde(default = "default_max_timeline_sample_frames")]
    pub max_timeline_sample_frames: u32,
    /// Maximum byte budget for one camera debug capture session.
    #[serde(default = "default_max_debug_capture_bytes")]
    pub max_debug_capture_bytes: usize,
    /// Maximum retained disk storage budget for camera debug captures in bytes.
    #[serde(default = "default_max_debug_storage_bytes")]
    pub max_debug_storage_bytes: u64,
    /// Optional allowlist of camera IDs permitted for MCP camera debugging (empty allows all).
    #[serde(default)]
    pub debug_camera_ids: Vec<String>,
    /// Optional allowlist of camera IDs permitted for MCP data management and deletions (empty allows all).
    #[serde(default)]
    pub data_camera_ids: Vec<String>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            enabled_at_unix_secs: None,
            long_enabled_warning_silenced: false,
            camera_debugging_warning_silenced_ids: None,
            data_management_warning_silenced_ids: None,
            destructive_data_writes_warning_silenced_ids: None,
            allow_writes: false,
            allow_camera_device_writes: false,
            allow_snapshots: false,
            allow_camera_debugging: false,
            allow_data_management: false,
            allow_destructive_data_writes: false,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            request_timeout_seconds: DEFAULT_REQUEST_TIMEOUT_SECONDS,
            max_snapshot_bytes: DEFAULT_MAX_SNAPSHOT_BYTES,
            max_snapshot_dimension: DEFAULT_MAX_SNAPSHOT_DIMENSION,
            snapshot_min_interval_seconds: DEFAULT_SNAPSHOT_MIN_INTERVAL_SECONDS,
            max_timeline_sample_frames: DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES,
            max_debug_capture_bytes: DEFAULT_MAX_DEBUG_CAPTURE_BYTES,
            max_debug_storage_bytes: DEFAULT_MAX_DEBUG_STORAGE_BYTES,
            debug_camera_ids: Vec::new(),
            data_camera_ids: Vec::new(),
        }
    }
}

impl McpConfig {
    /// Returns `true` when every field equals its default value.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        !self.enabled
            && self.enabled_at_unix_secs.is_none()
            && !self.long_enabled_warning_silenced
            && self.camera_debugging_warning_silenced_ids.is_none()
            && self.data_management_warning_silenced_ids.is_none()
            && self.destructive_data_writes_warning_silenced_ids.is_none()
            && !self.allow_writes
            && !self.allow_camera_device_writes
            && !self.allow_snapshots
            && !self.allow_camera_debugging
            && !self.allow_data_management
            && !self.allow_destructive_data_writes
            && self.max_concurrent_requests == DEFAULT_MAX_CONCURRENT_REQUESTS
            && self.max_response_bytes == DEFAULT_MAX_RESPONSE_BYTES
            && self.request_timeout_seconds == DEFAULT_REQUEST_TIMEOUT_SECONDS
            && self.max_snapshot_bytes == DEFAULT_MAX_SNAPSHOT_BYTES
            && self.max_snapshot_dimension == DEFAULT_MAX_SNAPSHOT_DIMENSION
            && self.snapshot_min_interval_seconds == DEFAULT_SNAPSHOT_MIN_INTERVAL_SECONDS
            && self.max_timeline_sample_frames == DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES
            && self.max_debug_capture_bytes == DEFAULT_MAX_DEBUG_CAPTURE_BYTES
            && self.max_debug_storage_bytes == DEFAULT_MAX_DEBUG_STORAGE_BYTES
            && self.debug_camera_ids.is_empty()
            && self.data_camera_ids.is_empty()
    }

    /// Returns `true` when `debug_camera_ids` permits `camera_id`.
    #[must_use]
    pub fn allows_debug_camera(&self, camera_id: &str) -> bool {
        self.debug_camera_ids.is_empty()
            || self
                .debug_camera_ids
                .iter()
                .any(|allowed| allowed == camera_id)
    }

    /// Returns `true` when `data_camera_ids` permits `camera_id`.
    #[must_use]
    pub fn allows_data_camera(&self, camera_id: &str) -> bool {
        self.data_camera_ids.is_empty()
            || self
                .data_camera_ids
                .iter()
                .any(|allowed| allowed == camera_id)
    }

    /// Returns elapsed seconds since the latest MCP enable, or `0` when disabled or untimed.
    #[must_use]
    pub const fn enabled_duration_secs(&self, now_unix_secs: u64) -> u64 {
        if !self.enabled {
            return 0;
        }
        match self.enabled_at_unix_secs {
            Some(since) => now_unix_secs.saturating_sub(since),
            None => 0,
        }
    }

    /// Returns `true` when MCP stays enabled for at least 7 days with an unsilenced warning.
    #[must_use]
    pub const fn long_enabled_warning_active(&self, now_unix_secs: u64) -> bool {
        self.enabled
            && !self.long_enabled_warning_silenced
            && self.enabled_duration_secs(now_unix_secs) >= MCP_LONG_ENABLED_WARNING_AFTER_SECS
    }

    /// Returns `true` when the current camera-debugging scope silences its warning.
    #[must_use]
    pub fn camera_debugging_warning_silenced(&self) -> bool {
        self.enabled
            && self.allow_camera_debugging
            && self
                .camera_debugging_warning_silenced_ids
                .as_ref()
                .is_some_and(|silenced| {
                    !Self::camera_scope_expanded(silenced, &self.debug_camera_ids)
                })
    }

    /// Returns `true` when the current data-management scope silences its warning.
    #[must_use]
    pub fn data_management_warning_silenced(&self) -> bool {
        self.enabled
            && self.allow_data_management
            && self
                .data_management_warning_silenced_ids
                .as_ref()
                .is_some_and(|silenced| {
                    !Self::camera_scope_expanded(silenced, &self.data_camera_ids)
                })
    }

    /// Returns `true` when the current destructive-data-writes scope silences its warning.
    #[must_use]
    pub fn destructive_data_writes_warning_silenced(&self) -> bool {
        self.enabled
            && self.allow_destructive_data_writes
            && self
                .destructive_data_writes_warning_silenced_ids
                .as_ref()
                .is_some_and(|silenced| {
                    !Self::camera_scope_expanded(silenced, &self.data_camera_ids)
                })
    }

    /// Returns `true` when enabled data-management or destructive flags have an unsilenced warning.
    #[must_use]
    pub fn data_access_warning_active(&self) -> bool {
        let data_unsilenced =
            self.enabled && self.allow_data_management && !self.data_management_warning_silenced();
        let destructive_unsilenced = self.enabled
            && self.allow_destructive_data_writes
            && !self.destructive_data_writes_warning_silenced();
        data_unsilenced || destructive_unsilenced
    }

    /// Returns `true` when `next` grants access to at least one camera not covered by `previous`.
    #[must_use]
    pub fn camera_scope_expanded(previous: &[String], next: &[String]) -> bool {
        debug_camera_scope_expanded(previous, next)
    }

    /// Transitions MCP access on or off while maintaining timestamp and warning-silence invariants.
    ///
    /// Disabling clears `enabled_at_unix_secs` and warning silence state so a future human
    /// re-enable starts a fresh 7-day clock.
    pub fn apply_enabled_transition(&mut self, enabled: bool, now_unix_secs: u64) {
        if enabled {
            if !self.enabled || self.enabled_at_unix_secs.is_none() {
                self.enabled_at_unix_secs =
                    Some(if now_unix_secs == 0 { 1 } else { now_unix_secs });
                self.clear_warning_silences();
            }
            self.enabled = true;
        } else {
            self.enabled = false;
            self.enabled_at_unix_secs = None;
            self.clear_warning_silences();
        }
    }

    fn clear_warning_silences(&mut self) {
        self.long_enabled_warning_silenced = false;
        self.camera_debugging_warning_silenced_ids = None;
        self.data_management_warning_silenced_ids = None;
        self.destructive_data_writes_warning_silenced_ids = None;
    }

    /// Silences active MCP health/UI warnings for the current enabled session and camera scopes.
    ///
    /// Returns `false` when MCP is disabled so callers cannot pre-silence a future enable.
    pub fn silence_long_enabled_warning(&mut self) -> bool {
        if !self.enabled {
            return false;
        }
        self.long_enabled_warning_silenced = true;
        if self.allow_camera_debugging {
            self.camera_debugging_warning_silenced_ids = Some(self.debug_camera_ids.clone());
        }
        if self.allow_data_management {
            self.data_management_warning_silenced_ids = Some(self.data_camera_ids.clone());
        }
        if self.allow_destructive_data_writes {
            self.destructive_data_writes_warning_silenced_ids = Some(self.data_camera_ids.clone());
        }
        true
    }

    /// Resets warning silences when debugging or data-access capabilities expand relative to `previous`.
    pub fn reset_warning_silence_on_debugging_expansion(&mut self, previous: &Self) {
        let debugging_enabled_now = !previous.allow_camera_debugging && self.allow_camera_debugging;
        let debug_scope_expanded =
            Self::camera_scope_expanded(&previous.debug_camera_ids, &self.debug_camera_ids);
        if !self.allow_camera_debugging || debugging_enabled_now || debug_scope_expanded {
            self.camera_debugging_warning_silenced_ids = None;
        }

        let data_enabled_now = !previous.allow_data_management && self.allow_data_management;
        let destructive_enabled_now =
            !previous.allow_destructive_data_writes && self.allow_destructive_data_writes;
        let data_scope_expanded =
            Self::camera_scope_expanded(&previous.data_camera_ids, &self.data_camera_ids);
        if !self.allow_data_management || data_enabled_now || data_scope_expanded {
            self.data_management_warning_silenced_ids = None;
        }
        if !self.allow_destructive_data_writes || destructive_enabled_now || data_scope_expanded {
            self.destructive_data_writes_warning_silenced_ids = None;
        }

        if debugging_enabled_now
            || debug_scope_expanded
            || data_enabled_now
            || destructive_enabled_now
            || ((self.allow_data_management || self.allow_destructive_data_writes)
                && data_scope_expanded)
        {
            self.long_enabled_warning_silenced = false;
        }
    }

    /// Applies updated raw camera debugging settings and resets warning silence if expanded.
    pub fn apply_camera_debugging_transition(
        &mut self,
        allow_camera_debugging: bool,
        debug_camera_ids: Vec<String>,
    ) {
        let previous = self.clone();
        self.allow_camera_debugging = allow_camera_debugging;
        self.debug_camera_ids = debug_camera_ids;
        self.reset_warning_silence_on_debugging_expansion(&previous);
    }

    /// Applies updated data-management and destructive-write settings, re-arming warnings on expansion.
    pub fn apply_data_access_transition(
        &mut self,
        allow_data_management: bool,
        allow_destructive_data_writes: bool,
        data_camera_ids: Option<Vec<String>>,
    ) {
        let previous = self.clone();
        self.allow_data_management = allow_data_management;
        self.allow_destructive_data_writes = allow_destructive_data_writes;
        if let Some(ids) = data_camera_ids {
            self.data_camera_ids = ids;
        }
        self.reset_warning_silence_on_debugging_expansion(&previous);
    }

    /// Validates all bounded numeric limits, timestamp invariants, and camera allowlist entries in `[mcp]`.
    ///
    /// # Errors
    ///
    /// Returns an error when any numeric limit, timestamp, or camera allowlist entry is invalid.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(enabled_at) = self.enabled_at_unix_secs {
            anyhow::ensure!(
                enabled_at > 0 && enabled_at <= i64::MAX as u64,
                "mcp.enabled_at_unix_secs must be between 1 and {} (got {enabled_at})",
                i64::MAX
            );
        }
        validate_usize_range(
            "mcp.max_concurrent_requests",
            self.max_concurrent_requests,
            MIN_MAX_CONCURRENT_REQUESTS,
            MAX_MAX_CONCURRENT_REQUESTS,
        )?;
        validate_usize_range(
            "mcp.max_response_bytes",
            self.max_response_bytes,
            MIN_MAX_RESPONSE_BYTES,
            MAX_MAX_RESPONSE_BYTES,
        )?;
        validate_u64_range(
            "mcp.request_timeout_seconds",
            self.request_timeout_seconds,
            MIN_REQUEST_TIMEOUT_SECONDS,
            MAX_REQUEST_TIMEOUT_SECONDS,
        )?;
        validate_usize_range(
            "mcp.max_snapshot_bytes",
            self.max_snapshot_bytes,
            MIN_MAX_SNAPSHOT_BYTES,
            MAX_MAX_SNAPSHOT_BYTES,
        )?;
        validate_u32_range(
            "mcp.max_snapshot_dimension",
            self.max_snapshot_dimension,
            MIN_MAX_SNAPSHOT_DIMENSION,
            MAX_MAX_SNAPSHOT_DIMENSION,
        )?;
        validate_u64_range(
            "mcp.snapshot_min_interval_seconds",
            self.snapshot_min_interval_seconds,
            MIN_SNAPSHOT_MIN_INTERVAL_SECONDS,
            MAX_SNAPSHOT_MIN_INTERVAL_SECONDS,
        )?;
        self.validate_data_and_debug_limits()
    }

    fn validate_data_and_debug_limits(&self) -> anyhow::Result<()> {
        validate_u32_range(
            "mcp.max_timeline_sample_frames",
            self.max_timeline_sample_frames,
            MIN_MAX_TIMELINE_SAMPLE_FRAMES,
            MAX_MAX_TIMELINE_SAMPLE_FRAMES,
        )?;
        validate_usize_range(
            "mcp.max_debug_capture_bytes",
            self.max_debug_capture_bytes,
            MIN_MAX_DEBUG_CAPTURE_BYTES,
            MAX_MAX_DEBUG_CAPTURE_BYTES,
        )?;
        validate_u64_range(
            "mcp.max_debug_storage_bytes",
            self.max_debug_storage_bytes,
            MIN_MAX_DEBUG_STORAGE_BYTES,
            MAX_MAX_DEBUG_STORAGE_BYTES,
        )?;
        validate_camera_id_list(
            "mcp.debug_camera_ids",
            &self.debug_camera_ids,
            MAX_DEBUG_CAMERA_IDS,
            MAX_DEBUG_CAMERA_ID_BYTES,
        )?;
        validate_camera_id_list(
            "mcp.data_camera_ids",
            &self.data_camera_ids,
            MAX_DATA_CAMERA_IDS,
            MAX_DATA_CAMERA_ID_BYTES,
        )?;
        if let Some(silenced_ids) = &self.camera_debugging_warning_silenced_ids {
            validate_camera_id_list(
                "mcp.camera_debugging_warning_silenced_ids",
                silenced_ids,
                MAX_DEBUG_CAMERA_IDS,
                MAX_DEBUG_CAMERA_ID_BYTES,
            )?;
        }
        if let Some(silenced_ids) = &self.data_management_warning_silenced_ids {
            validate_camera_id_list(
                "mcp.data_management_warning_silenced_ids",
                silenced_ids,
                MAX_DATA_CAMERA_IDS,
                MAX_DATA_CAMERA_ID_BYTES,
            )?;
        }
        if let Some(silenced_ids) = &self.destructive_data_writes_warning_silenced_ids {
            validate_camera_id_list(
                "mcp.destructive_data_writes_warning_silenced_ids",
                silenced_ids,
                MAX_DATA_CAMERA_IDS,
                MAX_DATA_CAMERA_ID_BYTES,
            )?;
        }
        Ok(())
    }
}

fn debug_camera_scope_expanded(previous: &[String], next: &[String]) -> bool {
    if previous.is_empty() {
        return false;
    }
    if next.is_empty() {
        return true;
    }
    next.iter()
        .any(|id| !previous.iter().any(|existing| existing == id))
}

fn validate_camera_id_list(
    field_name: &str,
    ids: &[String],
    max_entries: usize,
    max_bytes: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        ids.len() <= max_entries,
        "{field_name} must contain at most {max_entries} entries (got {})",
        ids.len()
    );
    for (index, id) in ids.iter().enumerate() {
        anyhow::ensure!(
            !id.is_empty()
                && id.len() <= max_bytes
                && id.trim() == id
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii() && !byte.is_ascii_control()),
            "{field_name}[{index}] must be a non-empty trimmed ASCII ID within {max_bytes} bytes"
        );
    }
    Ok(())
}

fn validate_usize_range(name: &str, value: usize, min: usize, max: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        (min..=max).contains(&value),
        "{name} must be between {min} and {max} (got {value})"
    );
    Ok(())
}

fn validate_u64_range(name: &str, value: u64, min: u64, max: u64) -> anyhow::Result<()> {
    anyhow::ensure!(
        (min..=max).contains(&value),
        "{name} must be between {min} and {max} (got {value})"
    );
    Ok(())
}

fn validate_u32_range(name: &str, value: u32, min: u32, max: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        (min..=max).contains(&value),
        "{name} must be between {min} and {max} (got {value})"
    );
    Ok(())
}

const fn default_max_concurrent_requests() -> usize {
    DEFAULT_MAX_CONCURRENT_REQUESTS
}

const fn default_max_response_bytes() -> usize {
    DEFAULT_MAX_RESPONSE_BYTES
}

const fn default_request_timeout_seconds() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_SECONDS
}

const fn default_max_snapshot_bytes() -> usize {
    DEFAULT_MAX_SNAPSHOT_BYTES
}

const fn default_max_snapshot_dimension() -> u32 {
    DEFAULT_MAX_SNAPSHOT_DIMENSION
}

const fn default_snapshot_min_interval_seconds() -> u64 {
    DEFAULT_SNAPSHOT_MIN_INTERVAL_SECONDS
}

const fn default_max_timeline_sample_frames() -> u32 {
    DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES
}

const fn default_max_debug_capture_bytes() -> usize {
    DEFAULT_MAX_DEBUG_CAPTURE_BYTES
}

const fn default_max_debug_storage_bytes() -> u64 {
    DEFAULT_MAX_DEBUG_STORAGE_BYTES
}

/// Errors produced when atomically persisting `[mcp]` lifecycle updates to `config.toml`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateError {
    RevisionConflict,
    InvalidTransition,
    Validation,
    Persistence,
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::RevisionConflict => "configuration revision conflicts",
            Self::InvalidTransition => "MCP access state transition is not permitted",
            Self::Validation => "MCP settings could not be validated",
            Self::Persistence => "MCP settings persistence failed",
        })
    }
}

impl std::error::Error for UpdateError {}

/// Atomically updates `[mcp]` in `config.toml`, preserving all unrelated sections and secrets.
///
/// When `expected_configuration_revision` is `Some`, enforces optimistic concurrency against the
/// current on-disk table revision.
///
/// # Errors
///
/// Returns [`UpdateError`] on revision conflict, invalid state transition, validation failure,
/// or atomic persistence failure.
pub fn update(
    path: &Path,
    expected_configuration_revision: Option<&str>,
    transform: impl FnOnce(&mut McpConfig) -> Result<(), UpdateError>,
) -> Result<(Config, String), UpdateError> {
    let text = std::fs::read_to_string(path).map_err(|_| UpdateError::Persistence)?;
    let mut root: toml::Table = toml::from_str(&text).map_err(|_| UpdateError::Validation)?;
    if let Some(expected) = expected_configuration_revision {
        let current_revision = table_revision(&root);
        if expected.is_empty() || current_revision != expected {
            return Err(UpdateError::RevisionConflict);
        }
    }
    let secrets = load_secrets(path).map_err(|_| UpdateError::Persistence)?;
    let current = validated_configuration_table_with_secrets(path, &root, &secrets)
        .map_err(|_| UpdateError::Validation)?;
    let previous_mcp = current.mcp.clone();
    let mut next_mcp = current.mcp;
    transform(&mut next_mcp)?;
    next_mcp.reset_warning_silence_on_debugging_expansion(&previous_mcp);
    next_mcp.validate().map_err(|_| UpdateError::Validation)?;
    if next_mcp.is_default() {
        root.remove("mcp");
    } else {
        let value = toml::Value::try_from(next_mcp).map_err(|_| UpdateError::Validation)?;
        root.insert("mcp".to_owned(), value);
    }
    let updated = validated_configuration_table_with_secrets(path, &root, &secrets)
        .map_err(|_| UpdateError::Validation)?;
    let next_revision = table_revision(&root);
    let serialized = toml::to_string_pretty(&root).map_err(|_| UpdateError::Validation)?;
    write_private_file_atomically(path, serialized.as_bytes())
        .map_err(|_| UpdateError::Persistence)?;
    Ok((updated, next_revision))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_disabled_and_valid() {
        let config = McpConfig::default();
        assert!(!config.enabled);
        assert!(!config.allow_writes);
        assert!(!config.allow_camera_device_writes);
        assert!(!config.allow_snapshots);
        assert!(!config.allow_camera_debugging);
        assert!(!config.allow_data_management);
        assert!(!config.allow_destructive_data_writes);
        assert_eq!(
            config.max_timeline_sample_frames,
            DEFAULT_MAX_TIMELINE_SAMPLE_FRAMES
        );
        assert_eq!(
            config.max_debug_capture_bytes,
            DEFAULT_MAX_DEBUG_CAPTURE_BYTES
        );
        assert_eq!(
            config.max_debug_storage_bytes,
            DEFAULT_MAX_DEBUG_STORAGE_BYTES
        );
        assert!(config.debug_camera_ids.is_empty());
        assert!(config.data_camera_ids.is_empty());
        assert!(config.is_default());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn validation_accepts_exact_lower_and_upper_bounds() {
        let valid_min = McpConfig {
            enabled: true,
            enabled_at_unix_secs: Some(1),
            long_enabled_warning_silenced: false,
            camera_debugging_warning_silenced_ids: None,
            data_management_warning_silenced_ids: None,
            destructive_data_writes_warning_silenced_ids: None,
            allow_writes: true,
            allow_camera_device_writes: true,
            allow_snapshots: true,
            allow_camera_debugging: true,
            allow_data_management: true,
            allow_destructive_data_writes: true,
            max_concurrent_requests: MIN_MAX_CONCURRENT_REQUESTS,
            max_response_bytes: MIN_MAX_RESPONSE_BYTES,
            request_timeout_seconds: MIN_REQUEST_TIMEOUT_SECONDS,
            max_snapshot_bytes: MIN_MAX_SNAPSHOT_BYTES,
            max_snapshot_dimension: MIN_MAX_SNAPSHOT_DIMENSION,
            snapshot_min_interval_seconds: MIN_SNAPSHOT_MIN_INTERVAL_SECONDS,
            max_timeline_sample_frames: MIN_MAX_TIMELINE_SAMPLE_FRAMES,
            max_debug_capture_bytes: MIN_MAX_DEBUG_CAPTURE_BYTES,
            max_debug_storage_bytes: MIN_MAX_DEBUG_STORAGE_BYTES,
            debug_camera_ids: vec!["192.0.2.10".to_owned()],
            data_camera_ids: vec!["192.0.2.10".to_owned()],
        };
        assert!(valid_min.validate().is_ok());
        assert!(!valid_min.is_default());

        let valid_max = McpConfig {
            enabled: true,
            enabled_at_unix_secs: Some(1_750_000_000),
            long_enabled_warning_silenced: true,
            camera_debugging_warning_silenced_ids: None,
            data_management_warning_silenced_ids: None,
            destructive_data_writes_warning_silenced_ids: None,
            allow_writes: false,
            allow_camera_device_writes: false,
            allow_snapshots: false,
            allow_camera_debugging: false,
            allow_data_management: false,
            allow_destructive_data_writes: false,
            max_concurrent_requests: MAX_MAX_CONCURRENT_REQUESTS,
            max_response_bytes: MAX_MAX_RESPONSE_BYTES,
            request_timeout_seconds: MAX_REQUEST_TIMEOUT_SECONDS,
            max_snapshot_bytes: MAX_MAX_SNAPSHOT_BYTES,
            max_snapshot_dimension: MAX_MAX_SNAPSHOT_DIMENSION,
            snapshot_min_interval_seconds: MAX_SNAPSHOT_MIN_INTERVAL_SECONDS,
            max_timeline_sample_frames: MAX_MAX_TIMELINE_SAMPLE_FRAMES,
            max_debug_capture_bytes: MAX_MAX_DEBUG_CAPTURE_BYTES,
            max_debug_storage_bytes: MAX_MAX_DEBUG_STORAGE_BYTES,
            debug_camera_ids: (0..MAX_DEBUG_CAMERA_IDS)
                .map(|index| format!("cam-{index}"))
                .collect(),
            data_camera_ids: (0..MAX_DATA_CAMERA_IDS)
                .map(|index| format!("cam-{index}"))
                .collect(),
        };
        assert!(valid_max.validate().is_ok());
    }

    #[test]
    fn validation_rejects_out_of_range_numeric_bounds() {
        let invalid_cases = [
            McpConfig {
                enabled_at_unix_secs: Some(0),
                ..McpConfig::default()
            },
            McpConfig {
                enabled_at_unix_secs: Some(u64::MAX),
                ..McpConfig::default()
            },
            McpConfig {
                max_concurrent_requests: 0,
                ..McpConfig::default()
            },
            McpConfig {
                max_concurrent_requests: MAX_MAX_CONCURRENT_REQUESTS + 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_response_bytes: MIN_MAX_RESPONSE_BYTES - 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_response_bytes: MAX_MAX_RESPONSE_BYTES + 1,
                ..McpConfig::default()
            },
            McpConfig {
                request_timeout_seconds: 0,
                ..McpConfig::default()
            },
            McpConfig {
                request_timeout_seconds: MAX_REQUEST_TIMEOUT_SECONDS + 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_snapshot_bytes: MIN_MAX_SNAPSHOT_BYTES - 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_snapshot_bytes: MAX_MAX_SNAPSHOT_BYTES + 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_snapshot_dimension: MIN_MAX_SNAPSHOT_DIMENSION - 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_snapshot_dimension: MAX_MAX_SNAPSHOT_DIMENSION + 1,
                ..McpConfig::default()
            },
            McpConfig {
                snapshot_min_interval_seconds: 0,
                ..McpConfig::default()
            },
            McpConfig {
                snapshot_min_interval_seconds: MAX_SNAPSHOT_MIN_INTERVAL_SECONDS + 1,
                ..McpConfig::default()
            },
        ];

        for invalid in invalid_cases {
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn validation_rejects_invalid_debug_bounds_and_camera_ids() {
        let invalid_cases = [
            McpConfig {
                max_debug_capture_bytes: MIN_MAX_DEBUG_CAPTURE_BYTES - 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_debug_capture_bytes: MAX_MAX_DEBUG_CAPTURE_BYTES + 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_debug_storage_bytes: MIN_MAX_DEBUG_STORAGE_BYTES - 1,
                ..McpConfig::default()
            },
            McpConfig {
                max_debug_storage_bytes: MAX_MAX_DEBUG_STORAGE_BYTES + 1,
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: vec![String::new()],
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: vec![" 192.0.2.10".to_owned()],
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: vec!["cam\n1".to_owned()],
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: vec!["cám".to_owned()],
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: vec!["x".repeat(MAX_DEBUG_CAMERA_ID_BYTES + 1)],
                ..McpConfig::default()
            },
            McpConfig {
                debug_camera_ids: (0..=MAX_DEBUG_CAMERA_IDS)
                    .map(|index| format!("cam-{index}"))
                    .collect(),
                ..McpConfig::default()
            },
        ];

        for invalid in invalid_cases {
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn toml_round_trip_omits_default_and_preserves_unrelated_sections() {
        let raw = r#"
host = "127.0.0.1"
port = 8081

[custom_section]
keep_me = "yes"

[mcp]
enabled = true
max_concurrent_requests = 8
allow_camera_debugging = true
debug_camera_ids = ["192.0.2.10"]
"#;
        let table: toml::Table = toml::from_str(raw).unwrap();
        let config = crate::config::config_from_table_for_test(&table).unwrap();
        assert!(config.mcp.enabled);
        assert!(config.mcp.allow_camera_debugging);
        assert_eq!(config.mcp.max_concurrent_requests, 8);
        assert_eq!(
            config.mcp.max_debug_capture_bytes,
            DEFAULT_MAX_DEBUG_CAPTURE_BYTES
        );
        assert_eq!(
            config.mcp.max_debug_storage_bytes,
            DEFAULT_MAX_DEBUG_STORAGE_BYTES
        );
        assert_eq!(config.mcp.debug_camera_ids, vec!["192.0.2.10"]);
        assert!(!config.mcp.allow_writes);

        let default_serialized = toml::to_string(&crate::config::Config::default()).unwrap();
        assert!(!default_serialized.contains("[mcp]"));
        let non_default_serialized = toml::to_string(&config).unwrap();
        assert!(non_default_serialized.contains("allow_camera_debugging = true"));
        assert!(non_default_serialized.contains("debug_camera_ids = [\"192.0.2.10\"]"));
    }

    #[test]
    fn allows_debug_camera_checks_empty_and_scoped_lists() {
        let mut config = McpConfig::default();
        assert!(config.allows_debug_camera("192.0.2.10"));
        config.debug_camera_ids = vec!["192.0.2.10".to_owned()];
        assert!(config.allows_debug_camera("192.0.2.10"));
        assert!(!config.allows_debug_camera("192.0.2.11"));
    }

    #[test]
    fn unknown_mcp_field_is_rejected() {
        let raw = r#"
[mcp]
enabled = true
unknown_flag = true
"#;
        let table: toml::Table = toml::from_str(raw).unwrap();
        assert!(crate::config::config_from_table_for_test(&table).is_err());
    }

    #[test]
    fn long_enabled_warning_threshold_silence_and_reenable_reset() {
        let mut cfg = McpConfig::default();
        let t0 = 1_750_000_000_u64;
        assert!(!cfg.silence_long_enabled_warning());

        cfg.apply_enabled_transition(true, t0);
        assert!(cfg.enabled);
        assert_eq!(cfg.enabled_at_unix_secs, Some(t0));
        assert!(!cfg.long_enabled_warning_silenced);
        assert!(!cfg.long_enabled_warning_active(t0 + MCP_LONG_ENABLED_WARNING_AFTER_SECS - 1));
        assert!(cfg.long_enabled_warning_active(t0 + MCP_LONG_ENABLED_WARNING_AFTER_SECS));

        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.long_enabled_warning_silenced);
        assert!(!cfg.long_enabled_warning_active(t0 + MCP_LONG_ENABLED_WARNING_AFTER_SECS + 10));

        // Disabling clears both timestamp and silence so a future re-enable gets a fresh 7-day clock.
        cfg.apply_enabled_transition(false, t0 + MCP_LONG_ENABLED_WARNING_AFTER_SECS + 20);
        assert!(!cfg.enabled);
        assert_eq!(cfg.enabled_at_unix_secs, None);
        assert!(!cfg.long_enabled_warning_silenced);

        let t1 = t0 + MCP_LONG_ENABLED_WARNING_AFTER_SECS + 100;
        cfg.apply_enabled_transition(true, t1);
        assert_eq!(cfg.enabled_at_unix_secs, Some(t1));
        assert!(!cfg.long_enabled_warning_silenced);
        assert!(!cfg.long_enabled_warning_active(t1 + 60));
        assert!(cfg.long_enabled_warning_active(t1 + MCP_LONG_ENABLED_WARNING_AFTER_SECS));
    }

    #[test]
    fn enabling_or_expanding_camera_debugging_resets_warning_silence() {
        let mut cfg = McpConfig {
            enabled: true,
            enabled_at_unix_secs: Some(1_750_000_000),
            allow_camera_debugging: false,
            debug_camera_ids: vec!["192.0.2.10".to_owned()],
            long_enabled_warning_silenced: true,
            ..McpConfig::default()
        };

        cfg.apply_camera_debugging_transition(true, vec!["192.0.2.10".to_owned()]);
        assert!(!cfg.long_enabled_warning_silenced);

        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.long_enabled_warning_silenced);

        // Narrowing or keeping the same allowlist keeps the dismissal.
        cfg.apply_camera_debugging_transition(true, vec!["192.0.2.10".to_owned()]);
        assert!(cfg.long_enabled_warning_silenced);

        // Adding another camera ID expands scope and clears dismissal.
        cfg.apply_camera_debugging_transition(
            true,
            vec!["192.0.2.10".to_owned(), "192.0.2.11".to_owned()],
        );
        assert!(!cfg.long_enabled_warning_silenced);

        assert!(cfg.silence_long_enabled_warning());
        // Narrowing from 2 to 1 keeps dismissal.
        cfg.apply_camera_debugging_transition(true, vec!["192.0.2.10".to_owned()]);
        assert!(cfg.long_enabled_warning_silenced);

        // Clearing debug_camera_ids expands scope to all cameras and clears dismissal.
        cfg.apply_camera_debugging_transition(true, Vec::new());
        assert!(!cfg.long_enabled_warning_silenced);

        // Narrowing from all cameras to a subset keeps dismissal.
        assert!(cfg.silence_long_enabled_warning());
        cfg.apply_camera_debugging_transition(true, vec!["192.0.2.10".to_owned()]);
        assert!(cfg.long_enabled_warning_silenced);
        assert!(cfg.camera_debugging_warning_silenced());
    }

    #[test]
    fn config_toml_restart_changes_rearm_camera_debugging_warning() {
        let mut cfg = McpConfig {
            enabled: true,
            enabled_at_unix_secs: Some(1_750_000_000),
            allow_camera_debugging: false,
            debug_camera_ids: vec!["192.0.2.10".to_owned()],
            ..McpConfig::default()
        };
        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.long_enabled_warning_silenced);
        assert_eq!(cfg.camera_debugging_warning_silenced_ids, None);

        // Editing allow_camera_debugging = true in config.toml across a restart leaves
        // long_enabled_warning_silenced = true, but must not silence camera debugging.
        let mut root_cfg = crate::config::Config {
            mcp: cfg.clone(),
            ..crate::config::Config::default()
        };
        let toml_text = toml::to_string_pretty(&root_cfg).unwrap();
        let mut table: toml::Table = toml::from_str(&toml_text).unwrap();
        table
            .get_mut("mcp")
            .and_then(toml::Value::as_table_mut)
            .unwrap()
            .insert(
                "allow_camera_debugging".to_owned(),
                toml::Value::Boolean(true),
            );
        let restarted = crate::config::config_from_table_for_test(&table).unwrap();
        assert!(restarted.mcp.long_enabled_warning_silenced);
        assert!(!restarted.mcp.camera_debugging_warning_silenced());

        // Silencing once camera debugging is enabled captures the acknowledged scope.
        cfg.allow_camera_debugging = true;
        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.camera_debugging_warning_silenced());
        root_cfg.mcp = cfg;
        let silenced_toml = toml::to_string_pretty(&root_cfg).unwrap();
        let mut table: toml::Table = toml::from_str(&silenced_toml).unwrap();
        let mcp_table = table
            .get_mut("mcp")
            .and_then(toml::Value::as_table_mut)
            .unwrap();
        mcp_table.insert(
            "debug_camera_ids".to_owned(),
            toml::Value::Array(vec![
                toml::Value::String("192.0.2.10".to_owned()),
                toml::Value::String("192.0.2.11".to_owned()),
            ]),
        );
        let expanded = crate::config::config_from_table_for_test(&table).unwrap();
        assert!(!expanded.mcp.camera_debugging_warning_silenced());

        // Expanding to all cameras (empty allowlist) also re-arms after restart.
        let mcp_table = table
            .get_mut("mcp")
            .and_then(toml::Value::as_table_mut)
            .unwrap();
        mcp_table.insert(
            "debug_camera_ids".to_owned(),
            toml::Value::Array(Vec::new()),
        );
        let expanded_all = crate::config::config_from_table_for_test(&table).unwrap();
        assert!(!expanded_all.mcp.camera_debugging_warning_silenced());
    }

    #[test]
    fn data_access_flags_scope_bounds_and_warning_rearming() {
        let mut cfg = McpConfig {
            enabled: true,
            enabled_at_unix_secs: Some(1_750_000_000),
            allow_data_management: true,
            allow_destructive_data_writes: false,
            data_camera_ids: vec!["192.0.2.10".to_owned()],
            max_timeline_sample_frames: 12,
            ..McpConfig::default()
        };
        assert!(cfg.validate().is_ok());
        assert!(cfg.allows_data_camera("192.0.2.10"));
        assert!(!cfg.allows_data_camera("192.0.2.11"));
        assert!(cfg.data_access_warning_active());

        // Silencing acknowledges current data-management scope only.
        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.data_management_warning_silenced());
        assert!(!cfg.data_access_warning_active());

        // Raising allow_destructive_data_writes re-arms the warning even with same cameras.
        cfg.apply_data_access_transition(true, true, None);
        assert!(cfg.data_access_warning_active());
        assert!(!cfg.long_enabled_warning_silenced);

        assert!(cfg.silence_long_enabled_warning());
        assert!(cfg.destructive_data_writes_warning_silenced());
        assert!(!cfg.data_access_warning_active());

        // Expanding data_camera_ids (including clearing to all cameras) re-arms warnings.
        cfg.apply_data_access_transition(true, true, Some(Vec::new()));
        assert!(cfg.data_access_warning_active());
        assert!(!cfg.data_management_warning_silenced());
        assert!(!cfg.destructive_data_writes_warning_silenced());

        // Disabling MCP clears all silence records.
        assert!(cfg.silence_long_enabled_warning());
        cfg.apply_enabled_transition(false, 1_750_000_100);
        assert!(cfg.data_management_warning_silenced_ids.is_none());
        assert!(cfg.destructive_data_writes_warning_silenced_ids.is_none());

        for invalid in [
            McpConfig {
                max_timeline_sample_frames: 0,
                ..McpConfig::default()
            },
            McpConfig {
                max_timeline_sample_frames: MAX_MAX_TIMELINE_SAMPLE_FRAMES + 1,
                ..McpConfig::default()
            },
            McpConfig {
                data_camera_ids: vec![" bad".to_owned()],
                ..McpConfig::default()
            },
        ] {
            assert!(invalid.validate().is_err());
        }
    }
}
