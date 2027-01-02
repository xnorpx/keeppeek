pub use crate::access::AccessKey;
pub mod cloud_notifications;
pub mod mcp;
pub(crate) mod metadata;
#[cfg(test)]
mod recorded_audio_tests;
pub mod remote_relay;
pub(crate) mod reporting;
pub mod secrets_store;
pub(crate) mod sharing;
mod storage_volumes;
pub mod usage_reporting;
use crate::{
    access,
    cameras::{
        CameraBackend, CameraConfig, CameraRecordingMode, CameraTransport, EventRecordingStream,
        default_event_recording_duration_secs,
    },
    event_forwarder::config::{EventForwarderConfig, MQTT_PASSWORD_SECRET, MqttForwarderConfig},
    homekit::config::HomeKitConfig,
};
use ipnet::IpNet;
pub use metadata::MetadataBinding;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    time::Duration,
};
use url::Url;

const DEFAULT_CONFIG_NAME: &str = "config.toml";
const DEFAULT_SECRETS_NAME: &str = "secrets.toml";
const CAMERA_PROFILE_IDENTITY: &str = "profile_identity";
const MANAGED_CAMERA_KEYS: &[&str] = &[
    "ip",
    "name",
    "display_name",
    "manufacturer",
    "onvif_port",
    "http_port",
    "main_rtsp_url",
    "sub_rtsp_url",
    "uid",
    "backend",
    "transport",
    "record_generic_motion_events",
    "recording_mode",
    "event_recording_duration_secs",
    "event_pre_recording_duration_secs",
    "event_recording_stream",
    "recorded_audio",
    "live_audio",
    "tapo",
];
const RUNTIME_PROFILE_IDENTITY_SCHEMA: &str = "identity_schema";
const RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION: i64 = 1;
const ACCESS_KEY_SECRET: &str = "KEEPPEEK_ACCESS_KEY";
pub(crate) const STORAGE_MIGRATION_SECTION: &str = "storage_migration";
const DEFAULT_SECRETS_TEMPLATE: &str = r#"# Keep this file private. KeepPeek creates it with owner-only permissions.
# It is a flat string-to-string map. Reference values from config.toml with
# {secret:KEY}; use {secret:KEY|url} for percent-encoded URL components.

# CAMERA_USERNAME = "admin"
# CAMERA_PASSWORD = "replace-me"
# FRONT_CAMERA_PASSWORD = "replace-me"
# KEEPPEEK_ACCESS_KEY = "replace-with-a-UUID"
# HOME_ASSISTANT_TOKEN = "replace-me"
"#;

/// Flat private values loaded from `secrets.toml` beside the application configuration.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Secrets(BTreeMap<String, String>);

impl Secrets {
    /// Creates a secrets container from a flat key-value map.
    #[must_use]
    pub const fn from_map(values: BTreeMap<String, String>) -> Self {
        Self(values)
    }

    /// Returns the sorted secret key names without exposing any values.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }

    /// Returns a stored secret value for `key` when present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub(crate) fn redaction_values(&self) -> Vec<String> {
        self.0
            .iter()
            .filter_map(|(key, value)| {
                environment_secret(key)
                    .ok()
                    .flatten()
                    .or_else(|| Some(value.clone()))
            })
            .filter(|value| !value.is_empty())
            .collect()
    }
}

/// Shared camera fields from `[camera_defaults]` in `config.toml`.
#[derive(Clone, Default, Deserialize)]
pub struct CameraCredentialDefaults {
    /// Default camera login username, which may contain a secret reference.
    #[serde(default)]
    pub username: String,
    /// Default camera login password, which may contain a secret reference.
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub backend: Option<CameraBackend>,
    #[serde(default)]
    pub transport: Option<CameraTransport>,
    #[serde(default)]
    pub record_generic_motion_events: Option<bool>,
    #[serde(default)]
    pub recording_mode: Option<CameraRecordingMode>,
    #[serde(default)]
    pub event_recording_duration_secs: Option<u64>,
    #[serde(default)]
    pub event_pre_recording_duration_secs: Option<u64>,
    #[serde(default)]
    pub event_recording_stream: Option<EventRecordingStream>,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    #[serde(default, skip_serializing_if = "ServerConfig::is_default")]
    pub server: ServerConfig,

    #[serde(default, skip_serializing_if = "WebRtcConfig::is_default")]
    pub webrtc: WebRtcConfig,

    #[serde(default)]
    pub access_key: AccessKey,

    #[serde(default)]
    pub access: AccessConfig,

    #[serde(default)]
    pub(crate) sharing: sharing::SharingConfig,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reporting: Option<reporting::Settings>,

    #[serde(default)]
    pub usage_reporting: usage_reporting::UsageReportingConfig,

    #[serde(default, skip_serializing_if = "is_default_cloud_notifications")]
    pub(crate) cloud_notifications: cloud_notifications::Settings,
    #[serde(default, skip_serializing_if = "is_default_remote_relay")]
    pub remote_relay: remote_relay::Settings,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) external_auth: Option<crate::access::external::Config>,

    #[serde(default)]
    pub direct_card: DirectCardConfig,

    #[serde(default, skip_serializing_if = "UpdatesConfig::is_empty")]
    pub updates: UpdatesConfig,

    #[serde(default, skip_serializing_if = "mcp::McpConfig::is_default")]
    pub mcp: mcp::McpConfig,

    #[serde(default, skip_serializing_if = "HomeKitConfig::is_default")]
    pub homekit: HomeKitConfig,

    #[serde(default)]
    pub storage: StorageToml,

    #[serde(default)]
    pub battery_wake: BatteryWakeConfig,

    #[serde(default)]
    pub logging: LoggingConfig,

    #[serde(default)]
    pub operational_events: OperationalEventsConfig,

    #[serde(default)]
    pub analytics: AnalyticsConfig,

    #[serde(default)]
    pub privacy: PrivacyConfig,

    #[serde(
        default,
        skip_serializing_if = "crate::profiles::ProfileRegistry::is_empty"
    )]
    pub(crate) runtime_profiles: crate::profiles::ProfileRegistry,

    #[serde(default)]
    pub(crate) event_forwarder: EventForwarderConfig,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) isapi_callbacks: Option<crate::isapi::callbacks::Config>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_ingest: Option<crate::camera_ingest::Config>,

    #[serde(skip)]
    pub(crate) source: toml::Table,

    #[serde(skip)]
    pub(crate) secrets_snapshot: Secrets,
}

/// Server-wide runtime configuration under `[server]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Optional IANA timezone overriding host timezone detection in health snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_timezone: Option<String>,
}

impl ServerConfig {
    /// Returns true when `[server]` carries only default values.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        self.site_timezone.is_none()
    }

    /// Validates `[server]` settings against repository bounds and IANA tzdata.
    ///
    /// # Errors
    /// Returns an error if `site_timezone` is empty, has leading or trailing whitespace,
    /// contains ASCII control bytes, exceeds 128 bytes, or is not a known IANA timezone.
    pub fn validate(&self) -> anyhow::Result<()> {
        let Some(raw) = self.site_timezone.as_deref() else {
            return Ok(());
        };
        if raw.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
            anyhow::bail!("server.site_timezone must not contain ASCII control characters");
        }
        if raw.len() > crate::health::MAX_TIMEZONE_NAME_BYTES {
            anyhow::bail!(
                "server.site_timezone must be at most {} bytes",
                crate::health::MAX_TIMEZONE_NAME_BYTES
            );
        }
        if raw.trim().is_empty() {
            anyhow::bail!("server.site_timezone must not be empty");
        }
        if raw.trim() != raw {
            anyhow::bail!("server.site_timezone must not have leading or trailing whitespace");
        }
        crate::storage::analytics::time::parse_timezone(raw)
            .map_err(|error| anyhow::anyhow!("invalid server.site_timezone: {error}"))?;
        Ok(())
    }
}

/// Default single UDP port multiplexed across all WebRTC sessions.
pub const DEFAULT_WEBRTC_UDP_PORT: u16 = 8081;

const fn default_webrtc_udp_port() -> u16 {
    DEFAULT_WEBRTC_UDP_PORT
}

/// Policy controlling automatic router UDP port mapping (`PCP -> NAT-PMP -> UPnP IGD`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WebRtcNatMappingMode {
    /// Enables automatic router port mapping when `[remote_relay].enabled` is true.
    #[default]
    Auto,
    /// Always attempts automatic router port mapping for `[webrtc].udp_port`.
    Enabled,
    /// Disables automatic router port mapping.
    Disabled,
}

/// WebRTC network transport configuration under `[webrtc]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WebRtcConfig {
    /// Single UDP port shared by all WebRTC sessions. `0` binds an OS-assigned ephemeral port.
    #[serde(default = "default_webrtc_udp_port")]
    pub udp_port: u16,
    /// Automatic router port mapping mode (`"auto"`, `"enabled"`, or `"disabled"`).
    #[serde(default)]
    pub nat_mapping: WebRtcNatMappingMode,
    /// Optional static public IPv4 address advertised with the bound UDP port for manual forwarding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_ip: Option<Ipv4Addr>,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            udp_port: DEFAULT_WEBRTC_UDP_PORT,
            nat_mapping: WebRtcNatMappingMode::Auto,
            public_ip: None,
        }
    }
}

impl WebRtcConfig {
    /// Returns true when `[webrtc]` carries only default values.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        self.udp_port == DEFAULT_WEBRTC_UDP_PORT
            && matches!(self.nat_mapping, WebRtcNatMappingMode::Auto)
            && self.public_ip.is_none()
    }

    /// Resolves effective runtime network settings for the shared WebRTC UDP transport.
    #[must_use]
    pub const fn network_config(
        &self,
        remote_relay_enabled: bool,
    ) -> crate::webrtc::WebRtcNetworkConfig {
        let nat_mapping = match self.nat_mapping {
            WebRtcNatMappingMode::Auto => remote_relay_enabled,
            WebRtcNatMappingMode::Enabled => true,
            WebRtcNatMappingMode::Disabled => false,
        };
        crate::webrtc::WebRtcNetworkConfig {
            udp_port: self.udp_port,
            nat_mapping,
            public_ip: self.public_ip,
        }
    }

    /// Validates `[webrtc]` settings.
    ///
    /// # Errors
    /// Returns an error if `public_ip` is not a public routable IPv4 address.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(ip) = self.public_ip {
            let o = ip.octets();
            let is_cgnat = o[0] == 100 && (o[1] & 0xC0) == 64;
            let is_benchmark = o[0] == 198 && (o[1] & 0xFE) == 18;
            let invalid = ip.is_unspecified()
                || ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || is_cgnat
                || is_benchmark
                || o[0] >= 240;
            anyhow::ensure!(
                !invalid,
                "webrtc.public_ip must be a public routable IPv4 address"
            );
        }
        Ok(())
    }
}

/// Site defaults and derived-storage bounds for activity analytics (`[analytics]`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AnalyticsConfig {
    #[serde(default = "default_analytics_enabled")]
    pub enabled: bool,
    #[serde(default = "default_analytics_timezone")]
    pub timezone: String,
    #[serde(default)]
    pub week_start: crate::storage::analytics::WeekStart,
    #[serde(default = "default_analytics_max_rollup_rows")]
    pub max_rollup_rows: u64,
}

impl AnalyticsConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        crate::storage::analytics::time::parse_timezone(&self.timezone)?;
        let min = crate::storage::analytics::MIN_MAX_ROLLUP_ROWS;
        let max = crate::storage::analytics::MAX_CONFIGURABLE_ROLLUP_ROWS;
        anyhow::ensure!(
            (min..=max).contains(&self.max_rollup_rows),
            "analytics.max_rollup_rows must be between {min} and {max}"
        );
        Ok(())
    }
}

impl Default for AnalyticsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timezone: default_analytics_timezone(),
            week_start: crate::storage::analytics::WeekStart::Monday,
            max_rollup_rows: default_analytics_max_rollup_rows(),
        }
    }
}

const fn default_analytics_enabled() -> bool {
    true
}

fn default_analytics_timezone() -> String {
    "UTC".to_owned()
}

const fn default_analytics_max_rollup_rows() -> u64 {
    crate::storage::analytics::DEFAULT_MAX_ROLLUP_ROWS
}

/// Server-enforced recurring privacy policies keyed by camera identity.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct PrivacyConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<crate::privacy::PrivacySchedule>,
    #[serde(default)]
    pub cameras: BTreeMap<String, crate::privacy::PrivacySchedule>,
}

impl PrivacyConfig {
    pub(crate) fn schedule_for(
        &self,
        camera_id: &str,
        camera_ip: &str,
    ) -> Option<&crate::privacy::PrivacySchedule> {
        self.cameras
            .get(camera_id)
            .or_else(|| self.cameras.get(camera_ip))
            .or(self.default.as_ref())
    }

    fn validate(&self) -> anyhow::Result<()> {
        if self.cameras.len() > 127 {
            anyhow::bail!("privacy configuration cannot contain more than 127 cameras");
        }
        if let Some(default) = &self.default {
            default.validate()?;
        }
        for (camera_id, schedule) in &self.cameras {
            if camera_id.trim().is_empty() || camera_id.len() > 256 {
                anyhow::bail!("privacy camera keys must contain 1 to 256 bytes");
            }
            schedule.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OperationalEventsConfig {
    #[serde(default = "default_operational_warning_hold_down_secs")]
    pub warning_hold_down_secs: u64,
    #[serde(default = "default_operational_outage_hold_down_secs")]
    pub outage_hold_down_secs: u64,
    #[serde(default = "default_operational_recovery_debounce_secs")]
    pub recovery_debounce_secs: u64,
    #[serde(default)]
    pub record_short_flaps: bool,
    #[serde(default)]
    pub cameras: BTreeMap<String, OperationalEventOverride>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct OperationalEventOverride {
    pub warning_hold_down_secs: Option<u64>,
    pub outage_hold_down_secs: Option<u64>,
    pub recovery_debounce_secs: Option<u64>,
    pub record_short_flaps: Option<bool>,
}

impl OperationalEventsConfig {
    pub(crate) fn policy_for(
        &self,
        camera_id: &str,
        camera_ip: &str,
    ) -> crate::operational_events::OperationalEventPolicy {
        let configured = self
            .cameras
            .get(camera_id)
            .or_else(|| self.cameras.get(camera_ip));
        crate::operational_events::OperationalEventPolicy {
            warning_hold_down: Duration::from_secs(
                configured
                    .and_then(|value| value.warning_hold_down_secs)
                    .unwrap_or(self.warning_hold_down_secs),
            ),
            outage_hold_down: Duration::from_secs(
                configured
                    .and_then(|value| value.outage_hold_down_secs)
                    .unwrap_or(self.outage_hold_down_secs),
            ),
            recovery_debounce: Duration::from_secs(
                configured
                    .and_then(|value| value.recovery_debounce_secs)
                    .unwrap_or(self.recovery_debounce_secs),
            ),
            record_short_flaps: configured
                .and_then(|value| value.record_short_flaps)
                .unwrap_or(self.record_short_flaps),
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        validate_operational_policy(
            self.warning_hold_down_secs,
            self.outage_hold_down_secs,
            self.recovery_debounce_secs,
            "global operational event",
        )?;
        for (camera, configured) in &self.cameras {
            if camera.trim().is_empty() || camera.len() > 256 {
                anyhow::bail!("operational event camera keys must contain 1 to 256 bytes");
            }
            validate_operational_policy(
                configured
                    .warning_hold_down_secs
                    .unwrap_or(self.warning_hold_down_secs),
                configured
                    .outage_hold_down_secs
                    .unwrap_or(self.outage_hold_down_secs),
                configured
                    .recovery_debounce_secs
                    .unwrap_or(self.recovery_debounce_secs),
                &format!("operational event camera '{camera}'"),
            )?;
        }
        Ok(())
    }
}

impl Default for OperationalEventsConfig {
    fn default() -> Self {
        Self {
            warning_hold_down_secs: default_operational_warning_hold_down_secs(),
            outage_hold_down_secs: default_operational_outage_hold_down_secs(),
            recovery_debounce_secs: default_operational_recovery_debounce_secs(),
            record_short_flaps: false,
            cameras: BTreeMap::new(),
        }
    }
}

fn validate_operational_policy(
    warning_hold_down_secs: u64,
    outage_hold_down_secs: u64,
    recovery_debounce_secs: u64,
    scope: &str,
) -> anyhow::Result<()> {
    const MAX_DURATION_SECS: u64 = 24 * 60 * 60;
    if warning_hold_down_secs > outage_hold_down_secs {
        anyhow::bail!("{scope} warning hold-down cannot exceed its outage hold-down");
    }
    if outage_hold_down_secs > MAX_DURATION_SECS || recovery_debounce_secs > MAX_DURATION_SECS {
        anyhow::bail!("{scope} debounce durations cannot exceed 86400 seconds");
    }
    Ok(())
}

const fn default_operational_warning_hold_down_secs() -> u64 {
    15
}

const fn default_operational_outage_hold_down_secs() -> u64 {
    60
}

const fn default_operational_recovery_debounce_secs() -> u64 {
    10
}

impl Config {
    /// Returns a raw secret reference for a string field, or its resolved value.
    pub fn reference_or_value(&self, path: &[&str], resolved: &str) -> String {
        let mut value = path.first().and_then(|segment| self.source.get(*segment));
        for segment in path.iter().skip(1) {
            value = value
                .and_then(toml::Value::as_table)
                .and_then(|table| table.get(*segment));
        }
        value
            .and_then(toml::Value::as_str)
            .filter(|value| contains_secret_reference(value))
            .unwrap_or(resolved)
            .to_owned()
    }

    /// Resolves profile identities from the same secrets snapshot as this configuration.
    pub(crate) fn camera_profile_identities(&self) -> anyhow::Result<BTreeMap<IpAddr, String>> {
        camera_profile_identities_from_table(&self.source, &self.secrets_snapshot)
    }

    /// Resolves camera definitions from the same secrets snapshot as profile identities.
    pub(crate) fn camera_configurations(
        &self,
    ) -> anyhow::Result<HashMap<String, Vec<CameraConfig>>> {
        cameras_from_table(&self.source, &self.secrets_snapshot)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AccessConfig {
    #[serde(default = "access::default_local_networks")]
    pub local_networks: Vec<IpNet>,
    #[serde(default)]
    pub trusted_proxies: Vec<IpNet>,
    #[serde(default = "default_require_secure_remote")]
    pub require_secure_remote: bool,
    #[serde(default = "default_failed_authentication_limit")]
    pub failed_authentication_limit: u32,
    #[serde(default = "default_failed_authentication_window_secs")]
    pub failed_authentication_window_secs: u64,
    #[serde(default = "default_session_idle_timeout_secs")]
    pub session_idle_timeout_secs: u64,
    #[serde(default = "default_session_absolute_timeout_secs")]
    pub session_absolute_timeout_secs: u64,
    #[serde(default = "default_max_sessions_per_principal")]
    pub max_sessions_per_principal: u32,
    #[serde(default = "default_max_sessions_per_address")]
    pub max_sessions_per_address: u32,
}

impl AccessConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.local_networks.len() > 64 || self.trusted_proxies.len() > 64 {
            anyhow::bail!("access network lists may contain at most 64 CIDRs each");
        }
        if self.failed_authentication_limit == 0 || self.failed_authentication_window_secs == 0 {
            anyhow::bail!("failed authentication rate limits must be nonzero");
        }
        if self.session_idle_timeout_secs == 0 || self.session_absolute_timeout_secs == 0 {
            anyhow::bail!("access session timeouts must be nonzero");
        }
        if self.session_idle_timeout_secs > self.session_absolute_timeout_secs {
            anyhow::bail!("access session idle timeout cannot exceed its absolute timeout");
        }
        if self.max_sessions_per_principal == 0 || self.max_sessions_per_address == 0 {
            anyhow::bail!("access session limits must be nonzero");
        }
        Ok(())
    }
}

impl Default for AccessConfig {
    fn default() -> Self {
        Self {
            local_networks: access::default_local_networks(),
            trusted_proxies: Vec::new(),
            require_secure_remote: default_require_secure_remote(),
            failed_authentication_limit: default_failed_authentication_limit(),
            failed_authentication_window_secs: default_failed_authentication_window_secs(),
            session_idle_timeout_secs: default_session_idle_timeout_secs(),
            session_absolute_timeout_secs: default_session_absolute_timeout_secs(),
            max_sessions_per_principal: default_max_sessions_per_principal(),
            max_sessions_per_address: default_max_sessions_per_address(),
        }
    }
}

const fn default_require_secure_remote() -> bool {
    true
}

const fn default_failed_authentication_limit() -> u32 {
    5
}

const fn default_failed_authentication_window_secs() -> u64 {
    60
}

const fn default_session_idle_timeout_secs() -> u64 {
    30 * 60
}

const fn default_session_absolute_timeout_secs() -> u64 {
    24 * 60 * 60
}

const fn default_max_sessions_per_principal() -> u32 {
    64
}

const fn default_max_sessions_per_address() -> u32 {
    128
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct DirectCardConfig {
    #[serde(default)]
    pub allowed_origins: Vec<String>,
}

impl DirectCardConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        let mut unique = HashSet::with_capacity(self.allowed_origins.len());
        for origin in &self.allowed_origins {
            validate_canonical_http_origin(origin, "direct card origin")?;
            if !unique.insert(origin) {
                anyhow::bail!("direct card origin appears more than once: {origin}");
            }
        }
        Ok(())
    }
}

/// Host-operator supervisor update channel under `[updates]`.
///
/// The `local` development channel is intentionally excluded from `config.toml`
/// and requires an explicit supervisor CLI flag (`--allow-local`).
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdatesChannel {
    /// Stable SemVer release builds on the current major line.
    Release,
    /// Rolling `main` branch builds published under the `master` prerelease tag.
    Main,
}

/// Host-operator supervisor update mode under `[updates]`.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdatesMode {
    /// Disable background checks and downloads; only explicit operator actions run.
    Manual,
    /// Check and notify operators without applying updates automatically.
    #[default]
    Notify,
    /// Automatically stage and apply compatible updates when scheduled polling is enabled.
    Auto,
}

impl UpdatesMode {
    const fn is_default(self) -> bool {
        matches!(self, Self::Notify)
    }
}

/// Reserved host-operator supervisor update policy under `[updates]`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpdatesConfig {
    /// Configured remote update channel (`"release"` or `"main"`). Never accepts `"local"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<UpdatesChannel>,
    /// Update mode (`"manual"`, `"notify"` default, or `"auto"`).
    #[serde(default, skip_serializing_if = "UpdatesMode::is_default_ref")]
    pub mode: UpdatesMode,
}

impl UpdatesMode {
    const fn is_default_ref(&self) -> bool {
        self.is_default()
    }
}

impl UpdatesConfig {
    /// Returns true when `[updates]` carries only unset/default values.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.channel.is_none() && self.mode.is_default()
    }
}

fn validate_canonical_http_origin(raw: &str, label: &str) -> anyhow::Result<()> {
    if raw.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        anyhow::bail!("{label} must not contain ASCII control characters");
    }
    let url = Url::parse(raw).map_err(|error| anyhow::anyhow!("invalid {label}: {error}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        anyhow::bail!("{label} must contain only an HTTP(S) scheme and authority");
    }
    if url.port() == Some(0) {
        anyhow::bail!("{label} port must be between 1 and 65535");
    }
    let canonical = url.origin().ascii_serialization();
    if canonical == "null" || canonical != raw {
        anyhow::bail!("{label} must use its canonical exact origin: {canonical}");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceLogDestination {
    EventLog,
    #[default]
    File,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct LoggingConfig {
    #[serde(default)]
    pub service: ServiceLogDestination,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BatteryWakeConfig {
    #[serde(default)]
    pub enabled: bool,

    #[serde(default)]
    pub bind: Option<Ipv4Addr>,

    #[serde(default = "default_battery_wake_middleman_port")]
    pub middleman_port: u16,

    #[serde(default = "default_battery_wake_register_port")]
    pub register_port: u16,

    #[serde(default = "default_battery_wake_heartbeat_secs")]
    pub heartbeat_secs: u64,

    #[serde(default = "default_battery_wake_stale_after_secs")]
    pub stale_after_secs: u64,
}

impl BatteryWakeConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.middleman_port == 0 || self.register_port == 0 {
            anyhow::bail!("battery wake ports must be non-zero");
        }
        if self.middleman_port == self.register_port {
            anyhow::bail!("battery wake middleman and register ports must differ");
        }
        if self.heartbeat_secs == 0 {
            anyhow::bail!("battery wake heartbeat interval must be non-zero");
        }
        if self.stale_after_secs < self.heartbeat_secs {
            anyhow::bail!("battery wake stale timeout must cover one heartbeat interval");
        }
        Ok(())
    }
}

impl Default for BatteryWakeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: None,
            middleman_port: default_battery_wake_middleman_port(),
            register_port: default_battery_wake_register_port(),
            heartbeat_secs: default_battery_wake_heartbeat_secs(),
            stale_after_secs: default_battery_wake_stale_after_secs(),
        }
    }
}

const fn default_battery_wake_middleman_port() -> u16 {
    9_999
}

const fn default_battery_wake_register_port() -> u16 {
    58_200
}

const fn default_battery_wake_heartbeat_secs() -> u64 {
    20
}

const fn default_battery_wake_stale_after_secs() -> u64 {
    80
}

/// Built-in buffering and disk-write tradeoff presets for `[storage].profile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StorageProfile {
    /// Minimizes RAM by writing each completed GOP directly to disk.
    LowMemory,
    /// Balances RAM usage, batched disk writes, and crash-loss exposure.
    Balanced,
    /// Minimizes disk write frequency and Turso catalog commits by batching in RAM.
    LowDiskWrites,
    /// Minimizes crash-loss exposure with direct GOP writes and full pre-roll budgets.
    HighDurability,
    /// Uses operator-supplied writer settings with `balanced` fallbacks for omitted fields.
    Custom,
}

/// Default buffering and writer values defined by one [`StorageProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageProfileSettings {
    pub short_term_secs: u64,
    pub medium_term_secs: u64,
    pub flush_interval_secs: u64,
    pub write_buffer_bytes: usize,
    pub short_term_max_bytes: u64,
    pub pre_recording_stream_max_bytes: u64,
    pub pre_recording_global_max_bytes: u64,
}

impl StorageProfile {
    /// Built-in named presets in presentation order (excluding [`Self::Custom`]).
    pub const PRESETS: [Self; 4] = [
        Self::LowMemory,
        Self::Balanced,
        Self::LowDiskWrites,
        Self::HighDurability,
    ];

    /// All storage profile values accepted in `config.toml`.
    pub const ALL: [Self; 5] = [
        Self::LowMemory,
        Self::Balanced,
        Self::LowDiskWrites,
        Self::HighDurability,
        Self::Custom,
    ];

    /// Returns the canonical TOML identifier for this profile.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LowMemory => "low-memory",
            Self::Balanced => "balanced",
            Self::LowDiskWrites => "low-disk-writes",
            Self::HighDurability => "high-durability",
            Self::Custom => "custom",
        }
    }

    /// Returns the buffering and writer defaults for this profile.
    #[must_use]
    pub const fn settings(self) -> StorageProfileSettings {
        match self {
            Self::LowMemory => StorageProfileSettings {
                short_term_secs: 0,
                medium_term_secs: 900,
                flush_interval_secs: 0,
                write_buffer_bytes: 64 * 1024,
                short_term_max_bytes: 0,
                pre_recording_stream_max_bytes: 16 * 1024 * 1024,
                pre_recording_global_max_bytes: 64 * 1024 * 1024,
            },
            Self::Balanced | Self::Custom => StorageProfileSettings {
                short_term_secs: default_short_term_secs(),
                medium_term_secs: default_medium_term_secs(),
                flush_interval_secs: default_flush_interval_secs(),
                write_buffer_bytes: default_write_buffer_bytes(),
                short_term_max_bytes: default_short_term_max_bytes(),
                pre_recording_stream_max_bytes: default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes: default_pre_recording_global_max_bytes(),
            },
            Self::LowDiskWrites => StorageProfileSettings {
                short_term_secs: 300,
                medium_term_secs: 3_600,
                flush_interval_secs: 180,
                write_buffer_bytes: 1024 * 1024,
                short_term_max_bytes: 1024 * 1024 * 1024,
                pre_recording_stream_max_bytes: default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes: default_pre_recording_global_max_bytes(),
            },
            Self::HighDurability => StorageProfileSettings {
                short_term_secs: 0,
                medium_term_secs: 600,
                flush_interval_secs: 0,
                write_buffer_bytes: 256 * 1024,
                short_term_max_bytes: 0,
                pre_recording_stream_max_bytes: default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes: default_pre_recording_global_max_bytes(),
            },
        }
    }

    /// Matches the runtime-configurable writer fields against a built-in preset.
    #[must_use]
    pub fn match_runtime_settings(
        short_term_secs: u64,
        medium_term_secs: u64,
        flush_interval_secs: u64,
        write_buffer_bytes: usize,
        pre_recording_stream_max_bytes: u64,
        pre_recording_global_max_bytes: u64,
    ) -> Option<Self> {
        Self::PRESETS.into_iter().find(|profile| {
            let preset = profile.settings();
            preset.short_term_secs == short_term_secs
                && preset.medium_term_secs == medium_term_secs
                && preset.flush_interval_secs == flush_interval_secs
                && preset.write_buffer_bytes == write_buffer_bytes
                && preset.pre_recording_stream_max_bytes == pre_recording_stream_max_bytes
                && preset.pre_recording_global_max_bytes == pre_recording_global_max_bytes
        })
    }
}

impl std::fmt::Display for StorageProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Deserialize)]
struct StorageTomlRaw {
    #[serde(default)]
    profile: Option<StorageProfile>,
    #[serde(default)]
    archive: Option<crate::storage::archive::settings::Settings>,
    #[serde(default)]
    retention: Option<crate::storage::retention::settings::Settings>,
    #[serde(default)]
    metadata: Option<MetadataBinding>,
    #[serde(default)]
    named_volumes: Option<crate::storage::volumes::VolumeConfiguration>,
    #[serde(default)]
    medium_term_path: Option<String>,
    #[serde(default)]
    long_term_path: Option<String>,
    #[serde(default)]
    recording_catalog_path: Option<String>,
    #[serde(default)]
    event_thumbnail_path: Option<String>,
    #[serde(default = "default_event_thumbnail_max_mb")]
    event_thumbnail_max_mb: u64,
    #[serde(default)]
    short_term_secs: Option<u64>,
    #[serde(default)]
    medium_term_secs: Option<u64>,
    #[serde(default)]
    flush_interval_secs: Option<u64>,
    #[serde(default)]
    write_buffer_bytes: Option<usize>,
    #[serde(default)]
    short_term_max_bytes: Option<u64>,
    #[serde(default = "default_long_term_max_gb")]
    long_term_max_gb: u64,
    #[serde(default = "default_minimum_free_gb")]
    minimum_free_gb: u64,
    #[serde(default)]
    maximum_used_percent: Option<u8>,
    #[serde(default = "default_warning_free_gb")]
    warning_free_gb: u64,
    #[serde(default = "default_critical_free_gb")]
    critical_free_gb: u64,
    #[serde(default = "default_cleanup_hysteresis_gb")]
    cleanup_hysteresis_gb: u64,
    #[serde(default)]
    pre_recording_stream_max_bytes: Option<u64>,
    #[serde(default)]
    pre_recording_global_max_bytes: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(from = "StorageTomlRaw")]
pub struct StorageToml {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<StorageProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<crate::storage::archive::settings::Settings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<crate::storage::retention::settings::Settings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<MetadataBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named_volumes: Option<crate::storage::volumes::VolumeConfiguration>,
    #[serde(default)]
    pub medium_term_path: Option<String>,

    #[serde(default)]
    pub long_term_path: Option<String>,

    #[serde(default)]
    pub recording_catalog_path: Option<String>,

    #[serde(default)]
    pub event_thumbnail_path: Option<String>,

    #[serde(default = "default_event_thumbnail_max_mb")]
    pub event_thumbnail_max_mb: u64,

    #[serde(default = "default_short_term_secs")]
    pub short_term_secs: u64,

    #[serde(default = "default_medium_term_secs")]
    pub medium_term_secs: u64,

    #[serde(default = "default_flush_interval_secs")]
    pub flush_interval_secs: u64,

    #[serde(default = "default_write_buffer_bytes")]
    pub write_buffer_bytes: usize,

    #[serde(default = "default_short_term_max_bytes")]
    pub short_term_max_bytes: u64,

    #[serde(default = "default_long_term_max_gb")]
    pub long_term_max_gb: u64,

    #[serde(default = "default_minimum_free_gb")]
    pub minimum_free_gb: u64,

    #[serde(default)]
    pub maximum_used_percent: Option<u8>,

    #[serde(default = "default_warning_free_gb")]
    pub warning_free_gb: u64,

    #[serde(default = "default_critical_free_gb")]
    pub critical_free_gb: u64,

    #[serde(default = "default_cleanup_hysteresis_gb")]
    pub cleanup_hysteresis_gb: u64,
    #[serde(default = "default_pre_recording_stream_max_bytes")]
    pub pre_recording_stream_max_bytes: u64,
    #[serde(default = "default_pre_recording_global_max_bytes")]
    pub pre_recording_global_max_bytes: u64,
}

impl From<StorageTomlRaw> for StorageToml {
    fn from(raw: StorageTomlRaw) -> Self {
        let base = raw.profile.unwrap_or(StorageProfile::Balanced).settings();
        Self {
            profile: raw.profile,
            archive: raw.archive,
            retention: raw.retention,
            metadata: raw.metadata,
            named_volumes: raw.named_volumes,
            medium_term_path: raw.medium_term_path,
            long_term_path: raw.long_term_path,
            recording_catalog_path: raw.recording_catalog_path,
            event_thumbnail_path: raw.event_thumbnail_path,
            event_thumbnail_max_mb: raw.event_thumbnail_max_mb,
            short_term_secs: raw.short_term_secs.unwrap_or(base.short_term_secs),
            medium_term_secs: raw.medium_term_secs.unwrap_or(base.medium_term_secs),
            flush_interval_secs: raw.flush_interval_secs.unwrap_or(base.flush_interval_secs),
            write_buffer_bytes: raw.write_buffer_bytes.unwrap_or(base.write_buffer_bytes),
            short_term_max_bytes: raw
                .short_term_max_bytes
                .unwrap_or(base.short_term_max_bytes),
            long_term_max_gb: raw.long_term_max_gb,
            minimum_free_gb: raw.minimum_free_gb,
            maximum_used_percent: raw.maximum_used_percent,
            warning_free_gb: raw.warning_free_gb,
            critical_free_gb: raw.critical_free_gb,
            cleanup_hysteresis_gb: raw.cleanup_hysteresis_gb,
            pre_recording_stream_max_bytes: raw
                .pre_recording_stream_max_bytes
                .unwrap_or(base.pre_recording_stream_max_bytes),
            pre_recording_global_max_bytes: raw
                .pre_recording_global_max_bytes
                .unwrap_or(base.pre_recording_global_max_bytes),
        }
    }
}

pub const fn default_short_term_max_bytes() -> u64 {
    256 * 1024 * 1024
}

pub const fn default_pre_recording_stream_max_bytes() -> u64 {
    64 * 1024 * 1024
}
pub const fn default_pre_recording_global_max_bytes() -> u64 {
    256 * 1024 * 1024
}

impl StorageToml {
    fn validate_memory_budgets(&self) -> anyhow::Result<()> {
        if self.pre_recording_stream_max_bytes == 0
            || self.pre_recording_global_max_bytes == 0
            || self.pre_recording_stream_max_bytes > self.pre_recording_global_max_bytes
        {
            anyhow::bail!(
                "pre-recording budgets must be nonzero and the stream budget must not exceed the global budget"
            );
        }
        i64::try_from(self.pre_recording_global_max_bytes).map_err(|_| {
            anyhow::anyhow!("pre-recording budget exceeds the configuration integer limit")
        })?;
        usize::try_from(self.pre_recording_global_max_bytes)
            .map_err(|_| anyhow::anyhow!("pre-recording budget exceeds this platform limit"))?;
        i64::try_from(self.short_term_max_bytes).map_err(|_| {
            anyhow::anyhow!("short-term memory budget exceeds the configuration integer limit")
        })?;
        usize::try_from(self.short_term_max_bytes)
            .map_err(|_| anyhow::anyhow!("short-term memory budget exceeds this platform limit"))?;
        Ok(())
    }

    pub(crate) fn validate_safety_thresholds(&self) -> anyhow::Result<()> {
        self.validate_memory_budgets()?;
        if self
            .maximum_used_percent
            .is_some_and(|percent| !(1..=99).contains(&percent))
        {
            anyhow::bail!("maximum filesystem usage must be between 1 and 99 percent");
        }
        let critical_free_gb = self.critical_free_gb.max(self.minimum_free_gb);
        let warning_free_gb = if self.warning_free_gb == 0 && critical_free_gb > 0 {
            critical_free_gb.saturating_add(self.cleanup_hysteresis_gb)
        } else {
            self.warning_free_gb
        };
        if warning_free_gb < critical_free_gb {
            anyhow::bail!(
                "warning free space must be greater than or equal to critical free space"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageMigration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub medium_term: Option<StoragePathMigration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_term: Option<StoragePathMigration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_catalog: Option<StoragePathMigration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_thumbnails: Option<StoragePathMigration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_catalog_after_move: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePathMigration {
    pub from: PathBuf,
    pub to: PathBuf,
}

pub struct StorageMigrationPaths<'a> {
    medium_term_path: &'a Path,
    long_term_path: &'a Path,
    recording_catalog_path: &'a Path,
    event_thumbnail_path: &'a Path,
}

impl<'a> StorageMigrationPaths<'a> {
    pub const fn new(
        medium_term_path: &'a Path,
        long_term_path: &'a Path,
        recording_catalog_path: &'a Path,
        event_thumbnail_path: &'a Path,
    ) -> Self {
        Self {
            medium_term_path,
            long_term_path,
            recording_catalog_path,
            event_thumbnail_path,
        }
    }
}

impl StorageMigration {
    pub fn between(
        current_medium_term_path: &Path,
        next_medium_term_path: &Path,
        current_long_term_path: &Path,
        next_long_term_path: &Path,
    ) -> anyhow::Result<Option<Self>> {
        Self::between_paths(
            current_medium_term_path,
            next_medium_term_path,
            current_long_term_path,
            next_long_term_path,
            None,
        )
    }

    pub fn between_with_metadata(
        current: StorageMigrationPaths<'_>,
        next: StorageMigrationPaths<'_>,
    ) -> anyhow::Result<Option<Self>> {
        Self::between_paths(
            current.medium_term_path,
            next.medium_term_path,
            current.long_term_path,
            next.long_term_path,
            Some((
                current.recording_catalog_path,
                next.recording_catalog_path,
                current.event_thumbnail_path,
                next.event_thumbnail_path,
            )),
        )
    }

    fn between_paths(
        current_medium_term_path: &Path,
        next_medium_term_path: &Path,
        current_long_term_path: &Path,
        next_long_term_path: &Path,
        metadata_paths: Option<(&Path, &Path, &Path, &Path)>,
    ) -> anyhow::Result<Option<Self>> {
        let mut migration = Self {
            medium_term: (current_medium_term_path != next_medium_term_path).then(|| {
                StoragePathMigration {
                    from: current_medium_term_path.to_path_buf(),
                    to: next_medium_term_path.to_path_buf(),
                }
            }),
            long_term: (current_long_term_path != next_long_term_path).then(|| {
                StoragePathMigration {
                    from: current_long_term_path.to_path_buf(),
                    to: next_long_term_path.to_path_buf(),
                }
            }),
            recording_catalog: None,
            event_thumbnails: None,
            recording_catalog_after_move: None,
        };
        if let Some((
            current_recording_catalog_path,
            next_recording_catalog_path,
            current_event_thumbnail_path,
            next_event_thumbnail_path,
        )) = metadata_paths
        {
            migration.recording_catalog_after_move =
                Some(next_recording_catalog_path.to_path_buf());
            if current_recording_catalog_path != next_recording_catalog_path {
                migration.recording_catalog = Some(StoragePathMigration {
                    from: current_recording_catalog_path.to_path_buf(),
                    to: next_recording_catalog_path.to_path_buf(),
                });
            }
            if current_event_thumbnail_path != next_event_thumbnail_path
                && !migration.is_covered_by_recording_root(
                    current_event_thumbnail_path,
                    next_event_thumbnail_path,
                )
            {
                migration.event_thumbnails = Some(StoragePathMigration {
                    from: current_event_thumbnail_path.to_path_buf(),
                    to: next_event_thumbnail_path.to_path_buf(),
                });
            }
        }
        migration.validate()?;
        Ok((!migration.is_empty()).then_some(migration))
    }

    const fn is_empty(&self) -> bool {
        self.medium_term.is_none()
            && self.long_term.is_none()
            && self.recording_catalog.is_none()
            && self.event_thumbnails.is_none()
    }

    fn is_covered_by_recording_root(&self, from: &Path, to: &Path) -> bool {
        [self.medium_term.as_ref(), self.long_term.as_ref()]
            .into_iter()
            .flatten()
            .any(|route| {
                matches!(
                    (from.strip_prefix(&route.from), to.strip_prefix(&route.to)),
                    (Ok(from_relative), Ok(to_relative)) if from_relative == to_relative
                )
            })
    }

    fn routes(&self) -> impl Iterator<Item = &StoragePathMigration> {
        [
            self.recording_catalog.as_ref(),
            self.event_thumbnails.as_ref(),
            self.medium_term.as_ref(),
            self.long_term.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    fn validate(&self) -> anyhow::Result<()> {
        let routes = self.routes().collect::<Vec<_>>();
        for route in &routes {
            if route.from.as_os_str().is_empty() || route.to.as_os_str().is_empty() {
                anyhow::bail!("storage migration paths must not be empty");
            }
            if route.to.starts_with(&route.from) || route.from.starts_with(&route.to) {
                anyhow::bail!(
                    "storage migration paths must not contain one another: {} and {}",
                    route.from.display(),
                    route.to.display()
                );
            }
        }
        if self
            .recording_catalog_after_move
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty())
        {
            anyhow::bail!("post-migration recording catalog path must not be empty");
        }
        for (index, route) in routes.iter().enumerate() {
            for other in routes.iter().skip(index + 1) {
                if route.from == other.from && route.to != other.to {
                    anyhow::bail!(
                        "cannot split one current storage path into two destinations while moving recordings"
                    );
                }
                if route.from == other.to || route.to == other.from {
                    anyhow::bail!("storage migration paths must not overlap");
                }
            }
        }
        Ok(())
    }

    fn apply(&self) -> anyhow::Result<()> {
        self.validate()?;
        let mut recording_routes = [self.medium_term.as_ref(), self.long_term.as_ref()]
            .into_iter()
            .flatten()
            .map(|route| (route.from.clone(), route.to.clone()))
            .collect::<Vec<_>>();
        recording_routes.sort_unstable();
        recording_routes.dedup();
        let catalog_route = self.catalog_route();
        if let Some(route) = &catalog_route {
            move_recording_catalog_path(&route.from, &route.to)?;
        }
        let mut catalog_lease = self
            .recording_catalog_after_move
            .as_ref()
            .filter(|path| path.is_file())
            .map(|path| crate::storage::catalog::authority::Lease::acquire(path))
            .transpose()?;
        let catalog_connection = catalog_lease
            .as_mut()
            .map(crate::storage::catalog::authority::Lease::connect)
            .transpose()?;
        if let (Some(lease), Some(connection)) = (&catalog_lease, &catalog_connection) {
            lease.initialize(connection)?;
            if !recording_routes.is_empty() {
                crate::storage::catalog::relocation::ensure_migration_idle(connection)?;
            }
        }
        let retained = catalog_route
            .as_ref()
            .map(|route| {
                ["", "-wal", "-shm"].map(|suffix| {
                    let mut path = route.from.as_os_str().to_owned();
                    path.push(suffix);
                    PathBuf::from(path)
                })
            })
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let mut moved = Vec::new();
        for route in self.routes() {
            if moved
                .iter()
                .any(|(from, to): &(PathBuf, PathBuf)| from == &route.from && to == &route.to)
            {
                continue;
            }
            if self.recording_catalog.as_ref() == Some(route) {
                continue;
            } else {
                move_storage_path(&route.from, &route.to, &retained)?;
            }
            moved.push((route.from.clone(), route.to.clone()));
        }
        if let Some(connection) = &catalog_connection {
            crate::storage::catalog::rewrite_recording_paths_connection(
                connection,
                &recording_routes,
            )?;
        }
        Ok(())
    }

    fn catalog_route(&self) -> Option<StoragePathMigration> {
        if let Some(route) = &self.recording_catalog {
            return Some(route.clone());
        }
        let target = self.recording_catalog_after_move.as_ref()?;
        [self.medium_term.as_ref(), self.long_term.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|route| {
                target.strip_prefix(&route.to).ok().map(|key| {
                    (
                        route.to.components().count(),
                        StoragePathMigration {
                            from: route.from.join(key),
                            to: target.clone(),
                        },
                    )
                })
            })
            .max_by_key(|(specificity, _)| *specificity)
            .map(|(_, route)| route)
    }
}

const fn default_short_term_secs() -> u64 {
    60
}

const fn default_medium_term_secs() -> u64 {
    1800
}

const fn default_flush_interval_secs() -> u64 {
    30
}

const fn default_write_buffer_bytes() -> usize {
    256 * 1024
}

const fn default_event_thumbnail_max_mb() -> u64 {
    1_024
}

const fn default_long_term_max_gb() -> u64 {
    1_024
}

const fn default_minimum_free_gb() -> u64 {
    10
}

const fn default_warning_free_gb() -> u64 {
    20
}

const fn default_critical_free_gb() -> u64 {
    10
}

const fn default_cleanup_hysteresis_gb() -> u64 {
    5
}

impl Default for StorageToml {
    fn default() -> Self {
        Self {
            profile: None,
            archive: None,
            retention: None,
            metadata: None,
            named_volumes: None,
            medium_term_path: None,
            long_term_path: None,
            recording_catalog_path: None,
            event_thumbnail_path: None,
            event_thumbnail_max_mb: default_event_thumbnail_max_mb(),
            short_term_secs: default_short_term_secs(),
            medium_term_secs: default_medium_term_secs(),
            flush_interval_secs: default_flush_interval_secs(),
            write_buffer_bytes: default_write_buffer_bytes(),
            short_term_max_bytes: default_short_term_max_bytes(),
            long_term_max_gb: default_long_term_max_gb(),
            minimum_free_gb: default_minimum_free_gb(),
            maximum_used_percent: None,
            warning_free_gb: default_warning_free_gb(),
            critical_free_gb: default_critical_free_gb(),
            cleanup_hysteresis_gb: default_cleanup_hysteresis_gb(),
            pre_recording_stream_max_bytes: default_pre_recording_stream_max_bytes(),
            pre_recording_global_max_bytes: default_pre_recording_global_max_bytes(),
        }
    }
}

fn default_host() -> String {
    "0.0.0.0".to_owned()
}

const fn default_port() -> u16 {
    8081
}

fn is_default_cloud_notifications(settings: &cloud_notifications::Settings) -> bool {
    *settings == cloud_notifications::Settings::default()
}

fn is_default_remote_relay(settings: &remote_relay::Settings) -> bool {
    *settings == remote_relay::Settings::default()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            server: ServerConfig::default(),
            webrtc: WebRtcConfig::default(),
            access_key: AccessKey::unset(),
            access: AccessConfig::default(),
            sharing: sharing::SharingConfig::default(),
            reporting: None,
            usage_reporting: usage_reporting::UsageReportingConfig::default(),
            cloud_notifications: cloud_notifications::Settings::default(),
            remote_relay: remote_relay::Settings::default(),
            external_auth: None,
            direct_card: DirectCardConfig::default(),
            updates: UpdatesConfig::default(),
            mcp: mcp::McpConfig::default(),
            homekit: HomeKitConfig::default(),
            storage: StorageToml::default(),
            battery_wake: BatteryWakeConfig::default(),
            logging: LoggingConfig::default(),
            operational_events: OperationalEventsConfig::default(),
            analytics: AnalyticsConfig::default(),
            privacy: PrivacyConfig::default(),
            runtime_profiles: crate::profiles::ProfileRegistry::default(),
            event_forwarder: EventForwarderConfig::default(),
            isapi_callbacks: None,
            camera_ingest: None,
            source: toml::Table::new(),
            secrets_snapshot: Secrets::default(),
        }
    }
}

const APP_NAME: &str = "keeppeek";

pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
            return PathBuf::from(appdata).join(APP_NAME);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_NAME);
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(xdg).join(APP_NAME);
        }
        if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
            return PathBuf::from(home).join(".config").join(APP_NAME);
        }
    }

    // last resort: next to the executable
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Creates and returns the OS-private KeepPeek configuration directory.
pub fn ensure_config_dir() -> std::io::Result<PathBuf> {
    let directory = config_dir();
    std::fs::create_dir_all(&directory)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(directory)
}

/// Writes a file containing private application data with owner-only permissions on Unix.
pub fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)
}

/// Returns the canonical KeepPeek configuration file path.
pub fn config_path() -> PathBuf {
    config_dir().join(DEFAULT_CONFIG_NAME)
}

/// Returns the secrets file stored beside a KeepPeek configuration.
pub fn secrets_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(DEFAULT_SECRETS_NAME)
}

/// Loads private credentials stored beside a KeepPeek configuration.
pub fn load_secrets(config_path: &Path) -> anyhow::Result<Secrets> {
    let path = secrets_path(config_path);
    if !path.exists() {
        return Ok(Secrets::default());
    }
    #[cfg(unix)]
    make_file_owner_only(&path)?;
    let text = std::fs::read_to_string(&path)?;
    let secrets = toml::from_str(&text).map_err(|_| {
        anyhow::anyhow!(
            "unable to parse {}; secrets must be a flat string-to-string TOML table",
            path.display()
        )
    })?;
    validate_secret_keys(&secrets)?;
    Ok(secrets)
}

#[cfg(unix)]
fn make_file_owner_only(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

fn ensure_secrets_file(config_path: &Path) -> anyhow::Result<Secrets> {
    let path = secrets_path(config_path);
    if path.exists() {
        return load_secrets(config_path);
    }
    write_private_file(&path, DEFAULT_SECRETS_TEMPLATE.as_bytes())?;
    Ok(Secrets::default())
}

fn ensure_access_key_secret(
    config_path: &Path,
    secrets: &mut Secrets,
) -> anyhow::Result<AccessKey> {
    let existing = environment_secret(ACCESS_KEY_SECRET)?
        .or_else(|| secrets.0.get(ACCESS_KEY_SECRET).cloned());
    if let Some(existing) = existing {
        return AccessKey::parse(&existing)
            .map_err(|error| anyhow::anyhow!("invalid {ACCESS_KEY_SECRET} secret: {error}"));
    }

    let access_key = AccessKey::generate();
    secrets
        .0
        .insert(ACCESS_KEY_SECRET.to_owned(), access_key.canonical());
    let serialized = toml::to_string_pretty(secrets)?;
    write_private_file(&secrets_path(config_path), serialized.as_bytes())?;
    Ok(access_key)
}

fn store_access_key_secret(
    config_path: &Path,
    secrets: &mut Secrets,
    access_key: AccessKey,
) -> anyhow::Result<()> {
    secrets
        .0
        .insert(ACCESS_KEY_SECRET.to_owned(), access_key.canonical());
    let serialized = toml::to_string_pretty(secrets)?;
    write_private_file_atomically(&secrets_path(config_path), serialized.as_bytes())?;
    Ok(())
}

pub(crate) fn rotate_access_key_secret(config_path: &Path) -> anyhow::Result<AccessKey> {
    if environment_secret(ACCESS_KEY_SECRET)?.is_some() {
        anyhow::bail!(
            "remote access key rotation is unavailable while KEEPPEEK_SECRET_{ACCESS_KEY_SECRET} is set"
        );
    }
    let mut secrets = ensure_secrets_file(config_path)?;
    let access_key = AccessKey::generate();
    store_access_key_secret(config_path, &mut secrets, access_key)?;
    Ok(access_key)
}

fn validate_secret_keys(secrets: &Secrets) -> anyhow::Result<()> {
    for key in secrets.0.keys() {
        if !valid_secret_key(key) {
            anyhow::bail!(
                "invalid secret key '{key}'; use uppercase letters, digits, and underscores"
            );
        }
    }
    Ok(())
}

fn valid_secret_key(key: &str) -> bool {
    let mut characters = key.chars();
    characters
        .next()
        .is_some_and(|character| character.is_ascii_uppercase() || character == '_')
        && characters.all(|character| {
            character.is_ascii_uppercase() || character.is_ascii_digit() || character == '_'
        })
}

/// Resolves `{secret:KEY}` and `{secret:KEY|url}` references in a string.
pub fn resolve_secret_references(config_path: &Path, value: &str) -> anyhow::Result<String> {
    let secrets = load_secrets(config_path)?;
    resolve_secret_references_loaded(value, &secrets)
}

fn resolve_secret_references_loaded(value: &str, secrets: &Secrets) -> anyhow::Result<String> {
    resolve_secret_references_with(value, secrets, environment_secret)
}

fn environment_secret(key: &str) -> anyhow::Result<Option<String>> {
    match std::env::var(format!("KEEPPEEK_SECRET_{key}")) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("environment override for secret key '{key}' is not valid Unicode")
        }
    }
}

fn resolve_secret_references_with(
    value: &str,
    secrets: &Secrets,
    environment: impl Fn(&str) -> anyhow::Result<Option<String>>,
) -> anyhow::Result<String> {
    const PREFIX: &str = "{secret:";

    let mut resolved = String::with_capacity(value.len());
    let mut cursor = 0;
    while let Some(offset) = value[cursor..].find(PREFIX) {
        let reference_start = cursor + offset;
        resolved.push_str(&value[cursor..reference_start]);
        let body_start = reference_start + PREFIX.len();
        let Some(body_end_offset) = value[body_start..].find('}') else {
            anyhow::bail!("malformed secret reference");
        };
        let body_end = body_start + body_end_offset;
        let body = &value[body_start..body_end];
        let (key, modifier) = body
            .split_once('|')
            .map_or((body, None), |(key, modifier)| (key, Some(modifier)));
        if !valid_secret_key(key) {
            anyhow::bail!("invalid secret key '{key}'");
        }
        let secret = environment(key)?
            .or_else(|| secrets.0.get(key).cloned())
            .ok_or_else(|| anyhow::anyhow!("missing secret key '{key}'"))?;
        match modifier {
            None => resolved.push_str(&secret),
            Some("url") => resolved.push_str(&percent_encode_url_component(&secret)),
            Some(_) => anyhow::bail!("invalid modifier for secret key '{key}'"),
        }
        cursor = body_end + 1;
    }
    resolved.push_str(&value[cursor..]);
    Ok(resolved)
}

fn percent_encode_url_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

pub(crate) fn contains_secret_reference(value: &str) -> bool {
    value.contains("{secret:")
}

pub(crate) fn is_secret_reference(value: &str) -> bool {
    let Some(body) = value
        .strip_prefix("{secret:")
        .and_then(|value| value.strip_suffix('}'))
    else {
        return false;
    };
    let (key, modifier) = body
        .split_once('|')
        .map_or((body, None), |(key, modifier)| (key, Some(modifier)));
    valid_secret_key(key) && modifier.is_none_or(|modifier| modifier == "url")
}

fn resolve_toml_secret_references(
    value: &mut toml::Value,
    secrets: &Secrets,
) -> anyhow::Result<()> {
    match value {
        toml::Value::String(value) => {
            *value = resolve_secret_references_loaded(value, secrets)?;
        }
        toml::Value::Array(values) => {
            for value in values {
                resolve_toml_secret_references(value, secrets)?;
            }
        }
        toml::Value::Table(values) => {
            for (_, value) in values.iter_mut() {
                resolve_toml_secret_references(value, secrets)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn read_config_arg() -> Option<PathBuf> {
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--config" | "-c" => {
                if i + 1 < args.len() {
                    return Some(PathBuf::from(&args[i + 1]));
                }
            }
            _ => {
                if let Some(val) = args[i].strip_prefix("--config=") {
                    return Some(PathBuf::from(val));
                }
            }
        }
        i += 1;
    }
    None
}

fn read_access_key_arg() -> anyhow::Result<Option<AccessKey>> {
    let args: Vec<String> = std::env::args().collect();
    let mut index = 1;
    while index < args.len() {
        if args[index] == "--access-key" {
            let value = args
                .get(index + 1)
                .ok_or_else(|| anyhow::anyhow!("--access-key requires a UUID"))?;
            return AccessKey::parse(value)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("invalid --access-key: {error}"));
        }
        if let Some(value) = args[index].strip_prefix("--access-key=") {
            return AccessKey::parse(value)
                .map(Some)
                .map_err(|error| anyhow::anyhow!("invalid --access-key: {error}"));
        }
        index += 1;
    }
    Ok(None)
}

/// Lenient subset of `config.toml` read by `keeppeek-service` during early startup.
///
/// Ignores unknown sections and fields so older installed service binaries remain compatible
/// with newer `keeppeek` releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceBootstrapConfig {
    /// Resolved path to `config.toml`.
    pub config_path: PathBuf,
    /// Configured service log destination (`[logging].service`, defaults to `file`).
    pub logging_service: ServiceLogDestination,
    /// Optional top-level `host` bind address extracted from `config.toml`.
    pub host: Option<String>,
    /// Optional top-level `port` extracted from `config.toml`.
    pub port: Option<u16>,
    /// Exact I/O or TOML syntax error when `config.toml` could not be parsed at all.
    pub config_error: Option<String>,
}

/// Resolves `config.toml` and extracts minimal service settings without strict schema checks.
#[must_use]
pub fn load_service_bootstrap() -> ServiceBootstrapConfig {
    let path = read_config_arg().unwrap_or_else(config_path);
    load_service_bootstrap_from_path(path)
}

/// Leniently parses minimal service settings from `path`, ignoring unknown keys and sections.
#[must_use]
pub fn load_service_bootstrap_from_path(path: PathBuf) -> ServiceBootstrapConfig {
    const MAX_SERVICE_BOOTSTRAP_CONFIG_BYTES: u64 = 2 * 1024 * 1024;
    let mut bootstrap = ServiceBootstrapConfig {
        config_path: path.clone(),
        logging_service: ServiceLogDestination::default(),
        host: None,
        port: None,
        config_error: None,
    };
    let text = match read_bounded_service_config(&path, MAX_SERVICE_BOOTSTRAP_CONFIG_BYTES) {
        Ok(Some(text)) => text,
        Ok(None) => return bootstrap,
        Err(error) => {
            bootstrap.config_error = Some(error);
            return bootstrap;
        }
    };
    let table: toml::Table = match toml::from_str(&text) {
        Ok(table) => table,
        Err(error) => {
            bootstrap.config_error = Some(format!("invalid TOML in {}: {error}", path.display()));
            return bootstrap;
        }
    };
    apply_service_bootstrap_table(&mut bootstrap, &table);
    bootstrap
}

fn read_bounded_service_config(path: &Path, max_bytes: u64) -> Result<Option<String>, String> {
    use std::io::Read as _;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("unable to read {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("unable to read {}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(format!(
            "config file {} exceeds {max_bytes} bytes",
            path.display()
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| format!("invalid UTF-8 in {}: {error}", path.display()))
}

fn apply_service_bootstrap_table(bootstrap: &mut ServiceBootstrapConfig, table: &toml::Table) {
    bootstrap.host = table
        .get("host")
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    bootstrap.port = table
        .get("port")
        .and_then(toml::Value::as_integer)
        .and_then(|value| u16::try_from(value).ok())
        .filter(|&port| port > 0);
    if let Some(service_log) = table
        .get("logging")
        .and_then(toml::Value::as_table)
        .and_then(|logging| logging.get("service"))
        .and_then(toml::Value::as_str)
    {
        bootstrap.logging_service = match service_log.trim() {
            "event_log" => ServiceLogDestination::EventLog,
            _ => ServiceLogDestination::File,
        };
    }
}

pub fn load() -> anyhow::Result<(Config, PathBuf)> {
    let path = read_config_arg().unwrap_or_else(config_path);
    let now_unix_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    let restore_applied = crate::backup::recover_pending_restore(&path, now_unix_ms)?
        .is_some_and(|record| record.state == crate::backup::RestoreState::Verifying);
    match load_from_path(path.clone()) {
        Ok(config) => Ok(config),
        Err(error) if restore_applied => {
            match crate::backup::recover_pending_restore(&path, now_unix_ms.saturating_add(1)) {
                Ok(_) => Err(anyhow::anyhow!(
                    "restored configuration failed to load and the previous state was restored: {error:#}"
                )),
                Err(rollback_error) => Err(anyhow::anyhow!(
                    "restored configuration failed to load: {error:#}; rollback also failed: {rollback_error:#}"
                )),
            }
        }
        Err(error) => Err(error),
    }
}

fn load_from_path(path: PathBuf) -> anyhow::Result<(Config, PathBuf)> {
    ensure_config_dir()?;
    let mut secrets = ensure_secrets_file(&path)?;

    let (mut cfg, mut merged, existing_config) = if path.exists() {
        let text = std::fs::read_to_string(&path)?;
        let mut root: toml::Table = toml::from_str(&text)?;
        metadata::pending::apply(&path, &mut root, &secrets)?;
        apply_pending_storage_migration(&mut root)?;
        let cfg = config_from_table(&root, &secrets)?;
        (cfg, root, true)
    } else {
        (Config::default(), toml::Table::new(), false)
    };

    let access_key_arg = read_access_key_arg()?.filter(|key| !key.is_unset());
    if let Some(access_key) = access_key_arg {
        cfg.access_key = access_key;
    }
    let access_key_is_reference = merged
        .get("access_key")
        .and_then(toml::Value::as_str)
        .is_some_and(contains_secret_reference);
    let generated_access_key = cfg.access_key.is_unset();
    if generated_access_key {
        cfg.access_key = ensure_access_key_secret(&path, &mut secrets)?;
    } else if !access_key_is_reference || access_key_arg.is_some() {
        store_access_key_secret(&path, &mut secrets, cfg.access_key)?;
    }
    cfg.access.validate()?;
    cfg.direct_card.validate()?;
    cfg.mcp.validate()?;
    let now_unix_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |duration| duration.as_secs().max(1));
    if cfg.mcp.enabled {
        if cfg.mcp.enabled_at_unix_secs.is_none() {
            cfg.mcp.enabled_at_unix_secs = Some(now_unix_secs);
        }
        if cfg.mcp.long_enabled_warning_active(now_unix_secs) {
            let days = cfg.mcp.enabled_duration_secs(now_unix_secs) / 86_400;
            tracing::warn!(
                enabled_days = days,
                "MCP server access has been enabled for at least 7 days; disable it when no longer needed or silence this warning in Settings -> Integrations"
            );
        }
    } else if cfg.mcp.enabled_at_unix_secs.is_some()
        || cfg.mcp.long_enabled_warning_silenced
        || cfg.mcp.camera_debugging_warning_silenced_ids.is_some()
        || cfg.mcp.data_management_warning_silenced_ids.is_some()
        || cfg
            .mcp
            .destructive_data_writes_warning_silenced_ids
            .is_some()
    {
        cfg.mcp.enabled_at_unix_secs = None;
        cfg.mcp.long_enabled_warning_silenced = false;
        cfg.mcp.camera_debugging_warning_silenced_ids = None;
        cfg.mcp.data_management_warning_silenced_ids = None;
        cfg.mcp.destructive_data_writes_warning_silenced_ids = None;
    }
    cfg.operational_events.validate()?;
    cfg.analytics.validate()?;
    cfg.privacy.validate()?;
    cfg.event_forwarder.mqtt.validate()?;
    cfg.homekit.validate()?;

    let initializing_metadata = cfg.storage.metadata.is_none();
    let storage_base = std::path::absolute(
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new(".")),
    )?;
    crate::storage::volumes::bootstrap::initialize(&mut cfg.storage, &storage_base)?;
    validate_storage_configuration(&cfg.storage)?;

    let preserve_profile_identity_schema = merged
        .get("runtime_profiles")
        .and_then(|profiles| profiles.get(RUNTIME_PROFILE_IDENTITY_SCHEMA))
        .is_some();
    let cfg_value: toml::Value = toml::Value::try_from(&cfg)?;
    let cfg_table = cfg_value.as_table().cloned().unwrap_or_default();

    for (key, value) in cfg_table {
        match merged.get_mut(&key) {
            Some(existing) => merge_preserving_secret_references(existing, value),
            None => {
                merged.insert(key, value);
            }
        }
    }
    if preserve_profile_identity_schema {
        stamp_runtime_profile_identity_schema(&mut merged)?;
    }
    if !cfg.mcp.enabled
        && let Some(mcp_table) = merged.get_mut("mcp").and_then(toml::Value::as_table_mut)
    {
        mcp_table.remove("enabled_at_unix_secs");
        mcp_table.remove("long_enabled_warning_silenced");
        mcp_table.remove("camera_debugging_warning_silenced_ids");
        mcp_table.remove("data_management_warning_silenced_ids");
        mcp_table.remove("destructive_data_writes_warning_silenced_ids");
    }
    if generated_access_key || !access_key_is_reference || access_key_arg.is_some() {
        merged.insert(
            "access_key".to_owned(),
            toml::Value::String(format!("{{secret:{ACCESS_KEY_SECRET}}}")),
        );
    }

    if initializing_metadata {
        storage_volumes::preserve_initial_metadata_id(&cfg.storage, &mut merged)?;
    }
    let text = toml::to_string_pretty(&merged)?;
    write_private_file_atomically(&path, text.as_bytes())?;

    if !existing_config {
        tracing::info!("created default config at {}", path.display());
    }
    if generated_access_key {
        tracing::info!("created owner-only remote access key; the value is not logged");
    } else if !access_key_is_reference || access_key_arg.is_some() {
        tracing::info!("stored the remote access key in the owner-only secret file");
    }

    Ok((cfg, path))
}

pub fn update_settings(path: &Path, settings: &Config) -> anyhow::Result<Config> {
    update_settings_with_migration(path, settings, None)
}

pub(crate) enum MqttPasswordUpdate {
    Preserve,
    Set(String),
    Clear,
}

/// Error returned when persisting `[homekit]` configuration fails.
#[derive(Debug)]
pub enum UpdateHomeKitError {
    /// Stored `[homekit].revision` did not match the caller's `expected_revision`.
    RevisionConflict { expected: u64, current: u64 },
    /// Validation, parsing, or atomic file write failed.
    Other(anyhow::Error),
}

impl std::fmt::Display for UpdateHomeKitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RevisionConflict { expected, current } => write!(
                formatter,
                "HomeKit configuration revision conflict: expected {expected}, current is {current}"
            ),
            Self::Other(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for UpdateHomeKitError {}

impl From<anyhow::Error> for UpdateHomeKitError {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl From<std::io::Error> for UpdateHomeKitError {
    fn from(error: std::io::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<toml::de::Error> for UpdateHomeKitError {
    fn from(error: toml::de::Error) -> Self {
        Self::Other(error.into())
    }
}

impl From<toml::ser::Error> for UpdateHomeKitError {
    fn from(error: toml::ser::Error) -> Self {
        Self::Other(error.into())
    }
}

/// Validates and atomically updates `[updates]` in `config.toml` while preserving all other sections.
///
/// # Errors
/// Returns an error if reading, parsing, validating, or atomically writing `path` fails.
pub fn update_updates_settings(
    path: &Path,
    channel: Option<UpdatesChannel>,
    mode: UpdatesMode,
) -> anyhow::Result<Config> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let mut root: toml::Table = toml::from_str(&text)?;
    let secrets = load_secrets(path)?;
    if let Some(existing) = root.get("updates")
        && !existing.is_table()
    {
        anyhow::bail!("updates is not a configuration table");
    }
    let settings = UpdatesConfig { channel, mode };
    if settings.is_empty() {
        root.remove("updates");
    } else {
        root.insert("updates".to_owned(), toml::Value::try_from(&settings)?);
    }
    let updated = config_from_table(&root, &secrets)?;
    let serialized = toml::to_string_pretty(&root)?;
    write_private_file_atomically(path, serialized.as_bytes())?;
    Ok(updated)
}

/// Validates and atomically updates `[homekit]` in `config.toml` while preserving all other sections.
///
/// # Errors
/// Returns [`UpdateHomeKitError::RevisionConflict`] when `expected_revision` does not match
/// the persisted revision, or [`UpdateHomeKitError::Other`] on validation or I/O failure.
pub fn update_homekit(
    path: &Path,
    mut settings: HomeKitConfig,
    expected_revision: Option<u64>,
) -> Result<Config, UpdateHomeKitError> {
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let secrets = load_secrets(path)?;
    let current = config_from_table(&root, &secrets)?;
    if let Some(expected) = expected_revision
        && expected != current.homekit.revision
    {
        return Err(UpdateHomeKitError::RevisionConflict {
            expected,
            current: current.homekit.revision,
        });
    }
    settings.revision = current
        .homekit
        .revision
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("HomeKit configuration revision is exhausted"))?;
    settings.validate()?;

    if let Some(existing) = root.get("homekit")
        && !existing.is_table()
    {
        return Err(UpdateHomeKitError::Other(anyhow::anyhow!(
            "homekit is not a configuration table"
        )));
    }
    root.insert("homekit".to_owned(), toml::Value::try_from(&settings)?);

    let updated = config_from_table(&root, &secrets)?;
    let serialized = toml::to_string_pretty(&root)?;
    write_private_file_atomically(path, serialized.as_bytes())?;
    Ok(updated)
}

pub(crate) fn update_mqtt_forwarder(
    path: &Path,
    mut settings: MqttForwarderConfig,
    password_update: MqttPasswordUpdate,
) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let mut secrets = load_secrets(path)?;
    let current = config_from_table(&root, &secrets)?;
    settings.revision = current
        .event_forwarder
        .mqtt
        .revision
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("MQTT configuration revision is exhausted"))?;
    let environment_password = environment_secret(MQTT_PASSWORD_SECRET)?;
    let password = match password_update {
        MqttPasswordUpdate::Preserve => current.event_forwarder.mqtt.password,
        MqttPasswordUpdate::Set(password) => {
            if environment_password.is_some() {
                anyhow::bail!(
                    "MQTT password cannot be changed while KEEPPEEK_SECRET_{MQTT_PASSWORD_SECRET} is set"
                );
            }
            if password.is_empty() || password.len() > 4_096 {
                anyhow::bail!("MQTT password must contain 1 to 4096 bytes");
            }
            secrets
                .0
                .insert(MQTT_PASSWORD_SECRET.to_owned(), password.clone());
            Some(password)
        }
        MqttPasswordUpdate::Clear => {
            if environment_password.is_some() && settings.username.is_some() {
                anyhow::bail!(
                    "MQTT password cannot be cleared while KEEPPEEK_SECRET_{MQTT_PASSWORD_SECRET} is set"
                );
            }
            secrets.0.remove(MQTT_PASSWORD_SECRET);
            None
        }
    };
    settings.password = if settings.username.is_some() {
        password
    } else {
        secrets.0.remove(MQTT_PASSWORD_SECRET);
        None
    };
    settings.validate()?;

    let serialized_secrets = toml::to_string_pretty(&secrets)?;
    let original_secrets = std::fs::read(secrets_path(path)).ok();
    write_private_file_atomically(&secrets_path(path), serialized_secrets.as_bytes())?;

    let mut persisted = settings;
    if persisted.password.is_some() {
        persisted.password = Some(format!("{{secret:{MQTT_PASSWORD_SECRET}}}"));
    }
    let event_forwarder = root
        .entry("event_forwarder".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("event_forwarder is not a configuration table"))?;
    event_forwarder.insert("mqtt".to_owned(), toml::Value::try_from(&persisted)?);

    let updated = config_from_table(&root, &secrets)?;
    let serialized = toml::to_string_pretty(&root)?;
    if let Err(error) = write_private_file_atomically(path, serialized.as_bytes()) {
        if let Some(original_secrets) = original_secrets {
            let _ = write_private_file_atomically(&secrets_path(path), &original_secrets);
        } else {
            let _ = std::fs::remove_file(secrets_path(path));
        }
        return Err(error.into());
    }
    Ok(updated)
}

pub fn update_settings_with_migration(
    path: &Path,
    settings: &Config,
    migration: Option<&StorageMigration>,
) -> anyhow::Result<Config> {
    update_settings_with_volume_draft(path, settings, migration, None)
}

pub(crate) fn update_settings_with_volume_draft(
    path: &Path,
    settings: &Config,
    migration: Option<&StorageMigration>,
    volumes: Option<&crate::storage::volumes::VolumeConfiguration<String>>,
) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let secrets = load_secrets(path)?;
    let mut previous_metadata = root
        .get("storage")
        .and_then(|storage| storage.get("metadata"))
        .cloned();
    if let Some(value) = &mut previous_metadata {
        resolve_toml_secret_references(value, &secrets)?;
    }
    let previous_metadata: Option<MetadataBinding> =
        previous_metadata.map(toml::Value::try_into).transpose()?;
    anyhow::ensure!(
        previous_metadata == settings.storage.metadata,
        "metadata ownership requires a confirmed handoff"
    );
    set_string_preserving_secret_reference(&mut root, "host", &settings.host, &secrets)?;
    root.insert(
        "port".to_owned(),
        toml::Value::Integer(i64::from(settings.port)),
    );
    let storage = root
        .entry("storage".to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("storage is not a configuration table"))?;
    if let Some(medium_term_path) = &settings.storage.medium_term_path {
        set_string_preserving_secret_reference(
            storage,
            "medium_term_path",
            medium_term_path,
            &secrets,
        )?;
    }
    if let Some(long_term_path) = &settings.storage.long_term_path {
        set_string_preserving_secret_reference(
            storage,
            "long_term_path",
            long_term_path,
            &secrets,
        )?;
    }
    match &settings.storage.recording_catalog_path {
        Some(recording_catalog_path) => {
            set_string_preserving_secret_reference(
                storage,
                "recording_catalog_path",
                recording_catalog_path,
                &secrets,
            )?;
        }
        None => {
            storage.remove("recording_catalog_path");
        }
    }
    match &settings.storage.event_thumbnail_path {
        Some(event_thumbnail_path) => {
            set_string_preserving_secret_reference(
                storage,
                "event_thumbnail_path",
                event_thumbnail_path,
                &secrets,
            )?;
        }
        None => {
            storage.remove("event_thumbnail_path");
        }
    }
    storage.insert(
        "event_thumbnail_max_mb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.event_thumbnail_max_mb)?),
    );
    persist_storage_policies(storage, &settings.storage, &secrets)?;
    storage.insert(
        "write_buffer_bytes".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.write_buffer_bytes)?),
    );
    storage.insert(
        "long_term_max_gb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.long_term_max_gb)?),
    );
    storage.insert(
        "minimum_free_gb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.minimum_free_gb)?),
    );
    match settings.storage.maximum_used_percent {
        Some(maximum_used_percent) => {
            storage.insert(
                "maximum_used_percent".to_owned(),
                toml::Value::Integer(i64::from(maximum_used_percent)),
            );
        }
        None => {
            storage.remove("maximum_used_percent");
        }
    }
    storage.insert(
        "warning_free_gb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.warning_free_gb)?),
    );
    storage.insert(
        "critical_free_gb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.critical_free_gb)?),
    );
    storage.insert(
        "cleanup_hysteresis_gb".to_owned(),
        toml::Value::Integer(i64::try_from(settings.storage.cleanup_hysteresis_gb)?),
    );
    if let Some(volumes) = volumes {
        storage_volumes::persist(storage, Some(volumes), &secrets)?;
    } else {
        storage_volumes::persist(storage, settings.storage.named_volumes.as_ref(), &secrets)?;
    }
    match migration {
        Some(migration) => {
            migration.validate()?;
            root.insert(
                STORAGE_MIGRATION_SECTION.to_owned(),
                toml::Value::try_from(migration)?,
            );
        }
        None => {
            root.remove(STORAGE_MIGRATION_SECTION);
        }
    }

    let serialized = toml::to_string_pretty(&root)?;
    let updated = config_from_table(&root, &secrets)?;
    metadata::pending::preserve_storage(&text, &root, &updated.storage, &secrets)?;
    if updated.storage.metadata.is_some() {
        let previous = load_config(path)?;
        metadata::preserve_owner(&previous.storage, &updated.storage)?;
    }
    write_private_file_atomically(path, serialized.as_bytes())?;
    Ok(updated)
}

fn persist_storage_policies(
    storage: &mut toml::Table,
    settings: &StorageToml,
    secrets: &Secrets,
) -> anyhow::Result<()> {
    match settings.profile {
        Some(profile) => {
            storage.insert(
                "profile".into(),
                toml::Value::String(profile.as_str().to_owned()),
            );
        }
        None => {
            storage.remove("profile");
        }
    }
    match &settings.retention {
        Some(retention) => {
            retention.validate()?;
            storage.insert("retention".into(), toml::Value::try_from(retention)?);
        }
        None => {
            storage.remove("retention");
        }
    }
    for (field, value) in [
        ("short_term_secs", settings.short_term_secs),
        ("medium_term_secs", settings.medium_term_secs),
        ("flush_interval_secs", settings.flush_interval_secs),
        ("short_term_max_bytes", settings.short_term_max_bytes),
        (
            "pre_recording_stream_max_bytes",
            settings.pre_recording_stream_max_bytes,
        ),
        (
            "pre_recording_global_max_bytes",
            settings.pre_recording_global_max_bytes,
        ),
    ] {
        storage.insert(field.into(), toml::Value::Integer(i64::try_from(value)?));
    }
    persist_archive_settings(storage, settings.archive.as_ref(), secrets)
}

fn persist_archive_settings(
    storage: &mut toml::Table,
    settings: Option<&crate::storage::archive::settings::Settings>,
    secrets: &Secrets,
) -> anyhow::Result<()> {
    // Older runtime settings commands omit this section and must preserve it.
    let Some(settings) = settings else {
        return Ok(());
    };
    let mut next = toml::Value::try_from(settings)?;
    let mut next_resolved = next.clone();
    resolve_toml_secret_references(&mut next_resolved, secrets)?;
    let resolved: crate::storage::archive::settings::Settings = next_resolved.clone().try_into()?;
    resolved.validate()?;
    if let Some(existing) = storage.get("archive") {
        let mut existing_resolved = existing.clone();
        resolve_toml_secret_references(&mut existing_resolved, secrets)?;
        storage_volumes::preserve_references(
            &mut next,
            &next_resolved,
            existing,
            &existing_resolved,
        );
    }
    storage.insert("archive".into(), next);
    Ok(())
}

/// Loads and resolves the application configuration without writing it.
pub fn load_config(path: &Path) -> anyhow::Result<Config> {
    let root = load_configuration_table(path)?;
    let secrets = load_secrets(path)?;
    config_from_table(&root, &secrets)
}

pub(crate) fn load_configuration_table(path: &Path) -> anyhow::Result<toml::Table> {
    let text = std::fs::read_to_string(path)?;
    toml::from_str(&text).map_err(Into::into)
}

pub(crate) fn write_configuration_table(path: &Path, root: &toml::Table) -> anyhow::Result<()> {
    validate_configuration_table(path, root)?;
    write_private_file_atomically(path, toml::to_string_pretty(root)?.as_bytes())?;
    Ok(())
}

pub(crate) fn write_configuration_table_with_managed_secrets(
    path: &Path,
    root: &toml::Table,
    managed_prefix: &str,
    values: &BTreeMap<String, String>,
) -> anyhow::Result<()> {
    if values.keys().any(|key| !key.starts_with(managed_prefix)) {
        anyhow::bail!("managed secret key does not use the required prefix");
    }
    let original = load_secrets(path)?;
    let mut staged = original.clone();
    staged.0.extend(values.clone());
    validate_secret_keys(&staged)?;
    let mut current = original;
    current.0.retain(|key, _| !key.starts_with(managed_prefix));
    current.0.extend(values.clone());
    validate_secret_keys(&current)?;

    let serialized_staged = toml::to_string_pretty(&staged)?;
    let serialized_current = toml::to_string_pretty(&current)?;
    let secret_path = secrets_path(path);
    let original_file = match std::fs::read(&secret_path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    write_private_file_atomically(&secret_path, serialized_staged.as_bytes())?;
    if let Err(error) = write_configuration_table(path, root) {
        let rollback = original_file.map_or_else(
            || remove_file_if_exists(&secret_path),
            |original_file| write_private_file_atomically(&secret_path, &original_file),
        );
        if let Err(rollback_error) = rollback {
            tracing::error!(
                event = "managed_secret_rollback_failed",
                error = %rollback_error,
                "unable to restore managed secrets after a configuration write failure"
            );
        }
        return Err(error);
    }
    if staged.0 != current.0
        && let Err(error) =
            write_private_file_atomically(&secret_path, serialized_current.as_bytes())
    {
        tracing::warn!(
            event = "managed_secret_cleanup_failed",
            error = %error,
            "configuration committed with obsolete managed secrets retained"
        );
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn validate_configuration_table(path: &Path, root: &toml::Table) -> anyhow::Result<()> {
    validated_configuration_table(path, root).map(|_| ())
}

pub(crate) fn validated_configuration_table(
    path: &Path,
    root: &toml::Table,
) -> anyhow::Result<Config> {
    let secrets = load_secrets(path)?;
    validated_configuration_table_with_secrets(path, root, &secrets)
}

pub(crate) fn validated_configuration_table_with_secrets(
    path: &Path,
    root: &toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<Config> {
    let config = config_from_table(root, secrets)?;
    config.access.validate()?;
    crate::access::validate_configuration(root)?;
    config.direct_card.validate()?;
    config.mcp.validate()?;
    config.homekit.validate()?;
    config.battery_wake.validate()?;
    config.operational_events.validate()?;
    config.analytics.validate()?;
    config.privacy.validate()?;
    config.event_forwarder.mqtt.validate()?;
    config.storage.validate_safety_thresholds()?;
    crate::notifications::validate_configuration(path, root)?;
    crate::server::validate_peek_layout_configuration(root)?;
    crate::server::validate_saved_event_search_configuration(root)?;
    crate::server::validate_template_configuration(root)?;
    cameras_from_table(root, secrets)?;
    camera_profile_identities_from_table(root, secrets)?;
    Ok(config)
}

pub(crate) fn cameras_from_configuration_table(
    path: &Path,
    root: &toml::Table,
) -> anyhow::Result<HashMap<String, Vec<CameraConfig>>> {
    let secrets = load_secrets(path)?;
    cameras_from_table(root, &secrets)
}

fn config_from_table(root: &toml::Table, secrets: &Secrets) -> anyhow::Result<Config> {
    crate::access::external::validate_source(root)?;
    crate::access::identities::Directory::from_root(root)?;
    crate::camera_ingest::validate_raw_secrets(root)?;
    if let Some(sources) = root
        .get("isapi_callbacks")
        .and_then(|value| value.get("sources"))
        .and_then(toml::Value::as_array)
    {
        for source in sources {
            anyhow::ensure!(
                source
                    .get("password")
                    .and_then(toml::Value::as_str)
                    .is_some_and(contains_secret_reference),
                "ISAPI callback passwords must use private secret references"
            );
        }
    }
    let mut runtime = root.clone();
    let reporting = runtime
        .remove("reporting")
        .map(reporting::parse_settings)
        .transpose()?;
    let cloud_notifications = runtime
        .remove("cloud_notifications")
        .map(cloud_notifications::parse_settings)
        .transpose()?
        .unwrap_or_default();
    let remote_relay = runtime
        .remove("remote_relay")
        .map(remote_relay::parse_settings)
        .transpose()?
        .unwrap_or_default();
    if let Some(value) = runtime.get_mut("runtime_profiles") {
        *value = runtime_profile_value_without_identity_schema(value)?;
    }
    for section in [
        "access_credentials",
        "external_identities",
        "notifications",
        "peek_layouts",
        "saved_event_searches",
        "configuration_templates",
    ] {
        runtime.remove(section);
    }
    let mut resolved = toml::Value::Table(runtime);
    resolve_toml_secret_references(&mut resolved, secrets)?;
    let mut config: Config = resolved.try_into()?;
    config.reporting = reporting;
    config.server.validate()?;
    config.webrtc.validate()?;
    config.usage_reporting.validate()?;
    config.mcp.validate()?;
    config.homekit.validate()?;
    config.cloud_notifications = cloud_notifications;
    config.remote_relay = remote_relay;
    config.runtime_profiles.validate()?;
    config.sharing.validate()?;
    config.storage.validate_memory_budgets()?;
    if let Some(retention) = &config.storage.retention {
        retention.validate()?;
    }
    validate_storage_configuration(&config.storage)?;
    if let Some(external_auth) = &config.external_auth {
        external_auth.validate()?;
    }
    if let Some(callbacks) = &config.isapi_callbacks {
        callbacks.validate()?;
    }
    if let Some(ingest) = &config.camera_ingest {
        ingest.validate()?;
    }
    config.source = root.clone();
    config.secrets_snapshot = secrets.clone();
    Ok(config)
}

/// Extracts the secret key name from a strict `{secret:KEY}` or `{secret:KEY|url}` reference.
#[must_use]
pub fn extract_secret_reference_key(value: &str) -> Option<&str> {
    let inner = value.strip_prefix("{secret:")?.strip_suffix('}')?;
    let (key, modifier) = inner
        .split_once('|')
        .map_or((inner, None), |(k, m)| (k, Some(m)));
    if !valid_secret_key(key) {
        return None;
    }
    if modifier.is_some_and(|m| m != "url") {
        return None;
    }
    Some(key)
}

/// Returns true when `key` exists in `KEEPPEEK_SECRET_<KEY>` or `secrets.toml` beside `config_path`.
pub(crate) fn secret_key_exists(config_path: &Path, key: &str) -> anyhow::Result<bool> {
    if !valid_secret_key(key) {
        return Ok(false);
    }
    if environment_secret(key)?.is_some() {
        return Ok(true);
    }
    let secrets = load_secrets(config_path)?;
    Ok(secrets.0.contains_key(key))
}

#[cfg(test)]
pub(crate) fn config_from_table_for_test(root: &toml::Table) -> anyhow::Result<Config> {
    config_from_table(root, &Secrets::default())
}

fn validate_storage_configuration(storage: &StorageToml) -> anyhow::Result<()> {
    metadata::validate(storage)?;
    storage_volumes::validate(storage.named_volumes.as_ref())?;
    if let Some(archive) = &storage.archive {
        archive.validate_storage(storage)?;
    }
    Ok(())
}

pub(crate) fn validate_volume_configuration(
    path: &Path,
    configuration: &crate::storage::volumes::VolumeConfiguration<String>,
) -> anyhow::Result<()> {
    let secrets = load_secrets(path)?;
    storage_volumes::validate_with_secrets(configuration, &secrets)
}

pub(crate) fn validate_archive_configuration(
    path: &Path,
    settings: &crate::storage::archive::settings::Settings,
) -> anyhow::Result<crate::storage::archive::settings::Settings> {
    let mut candidate = load_configuration_table(path)?;
    let storage = candidate
        .entry("storage")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("storage is not a configuration table"))?;
    storage.insert("archive".into(), toml::Value::try_from(settings)?);
    validated_configuration_table(path, &candidate)?
        .storage
        .archive
        .ok_or_else(|| anyhow::anyhow!("validated archive settings are missing"))
}

fn merge_preserving_secret_references(existing: &mut toml::Value, next: toml::Value) {
    if contains_secret_references(existing) {
        if let (toml::Value::Table(existing), toml::Value::Table(next)) = (existing, next) {
            for (key, value) in next {
                match existing.get_mut(&key) {
                    Some(existing) => merge_preserving_secret_references(existing, value),
                    None => {
                        existing.insert(key, value);
                    }
                }
            }
        }
        return;
    }
    *existing = next;
}

fn contains_secret_references(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(value) => contains_secret_reference(value),
        toml::Value::Array(values) => values.iter().any(contains_secret_references),
        toml::Value::Table(values) => values.values().any(contains_secret_references),
        _ => false,
    }
}

fn set_string_preserving_secret_reference(
    table: &mut toml::Table,
    key: &str,
    next: &str,
    secrets: &Secrets,
) -> anyhow::Result<()> {
    if let Some(existing) = table.get(key).and_then(toml::Value::as_str)
        && contains_secret_reference(existing)
        && resolve_secret_references_loaded(existing, secrets)? == next
    {
        return Ok(());
    }
    table.insert(key.to_owned(), toml::Value::String(next.to_owned()));
    Ok(())
}

pub fn load_cameras(path: &Path) -> anyhow::Result<HashMap<String, Vec<CameraConfig>>> {
    let root = load_configuration_table(path)?;
    let secrets = load_secrets(path)?;
    cameras_from_table(&root, &secrets)
}

/// Returns only unambiguous configured IPs and their persistent profile identities.
#[cfg(test)]
pub(crate) fn load_camera_profile_identities(
    path: &Path,
) -> anyhow::Result<BTreeMap<IpAddr, String>> {
    let root = load_configuration_table(path)?;
    let secrets = load_secrets(path)?;
    camera_profile_identities_from_table(&root, &secrets)
}

/// Returns only unambiguous configured camera identities from a loaded configuration.
pub(crate) fn camera_profile_identities_from_table(
    root: &toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<BTreeMap<IpAddr, String>> {
    let index = collect_camera_profile_identities(root, secrets)?;
    reject_ambiguous_active_profile_targets(root, &index)?;
    Ok(index.identities)
}

pub(crate) fn runtime_profile_configuration_value(
    registry: &crate::profiles::ProfileRegistry,
) -> anyhow::Result<toml::Value> {
    let mut value = toml::Value::try_from(registry)?;
    value
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("runtime profiles must be a configuration table"))?
        .insert(
            RUNTIME_PROFILE_IDENTITY_SCHEMA.to_owned(),
            toml::Value::Integer(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION),
        );
    Ok(value)
}

pub(crate) fn runtime_profile_registry_from_configuration(
    value: &toml::Value,
) -> anyhow::Result<crate::profiles::ProfileRegistry> {
    runtime_profile_value_without_identity_schema(value)?
        .try_into()
        .map_err(Into::into)
}

fn runtime_profile_value_without_identity_schema(
    value: &toml::Value,
) -> anyhow::Result<toml::Value> {
    let mut value = value.clone();
    let profiles = value
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("runtime profiles must be a configuration table"))?;
    if let Some(version) = profiles.remove(RUNTIME_PROFILE_IDENTITY_SCHEMA) {
        anyhow::ensure!(
            version.as_integer() == Some(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION),
            "unsupported runtime profile identity schema"
        );
    }
    Ok(value)
}

fn stamp_runtime_profile_identity_schema(root: &mut toml::Table) -> anyhow::Result<bool> {
    let Some(value) = root.get_mut("runtime_profiles") else {
        return Ok(false);
    };
    let profiles = value
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("runtime profiles must be a configuration table"))?;
    match profiles.get(RUNTIME_PROFILE_IDENTITY_SCHEMA) {
        Some(version) => {
            anyhow::ensure!(
                version.as_integer() == Some(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION),
                "unsupported runtime profile identity schema"
            );
            Ok(false)
        }
        None => {
            profiles.insert(
                RUNTIME_PROFILE_IDENTITY_SCHEMA.to_owned(),
                toml::Value::Integer(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION),
            );
            Ok(true)
        }
    }
}

/// Returns one validated configuration snapshot after the atomic identity migration.
pub(crate) fn migrate_camera_profile_configuration(path: &Path) -> anyhow::Result<Config> {
    let mut root = load_configuration_table(path)?;
    let secrets = load_secrets(path)?;
    let (identities, identities_changed) = assign_camera_profile_identities(&mut root, &secrets)?;
    camera_profile_identities_from_table(&root, &secrets)?;
    let profiles_changed = migrate_legacy_profile_targets(&mut root, &identities)?;
    let schema_changed = stamp_runtime_profile_identity_schema(&mut root)?;
    let config = validated_configuration_table_with_secrets(path, &root, &secrets)?;
    if identities_changed || profiles_changed || schema_changed {
        write_private_file_atomically(path, toml::to_string_pretty(&root)?.as_bytes())?;
    }
    Ok(config)
}

/// Assigns camera identities and migrates legacy IP profile targets in one write.
#[cfg(test)]
pub(crate) fn ensure_camera_profile_identities(
    path: &Path,
) -> anyhow::Result<BTreeMap<IpAddr, String>> {
    let config = migrate_camera_profile_configuration(path)?;
    config.camera_profile_identities()
}

fn migrate_legacy_profile_targets(
    root: &mut toml::Table,
    identities: &BTreeMap<IpAddr, String>,
) -> anyhow::Result<bool> {
    let Some(value) = root.get("runtime_profiles") else {
        return Ok(false);
    };
    let mut registry = runtime_profile_registry_from_configuration(value)?;
    registry.validate()?;
    let mut changed = false;
    for profile in registry.profiles.values_mut() {
        let mut rewritten = BTreeMap::new();
        let mut profile_changed = false;
        for (camera_id, overrides) in &profile.cameras {
            let next_id = camera_id.parse::<IpAddr>().map_or_else(
                |_| camera_id.clone(),
                |ip| {
                    profile_changed = true;
                    identities
                        .get(&ip)
                        .cloned()
                        .unwrap_or_else(|| format!("missing-ip:{ip}"))
                },
            );
            anyhow::ensure!(
                rewritten.insert(next_id, overrides.clone()).is_none(),
                "camera profile target migration would merge distinct overrides"
            );
        }
        if profile_changed {
            increment_profile_revision(&mut profile.revision)?;
            profile.cameras = rewritten;
            changed = true;
        }
    }
    if changed {
        increment_profile_revision(&mut registry.revision)?;
        registry.validate()?;
        root.insert(
            "runtime_profiles".to_owned(),
            runtime_profile_configuration_value(&registry)?,
        );
    }
    Ok(changed)
}

fn increment_profile_revision(revision: &mut u64) -> anyhow::Result<()> {
    *revision = revision
        .checked_add(1)
        .filter(|next| *next <= i64::MAX as u64)
        .ok_or_else(|| anyhow::anyhow!("camera profile revision is exhausted"))?;
    Ok(())
}

/// Mutates a loaded table so callers can combine identity and profile migration in one write.
pub(crate) fn assign_camera_profile_identities(
    root: &mut toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<(BTreeMap<IpAddr, String>, bool)> {
    let index = collect_camera_profile_identities(root, secrets)?;
    if index.missing.is_empty() {
        return Ok((index.identities, false));
    }
    let mut known_ids = index.known_ids.into_keys().collect::<HashSet<_>>();
    for (namespace, name) in index.missing {
        let identity = (0..3)
            .map(|_| uuid::Uuid::new_v4().to_string())
            .find(|identity| known_ids.insert(identity.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!("unable to allocate a unique camera profile identity")
            })?;
        root.get_mut(&namespace)
            .and_then(toml::Value::as_table_mut)
            .and_then(|cameras| cameras.get_mut(&name))
            .and_then(toml::Value::as_table_mut)
            .expect("validated camera table")
            .insert(
                CAMERA_PROFILE_IDENTITY.to_owned(),
                toml::Value::String(identity),
            );
    }
    Ok((
        collect_camera_profile_identities(root, secrets)?.identities,
        true,
    ))
}

struct CameraProfileIdentityIndex {
    identities: BTreeMap<IpAddr, String>,
    missing: Vec<(String, String)>,
    known_ids: HashMap<String, IpAddr>,
    ambiguous_ips: HashSet<IpAddr>,
}

fn collect_camera_profile_identities(
    root: &toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<CameraProfileIdentityIndex> {
    let mut identities = BTreeMap::new();
    let mut ambiguous_ips = HashSet::new();
    let mut seen_ips = HashSet::new();
    let mut missing = Vec::new();
    let mut known_ids = HashMap::new();
    for (namespace, value) in root {
        if !is_camera_namespace(namespace, value) {
            continue;
        }
        for (name, value) in value.as_table().expect("camera namespace table") {
            let camera = value
                .as_table()
                .ok_or_else(|| anyhow::anyhow!("camera {namespace}.{name} is not a table"))?;
            let raw_ip = camera
                .get("ip")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("camera {namespace}.{name} has no IP"))?;
            let ip = resolve_secret_references_loaded(raw_ip, secrets)?.parse::<IpAddr>()?;
            if !seen_ips.insert(ip) {
                ambiguous_ips.insert(ip);
                identities.remove(&ip);
            }
            let Some(identity) = camera_profile_identity(camera)? else {
                missing.push((namespace.clone(), name.clone()));
                continue;
            };
            anyhow::ensure!(
                known_ids.insert(identity.clone(), ip).is_none(),
                "duplicate camera profile identity"
            );
            if !ambiguous_ips.contains(&ip) {
                identities.insert(ip, identity);
            }
        }
    }
    Ok(CameraProfileIdentityIndex {
        identities,
        missing,
        known_ids,
        ambiguous_ips,
    })
}

fn reject_ambiguous_active_profile_targets(
    root: &toml::Table,
    index: &CameraProfileIdentityIndex,
) -> anyhow::Result<()> {
    let Some(value) = root.get("runtime_profiles") else {
        return Ok(());
    };
    let registry = runtime_profile_registry_from_configuration(value)?;
    let Some(profile) = registry
        .active_profile_id
        .as_ref()
        .and_then(|id| registry.profiles.get(id))
    else {
        return Ok(());
    };
    for camera_id in profile.cameras.keys() {
        let ip = camera_id
            .parse::<IpAddr>()
            .ok()
            .or_else(|| index.known_ids.get(camera_id).copied());
        anyhow::ensure!(
            !ip.is_some_and(|ip| index.ambiguous_ips.contains(&ip)),
            "active camera profile target has an ambiguous configured IP"
        );
    }
    Ok(())
}

fn camera_profile_identity(camera: &toml::Table) -> anyhow::Result<Option<String>> {
    let Some(value) = camera.get(CAMERA_PROFILE_IDENTITY) else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("camera profile identity must be a UUID string"))?;
    let identity = uuid::Uuid::parse_str(value)
        .map_err(|_| anyhow::anyhow!("camera profile identity must be a UUID"))?;
    anyhow::ensure!(
        identity.get_version_num() == 4,
        "camera profile identity must be UUID v4"
    );
    anyhow::ensure!(
        value == identity.to_string(),
        "camera profile identity must be canonical"
    );
    Ok(Some(identity.to_string()))
}

fn validate_camera_audio(config: &CameraConfig, namespace: &str, name: &str) -> anyhow::Result<()> {
    config
        .recorded_audio
        .validate()
        .map_err(|error| anyhow::anyhow!("{namespace}.{name}.recorded_audio: {error}"))?;
    config
        .live_audio
        .validate()
        .map_err(|error| anyhow::anyhow!("{namespace}.{name}.live_audio: {error}"))
}

fn validate_camera_tapo(
    config: &CameraConfig,
    secrets: &Secrets,
    namespace: &str,
    name: &str,
) -> anyhow::Result<()> {
    let Some(tapo) = config.tapo.as_ref() else {
        return Ok(());
    };
    let resolved = tapo
        .resolve_secrets(&|raw: &str| resolve_secret_references_loaded(raw, secrets))
        .map_err(|error| anyhow::anyhow!("{namespace}.{name}.tapo: {error}"))?;
    resolved
        .validate()
        .map_err(|error| anyhow::anyhow!("{namespace}.{name}.tapo: {error}"))
}

fn cameras_from_table(
    root: &toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<HashMap<String, Vec<CameraConfig>>> {
    let mut result: HashMap<String, Vec<CameraConfig>> = HashMap::new();
    let defaults = camera_defaults_from_table(root, secrets)?;

    for (namespace, ns_value) in root {
        if is_reserved_section(namespace) {
            continue;
        }

        let Some(ns_table) = ns_value.as_table() else {
            continue;
        };

        let mut cameras = Vec::new();
        for (cam_name, cam_value) in ns_table {
            let mut resolved = cam_value.clone();
            resolve_toml_secret_references(&mut resolved, secrets)?;
            let mut config: CameraConfig = resolved.try_into()?;
            config.events.validate(config.ip)?;
            validate_camera_audio(&config, namespace, cam_name)?;
            validate_camera_tapo(&config, secrets, namespace, cam_name)?;
            config.name = Some(cam_name.clone());
            if config.username.is_empty() {
                config.username.clone_from(&defaults.username);
            }
            if config.password.is_empty() {
                config.password.clone_from(&defaults.password);
            }
            let configured = cam_value
                .as_table()
                .ok_or_else(|| anyhow::anyhow!("camera {cam_name} is not a configuration table"))?;
            apply_camera_policy_defaults(&mut config, configured, &defaults);
            validate_event_recording_policy(
                config.recording_mode,
                config.event_pre_recording_duration_secs,
                config.event_recording_duration_secs,
            )?;
            cameras.push(config);
        }

        result.insert(namespace.clone(), cameras);
    }

    Ok(result)
}

fn apply_camera_policy_defaults(
    config: &mut CameraConfig,
    configured: &toml::Table,
    defaults: &CameraCredentialDefaults,
) {
    if !configured.contains_key("backend")
        && let Some(backend) = defaults.backend
    {
        config.backend = backend;
    }
    if !configured.contains_key("transport")
        && let Some(transport) = defaults.transport
    {
        config.transport = transport;
    }
    if !configured.contains_key("record_generic_motion_events")
        && let Some(value) = defaults.record_generic_motion_events
    {
        config.record_generic_motion_events = value;
    }
    if !configured.contains_key("recording_mode")
        && let Some(mode) = defaults.recording_mode
    {
        config.recording_mode = mode;
    }
    if !configured.contains_key("event_recording_duration_secs")
        && let Some(seconds) = defaults.event_recording_duration_secs
    {
        config.event_recording_duration_secs = seconds;
    }
    if !configured.contains_key("event_pre_recording_duration_secs") {
        config.event_pre_recording_duration_secs = defaults
            .event_pre_recording_duration_secs
            .unwrap_or_default();
    }
    if !configured.contains_key("event_recording_stream") {
        config.event_recording_stream = defaults.event_recording_stream.unwrap_or_default();
    }
}

/// Loads resolved shared camera credentials from `[camera_defaults]` in `config.toml`.
pub fn load_camera_defaults(path: &Path) -> anyhow::Result<CameraCredentialDefaults> {
    let text = std::fs::read_to_string(path)?;
    let root: toml::Table = toml::from_str(&text)?;
    let secrets = load_secrets(path)?;
    camera_defaults_from_table(&root, &secrets)
}

fn camera_defaults_from_table(
    root: &toml::Table,
    secrets: &Secrets,
) -> anyhow::Result<CameraCredentialDefaults> {
    let Some(defaults) = root.get("camera_defaults") else {
        return Ok(CameraCredentialDefaults::default());
    };
    let mut resolved = defaults.clone();
    resolve_toml_secret_references(&mut resolved, secrets)?;
    let defaults: CameraCredentialDefaults = resolved.try_into()?;
    validate_event_recording_policy(
        defaults.recording_mode.unwrap_or_default(),
        defaults
            .event_pre_recording_duration_secs
            .unwrap_or_default(),
        defaults
            .event_recording_duration_secs
            .unwrap_or_else(default_event_recording_duration_secs),
    )?;
    Ok(defaults)
}

fn validate_event_recording_policy(
    mode: CameraRecordingMode,
    pre: u64,
    post: u64,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        pre <= 30,
        "event pre-recording duration must be between 0 and 30 seconds"
    );
    if mode == CameraRecordingMode::EventOnly
        || (mode == CameraRecordingMode::EventBoost && pre > 0)
    {
        anyhow::ensure!(
            (1..=3600).contains(&post),
            "event recording duration must be between 1 and 3600 seconds"
        );
    }
    Ok(())
}

pub(crate) fn is_reserved_section(namespace: &str) -> bool {
    matches!(
        namespace,
        "access"
            | "sharing"
            | "reporting"
            | "usage_reporting"
            | "cloud_notifications"
            | "remote_relay"
            | "external_auth"
            | "external_identities"
            | "access_credentials"
            | "storage"
            | "battery_wake"
            | "direct_card"
            // Reserve "desktop" so KeepPeek never parses legacy `[desktop]` tables from removed
            // desktop builds as cameras.
            | "desktop"
            | "updates"
            | "mcp"
            | "server"
            | "webrtc"
            | "homekit"
            | "logging"
            | "operational_events"
            | "analytics"
            | "event_forwarder"
            | "notifications"
            | "peek_layouts"
            | "saved_event_searches"
            | "configuration_templates"
            | "runtime_profiles"
            | "isapi_callbacks"
            | "camera_ingest"
            | "camera_defaults"
            | "privacy"
            | "state_store"
            | STORAGE_MIGRATION_SECTION
    )
}

pub(crate) fn is_camera_namespace(namespace: &str, value: &toml::Value) -> bool {
    !is_reserved_section(namespace) && value.is_table()
}

fn apply_pending_storage_migration(root: &mut toml::Table) -> anyhow::Result<()> {
    let Some(value) = root.get(STORAGE_MIGRATION_SECTION).cloned() else {
        return Ok(());
    };
    let migration: StorageMigration = value.try_into()?;
    migration.apply()?;
    root.remove(STORAGE_MIGRATION_SECTION);
    Ok(())
}

fn move_directory_contents(from: &Path, to: &Path, retained: &[PathBuf]) -> anyhow::Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if !from.is_dir() {
        anyhow::bail!(
            "storage migration source {} is not a directory",
            from.display()
        );
    }
    std::fs::create_dir_all(to)?;
    let mut entries = std::fs::read_dir(from)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_unstable_by_key(|entry| entry.file_name());
    let mut retained_lock = false;
    for entry in entries {
        let source = entry.path();
        if retained.contains(&source)
            || entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".authority.lock"))
        {
            retained_lock = true;
            continue;
        }
        let destination = to.join(entry.file_name());
        move_path(&source, &destination, retained)?;
        retained_lock |= source.exists();
    }
    if retained_lock {
        return Ok(());
    }
    std::fs::remove_dir(from).or_else(|error| {
        (error.kind() == std::io::ErrorKind::NotFound)
            .then_some(())
            .ok_or(error)
    })?;
    Ok(())
}

fn move_storage_path(from: &Path, to: &Path, retained: &[PathBuf]) -> anyhow::Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if from.is_dir() {
        return move_directory_contents(from, to, retained);
    }
    let parent = to.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    move_path(from, to, retained)
}

fn move_recording_catalog_path(from: &Path, to: &Path) -> anyhow::Result<()> {
    if !from.exists() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::storage::catalog::authority::transfer_legacy(from, to)
}

fn move_path(from: &Path, to: &Path, retained: &[PathBuf]) -> anyhow::Result<()> {
    if from.is_dir() && !to.exists() {
        return move_directory_contents(from, to, retained);
    }
    if to.exists() {
        let from_metadata = std::fs::symlink_metadata(from)?;
        let to_metadata = std::fs::symlink_metadata(to)?;
        if from_metadata.is_dir() && to_metadata.is_dir() {
            return move_directory_contents(from, to, retained);
        }
        if from_metadata.is_file() && to_metadata.is_file() && files_equal(from, to)? {
            std::fs::remove_file(from)?;
            return Ok(());
        }
        anyhow::bail!(
            "storage migration destination already contains different data at {}",
            to.display()
        );
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let pending = migration_pending_path(to)?;
    if pending.exists() {
        remove_path(&pending)?;
    }
    copy_path(from, &pending)?;
    std::fs::rename(&pending, to)?;
    remove_path(from)?;
    Ok(())
}

fn migration_pending_path(destination: &Path) -> anyhow::Result<PathBuf> {
    let name = destination
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("storage migration destination has no file name"))?
        .to_string_lossy();
    Ok(destination.with_file_name(format!(".keeppeek-migration-{name}.partial")))
}

fn files_equal(left: &Path, right: &Path) -> anyhow::Result<bool> {
    use std::io::Read as _;

    let left_metadata = std::fs::metadata(left)?;
    let right_metadata = std::fs::metadata(right)?;
    if left_metadata.len() != right_metadata.len() {
        return Ok(false);
    }
    let mut left = std::fs::File::open(left)?;
    let mut right = std::fs::File::open(right)?;
    let mut left_buffer = [0u8; 64 * 1024];
    let mut right_buffer = [0u8; 64 * 1024];
    loop {
        let left_read = left.read(&mut left_buffer)?;
        let right_read = right.read(&mut right_buffer)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..left_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

fn copy_path(from: &Path, to: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(from)?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!(
            "storage migration does not follow symbolic links: {}",
            from.display()
        );
    }
    if metadata.is_file() {
        std::fs::copy(from, to)?;
        std::fs::set_permissions(to, metadata.permissions())?;
        return Ok(());
    }
    if !metadata.is_dir() {
        anyhow::bail!(
            "storage migration source {} has an unsupported file type",
            from.display()
        );
    }
    std::fs::create_dir(to)?;
    std::fs::set_permissions(to, metadata.permissions())?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        copy_path(&entry.path(), &to.join(entry.file_name()))?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

pub fn set_camera_manufacturer(
    path: &Path,
    camera_ip: IpAddr,
    manufacturer: Option<&str>,
) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let mut matches = Vec::new();

    for (namespace, namespace_value) in &root {
        if namespace == "storage" {
            continue;
        }
        let Some(cameras) = namespace_value.as_table() else {
            continue;
        };
        for (name, camera_value) in cameras {
            let matches_ip = camera_value
                .as_table()
                .and_then(|camera| camera.get("ip"))
                .and_then(toml::Value::as_str)
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                .is_some_and(|ip| ip == camera_ip);
            if matches_ip {
                matches.push((namespace.clone(), name.clone()));
            }
        }
    }

    let (namespace, name) = match matches.as_slice() {
        [(namespace, name)] => (namespace, name),
        [] => anyhow::bail!("camera {camera_ip} was not found in the configuration"),
        _ => anyhow::bail!("camera {camera_ip} appears more than once in the configuration"),
    };
    let camera = root
        .get_mut(namespace)
        .and_then(toml::Value::as_table_mut)
        .and_then(|cameras| cameras.get_mut(name))
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| anyhow::anyhow!("camera {camera_ip} is not a configuration table"))?;
    if let Some(manufacturer) = manufacturer {
        camera.insert(
            "manufacturer".to_owned(),
            toml::Value::String(manufacturer.to_owned()),
        );
    } else {
        camera.remove("manufacturer");
    }

    write_private_file_atomically(path, toml::to_string_pretty(&root)?.as_bytes())?;
    Ok(())
}

pub fn upsert_camera(path: &Path, config: &CameraConfig) -> anyhow::Result<String> {
    upsert_camera_with_options(path, config, false, None)
}

pub(crate) fn upsert_camera_with_options(
    path: &Path,
    config: &CameraConfig,
    replace_events: bool,
    rename_to: Option<&str>,
) -> anyhow::Result<String> {
    validate_event_recording_policy(
        config.recording_mode,
        config.event_pre_recording_duration_secs,
        config.event_recording_duration_secs,
    )?;
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let secrets = load_secrets(path)?;
    let defaults = camera_defaults_from_table(&root, &secrets)?;
    let existing = camera_locations(&root, config.ip)?;
    let (namespace, name) = if let Some((namespace, old_name)) = existing {
        if let Some(requested) = rename_to.map(str::trim).filter(|v| !v.is_empty())
            && requested != old_name
        {
            if requested.chars().any(char::is_control) {
                anyhow::bail!("camera name must contain printable text");
            }
            let cameras = root
                .get_mut(&namespace)
                .and_then(toml::Value::as_table_mut)
                .ok_or_else(|| anyhow::anyhow!("{namespace} is not a configuration table"))?;
            if cameras.contains_key(requested) {
                anyhow::bail!("camera name '{requested}' already exists in [{namespace}]");
            }
            if let Some(table) = cameras.remove(&old_name) {
                cameras.insert(requested.to_owned(), table);
            }
            (namespace, requested.to_owned())
        } else {
            (namespace, old_name)
        }
    } else {
        let cameras = root
            .entry("cameras".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("cameras is not a configuration table"))?;
        let name = unique_camera_key(cameras, config);
        cameras.insert(name.clone(), toml::Value::Table(toml::Table::new()));
        ("cameras".to_owned(), name)
    };
    validate_camera_audio(config, &namespace, &name)?;
    validate_camera_tapo(config, &secrets, &namespace, &name)?;
    let camera = root
        .get_mut(&namespace)
        .and_then(toml::Value::as_table_mut)
        .and_then(|cameras| cameras.get_mut(&name))
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| anyhow::anyhow!("camera {} is not a configuration table", config.ip))?;
    let original = camera.clone();
    let profile_identity =
        camera_profile_identity(&original)?.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    for key in MANAGED_CAMERA_KEYS {
        camera.remove(*key);
    }
    if replace_events {
        camera.remove("events");
    }
    set_camera_credential(
        camera,
        &original,
        "username",
        &config.username,
        &defaults.username,
        &secrets,
    )?;
    set_camera_credential(
        camera,
        &original,
        "password",
        &config.password,
        &defaults.password,
        &secrets,
    )?;
    merge_camera_fields(
        camera,
        &original,
        config,
        &defaults,
        &secrets,
        replace_events,
    )?;

    camera.insert(
        CAMERA_PROFILE_IDENTITY.to_owned(),
        toml::Value::String(profile_identity),
    );
    camera_profile_identities_from_table(&root, &secrets)?;

    write_private_file_atomically(path, toml::to_string_pretty(&root)?.as_bytes())?;
    Ok(name)
}

fn merge_camera_fields(
    camera: &mut toml::Table,
    original: &toml::Table,
    config: &CameraConfig,
    defaults: &CameraCredentialDefaults,
    secrets: &Secrets,
    replace_events: bool,
) -> anyhow::Result<()> {
    let serialized: toml::Table = toml::Value::try_from(config)?
        .as_table()
        .cloned()
        .unwrap_or_default();
    for (key, value) in serialized {
        if !matches!(key.as_str(), "name" | "username" | "password") {
            if !original.contains_key(&key) && camera_policy_matches_default(&key, config, defaults)
            {
                continue;
            }
            // This numeric table is a replacement. Omitted stream keys restore inheritance.
            let value = if matches!(key.as_str(), "recorded_audio" | "live_audio") {
                value
            } else if key == "tapo" || (key == "events" && replace_events) {
                preserve_tapo_secret_references(original.get(&key), value, secrets)?
            } else {
                preserve_secret_reference(original.get(&key), value, secrets)?
            };
            camera.insert(key, value);
        }
    }

    Ok(())
}

fn camera_policy_matches_default(
    key: &str,
    config: &CameraConfig,
    defaults: &CameraCredentialDefaults,
) -> bool {
    match key {
        "backend" => config.backend == defaults.backend.unwrap_or_default(),
        "transport" => config.transport == defaults.transport.unwrap_or_default(),
        "record_generic_motion_events" => {
            config.record_generic_motion_events
                == defaults.record_generic_motion_events.unwrap_or_default()
        }
        "recording_mode" => config.recording_mode == defaults.recording_mode.unwrap_or_default(),
        "event_pre_recording_duration_secs" => {
            config.event_pre_recording_duration_secs
                == defaults
                    .event_pre_recording_duration_secs
                    .unwrap_or_default()
        }
        "event_recording_stream" => {
            config.event_recording_stream == defaults.event_recording_stream.unwrap_or_default()
        }
        "event_recording_duration_secs" => {
            config.event_recording_duration_secs
                == defaults
                    .event_recording_duration_secs
                    .unwrap_or_else(default_event_recording_duration_secs)
        }
        _ => false,
    }
}

fn set_camera_credential(
    camera: &mut toml::Table,
    original: &toml::Table,
    key: &str,
    next: &str,
    default: &str,
    secrets: &Secrets,
) -> anyhow::Result<()> {
    if let Some(existing) = original.get(key).and_then(toml::Value::as_str)
        && contains_secret_reference(existing)
        && resolve_secret_references_loaded(existing, secrets)? == next
    {
        camera.insert(key.to_owned(), toml::Value::String(existing.to_owned()));
        return Ok(());
    }
    if next.is_empty() || next == default {
        camera.remove(key);
    } else {
        camera.insert(key.to_owned(), toml::Value::String(next.to_owned()));
    }
    Ok(())
}

fn preserve_tapo_secret_references(
    existing: Option<&toml::Value>,
    next: toml::Value,
    secrets: &Secrets,
) -> anyhow::Result<toml::Value> {
    match (existing.and_then(toml::Value::as_table), next) {
        (Some(existing), toml::Value::Table(next_table)) => {
            let mut updated = toml::Table::new();
            for (key, value) in next_table {
                let preserved = preserve_secret_reference(existing.get(&key), value, secrets)?;
                updated.insert(key, preserved);
            }
            Ok(toml::Value::Table(updated))
        }
        (_, other) => Ok(other),
    }
}

fn preserve_secret_reference(
    existing: Option<&toml::Value>,
    next: toml::Value,
    secrets: &Secrets,
) -> anyhow::Result<toml::Value> {
    match (existing, next) {
        (Some(toml::Value::Table(existing)), toml::Value::Table(next)) => {
            let mut preserved = existing.clone();
            for (key, value) in next {
                let value = preserve_secret_reference(existing.get(&key), value, secrets)?;
                preserved.insert(key, value);
            }
            Ok(toml::Value::Table(preserved))
        }
        (Some(toml::Value::Array(existing)), toml::Value::Array(next)) => {
            let preserved = next
                .into_iter()
                .enumerate()
                .map(|(index, value)| {
                    preserve_secret_reference(existing.get(index), value, secrets)
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            Ok(toml::Value::Array(preserved))
        }
        (Some(toml::Value::String(existing)), toml::Value::String(next))
            if contains_secret_reference(existing)
                && resolve_secret_references_loaded(existing, secrets)? == next =>
        {
            Ok(toml::Value::String(existing.clone()))
        }
        (_, next) => Ok(next),
    }
}

pub fn remove_camera(path: &Path, camera_ip: IpAddr) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut root: toml::Table = toml::from_str(&text)?;
    let Some((namespace, name)) = camera_locations(&root, camera_ip)? else {
        anyhow::bail!("camera {camera_ip} was not found in the configuration");
    };
    root.get_mut(&namespace)
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| anyhow::anyhow!("camera namespace {namespace} is not a table"))?
        .remove(&name);
    if let Some(sources) = root
        .get_mut("isapi_callbacks")
        .and_then(|value| value.get_mut("sources"))
        .and_then(toml::Value::as_array_mut)
    {
        sources.retain(|source| {
            source
                .get("ip")
                .and_then(toml::Value::as_str)
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                != Some(camera_ip)
        });
        if sources.is_empty() {
            root.remove("isapi_callbacks");
        }
    }
    crate::camera_ingest::remove_camera_source(&mut root, camera_ip);
    write_private_file_atomically(path, toml::to_string_pretty(&root)?.as_bytes())?;
    Ok(())
}

/// Returns a raw camera secret reference for API display, or the resolved value.
pub fn camera_reference_or_value(
    path: &Path,
    camera_ip: IpAddr,
    key: &str,
    resolved: &str,
) -> anyhow::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let root: toml::Table = toml::from_str(&text)?;
    let Some((namespace, name)) = camera_locations(&root, camera_ip)? else {
        return Ok(resolved.to_owned());
    };
    Ok(root
        .get(&namespace)
        .and_then(toml::Value::as_table)
        .and_then(|cameras| cameras.get(&name))
        .and_then(toml::Value::as_table)
        .and_then(|camera| camera.get(key))
        .and_then(toml::Value::as_str)
        .filter(|value| contains_secret_reference(value))
        .unwrap_or(resolved)
        .to_owned())
}

fn camera_locations(
    root: &toml::Table,
    camera_ip: IpAddr,
) -> anyhow::Result<Option<(String, String)>> {
    let mut matches = Vec::new();
    for (namespace, namespace_value) in root {
        if namespace == "storage" {
            continue;
        }
        let Some(cameras) = namespace_value.as_table() else {
            continue;
        };
        for (name, camera_value) in cameras {
            let matches_ip = camera_value
                .as_table()
                .and_then(|camera| camera.get("ip"))
                .and_then(toml::Value::as_str)
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                .is_some_and(|ip| ip == camera_ip);
            if matches_ip {
                matches.push((namespace.clone(), name.clone()));
            }
        }
    }
    match matches.as_slice() {
        [(namespace, name)] => Ok(Some((namespace.clone(), name.clone()))),
        [] => Ok(None),
        _ => anyhow::bail!("camera {camera_ip} appears more than once in the configuration"),
    }
}

fn unique_camera_key(cameras: &toml::Table, config: &CameraConfig) -> String {
    let base = config
        .name
        .as_deref()
        .or_else(|| config.display_name())
        .map(sanitize_camera_key)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("camera_{}", config.ip.to_string().replace(['.', ':'], "_")));
    if !cameras.contains_key(&base) {
        return base;
    }
    for suffix in 2.. {
        let name = format!("{base}_{suffix}");
        if !cameras.contains_key(&name) {
            return name;
        }
    }
    unreachable!("numeric camera key suffixes are unbounded")
}

fn sanitize_camera_key(name: &str) -> String {
    let key = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>();
    key.trim_matches('_').to_owned()
}

pub(crate) fn write_private_file_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let filename = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("config");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".{filename}.{unique}.tmp"));
    #[cfg(not(unix))]
    let permissions = std::fs::metadata(path)
        .ok()
        .map(|metadata| metadata.permissions());

    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    #[cfg(not(unix))]
    if let Some(permissions) = permissions {
        std::fs::set_permissions(&temporary, permissions)?;
    }
    drop(file);
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            Win32::Storage::FileSystem::{
                MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
            },
            core::PCWSTR,
        };

        let destination = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let source = temporary
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        unsafe {
            MoveFileExW(
                PCWSTR(source.as_ptr()),
                PCWSTR(destination.as_ptr()),
                MOVE_FILE_FLAGS(MOVEFILE_REPLACE_EXISTING.0 | MOVEFILE_WRITE_THROUGH.0),
            )
        }
        .map_err(std::io::Error::other)
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(temporary, path)?;
        std::fs::File::open(parent)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::{CameraProfileOverride, RuntimeProfile};
    use crate::storage::{CatalogRecording, RecordingCatalog};

    #[test]
    fn camera_profile_identity_survives_ip_edit_but_not_delete_and_readd() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-identity-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            b"[cameras.front]\nip = '192.0.2.10'\npassword = '{secret:PW}'\ncustom_option = 'preserved'\n",
        )
        .unwrap();
        write_private_file(&secrets_path(&path), b"PW = 'test-password'\n").unwrap();
        let first = ensure_camera_profile_identities(&path).unwrap();
        let original = first[&"192.0.2.10".parse().unwrap()].clone();
        assert_eq!(
            uuid::Uuid::parse_str(&original).unwrap().get_version_num(),
            4
        );
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(ensure_camera_profile_identities(&path).unwrap(), first);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(String::from_utf8(bytes).unwrap().contains("{secret:PW}"));

        let mut root = load_configuration_table(&path).unwrap();
        root.get_mut("cameras")
            .unwrap()
            .get_mut("front")
            .unwrap()
            .as_table_mut()
            .unwrap()
            .insert(
                "ip".to_owned(),
                toml::Value::String("192.0.2.11".to_owned()),
            );
        write_private_file_atomically(&path, toml::to_string_pretty(&root).unwrap().as_bytes())
            .unwrap();
        let edited = load_camera_profile_identities(&path).unwrap();
        assert_eq!(edited[&"192.0.2.11".parse().unwrap()], original);
        assert!(!edited.contains_key(&"192.0.2.10".parse().unwrap()));

        remove_camera(&path, "192.0.2.11".parse().unwrap()).unwrap();
        let replacement: CameraConfig = toml::from_str("ip = '192.0.2.11'").unwrap();
        upsert_camera(&path, &replacement).unwrap();
        let after_readd = load_camera_profile_identities(&path).unwrap();
        assert_ne!(after_readd[&"192.0.2.11".parse().unwrap()], original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn secret_backed_camera_ip_uses_one_identity_and_camera_snapshot() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-secret-ip-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let mut root: toml::Table =
            toml::from_str("[cameras.front]\nip = '{secret:CAMERA_IP}'\n").unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: 1,
                active_profile_id: Some("away".to_owned()),
                profiles: BTreeMap::from([(
                    "away".to_owned(),
                    RuntimeProfile {
                        id: "away".to_owned(),
                        name: "Away".to_owned(),
                        revision: 1,
                        cameras: BTreeMap::from([(
                            "192.0.2.10".to_owned(),
                            CameraProfileOverride {
                                notifications_suppressed: Some(true),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        write_private_file(&secrets_path(&path), b"CAMERA_IP = '192.0.2.10'\n").unwrap();

        let migrated = migrate_camera_profile_configuration(&path).unwrap();
        let original_ip: IpAddr = "192.0.2.10".parse().unwrap();
        let identity = migrated.camera_profile_identities().unwrap()[&original_ip].clone();
        assert!(
            migrated.runtime_profiles.profiles["away"]
                .cameras
                .contains_key(&identity)
        );
        assert_eq!(
            migrated.camera_configurations().unwrap()["cameras"][0].ip,
            original_ip
        );
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(persisted.contains("{secret:CAMERA_IP}"));
        assert!(!persisted.contains("192.0.2.10"));

        write_private_file_atomically(&secrets_path(&path), b"CAMERA_IP = '192.0.2.11'\n").unwrap();
        assert_eq!(
            migrated.camera_profile_identities().unwrap()[&original_ip],
            identity
        );
        assert_eq!(
            migrated.camera_configurations().unwrap()["cameras"][0].ip,
            original_ip
        );
        let reloaded = load_config(&path).unwrap();
        let changed_ip: IpAddr = "192.0.2.11".parse().unwrap();
        assert_eq!(
            reloaded.camera_profile_identities().unwrap()[&changed_ip],
            identity
        );
        assert_eq!(
            reloaded.camera_configurations().unwrap()["cameras"][0].ip,
            changed_ip
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_profile_identity_rejects_invalid_or_duplicate_uuid_without_rewrite() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-invalid-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let invalid = b"[cameras.front]\nip = '192.0.2.10'\nprofile_identity = 'not-a-uuid'\n";
        write_private_file(&path, invalid).unwrap();
        assert!(ensure_camera_profile_identities(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), invalid);

        let duplicate = b"[cameras.front]\nip = '192.0.2.10'\nprofile_identity = '00000000-0000-4000-8000-000000000001'\n[cameras.back]\nip = '192.0.2.11'\nprofile_identity = '00000000-0000-4000-8000-000000000001'\n";
        write_private_file(&path, duplicate).unwrap();
        assert!(ensure_camera_profile_identities(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), duplicate);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn duplicate_camera_ips_are_omitted_from_profile_identity_index() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-ambiguous-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let mut root: toml::Table = toml::from_str(
            "[cameras.front]\nip = '192.0.2.10'\n[cameras.back]\nip = '192.0.2.10'\n",
        )
        .unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: 1,
                active_profile_id: None,
                profiles: BTreeMap::from([(
                    "away".to_owned(),
                    RuntimeProfile {
                        id: "away".to_owned(),
                        name: "Away".to_owned(),
                        revision: 1,
                        cameras: BTreeMap::from([(
                            "192.0.2.10".to_owned(),
                            CameraProfileOverride {
                                notifications_suppressed: Some(true),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        assert!(ensure_camera_profile_identities(&path).unwrap().is_empty());
        let root = load_configuration_table(&path).unwrap();
        assert_ne!(
            root["cameras"]["front"][CAMERA_PROFILE_IDENTITY],
            root["cameras"]["back"][CAMERA_PROFILE_IDENTITY]
        );
        assert!(
            load_config(&path).unwrap().runtime_profiles.profiles["away"]
                .cameras
                .contains_key("missing-ip:192.0.2.10")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn active_legacy_target_at_ambiguous_ip_fails_before_migration_write() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-ambiguous-active-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let mut root: toml::Table = toml::from_str(
            "[cameras.front]\nip = '192.0.2.10'\n[cameras.back]\nip = '192.0.2.10'\n",
        )
        .unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: 1,
                active_profile_id: Some("private".to_owned()),
                profiles: BTreeMap::from([(
                    "private".to_owned(),
                    RuntimeProfile {
                        id: "private".to_owned(),
                        name: "Private".to_owned(),
                        revision: 1,
                        cameras: BTreeMap::from([(
                            "192.0.2.10".to_owned(),
                            CameraProfileOverride {
                                privacy_enforced: Some(true),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(ensure_camera_profile_identities(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn active_stable_target_at_ambiguous_ip_is_rejected_on_read() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-ambiguous-stable-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let identity = uuid::Uuid::new_v4().to_string();
        let mut root: toml::Table = toml::from_str(&format!(
            "[cameras.front]\nip = '192.0.2.10'\nprofile_identity = '{identity}'\n[cameras.back]\nip = '192.0.2.10'\n"
        ))
        .unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: 1,
                active_profile_id: Some("private".to_owned()),
                profiles: BTreeMap::from([(
                    "private".to_owned(),
                    RuntimeProfile {
                        id: "private".to_owned(),
                        name: "Private".to_owned(),
                        revision: 1,
                        cameras: BTreeMap::from([(
                            identity,
                            CameraProfileOverride {
                                privacy_enforced: Some(true),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        assert!(load_camera_profile_identities(&path).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_profile_targets_migrate_once_and_never_bind_to_readded_ips() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-migration-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let mut root: toml::Table = toml::from_str("[cameras.front]\nip = '192.0.2.10'\n").unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: 7,
                active_profile_id: Some("away".to_owned()),
                profiles: BTreeMap::from([(
                    "away".to_owned(),
                    RuntimeProfile {
                        id: "away".to_owned(),
                        name: "Away".to_owned(),
                        revision: 3,
                        cameras: BTreeMap::from([
                            (
                                "192.0.2.10".to_owned(),
                                CameraProfileOverride {
                                    notifications_suppressed: Some(true),
                                    ..CameraProfileOverride::default()
                                },
                            ),
                            (
                                "192.0.2.11".to_owned(),
                                CameraProfileOverride {
                                    notifications_suppressed: Some(true),
                                    ..CameraProfileOverride::default()
                                },
                            ),
                        ]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        let first = ensure_camera_profile_identities(&path).unwrap();
        let original_id = first[&"192.0.2.10".parse().unwrap()].clone();
        let migrated = load_config(&path).unwrap().runtime_profiles;
        assert_eq!(migrated.revision, 8);
        assert_eq!(migrated.profiles["away"].revision, 4);
        assert!(migrated.profiles["away"].cameras.contains_key(&original_id));
        let stored = load_configuration_table(&path).unwrap();
        assert_eq!(
            stored["runtime_profiles"][RUNTIME_PROFILE_IDENTITY_SCHEMA].as_integer(),
            Some(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION)
        );
        assert!(
            stored["runtime_profiles"]
                .clone()
                .try_into::<crate::profiles::ProfileRegistry>()
                .is_err()
        );
        assert_eq!(
            runtime_profile_registry_from_configuration(&stored["runtime_profiles"]).unwrap(),
            migrated
        );
        assert!(
            migrated.profiles["away"]
                .cameras
                .contains_key("missing-ip:192.0.2.11")
        );
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(ensure_camera_profile_identities(&path).unwrap(), first);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        remove_camera(&path, "192.0.2.10".parse().unwrap()).unwrap();
        for ip in ["192.0.2.10", "192.0.2.11"] {
            let replacement: CameraConfig = toml::from_str(&format!("ip = '{ip}'")).unwrap();
            upsert_camera(&path, &replacement).unwrap();
        }
        let after_readd = ensure_camera_profile_identities(&path).unwrap();
        assert_ne!(after_readd[&"192.0.2.10".parse().unwrap()], original_id);
        assert_eq!(load_config(&path).unwrap().runtime_profiles, migrated);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unknown_runtime_profile_identity_schema_keeps_original_file() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-profile-identity-schema-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let original = b"[runtime_profiles]\nidentity_schema = 2\nrevision = 1\n[runtime_profiles.profiles]\n[cameras.front]\nip = '192.0.2.10'\n";
        write_private_file(&path, original).unwrap();
        let error = migrate_camera_profile_configuration(&path).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("unsupported runtime profile identity schema")
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ordinary_configuration_load_keeps_the_rollback_guard() {
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = base.canonicalize().unwrap();
        let directory = base.join(format!(
            "keeppeek-profile-identity-load-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let original =
            b"[runtime_profiles]\nidentity_schema = 1\nrevision = 1\n[runtime_profiles.profiles]\n";
        write_private_file(&path, original).unwrap();
        let (config, _) = load_from_path(path.clone()).unwrap();
        assert_eq!(config.runtime_profiles.revision, 1);
        let stored = load_configuration_table(&path).unwrap();
        assert_eq!(
            stored["runtime_profiles"][RUNTIME_PROFILE_IDENTITY_SCHEMA].as_integer(),
            Some(RUNTIME_PROFILE_IDENTITY_SCHEMA_VERSION)
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_profile_migration_revision_overflow_keeps_original_file() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-profile-overflow-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let mut root: toml::Table = toml::from_str("[cameras.front]\nip = '192.0.2.10'\n").unwrap();
        root.insert(
            "runtime_profiles".to_owned(),
            toml::Value::try_from(crate::profiles::ProfileRegistry {
                revision: i64::MAX as u64,
                active_profile_id: None,
                profiles: BTreeMap::from([(
                    "away".to_owned(),
                    RuntimeProfile {
                        id: "away".to_owned(),
                        name: "Away".to_owned(),
                        revision: 1,
                        cameras: BTreeMap::from([(
                            "192.0.2.10".to_owned(),
                            CameraProfileOverride {
                                notifications_suppressed: Some(true),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            })
            .unwrap(),
        );
        write_private_file(&path, toml::to_string_pretty(&root).unwrap().as_bytes()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let error = ensure_camera_profile_identities(&path).unwrap_err();
        assert!(error.to_string().contains("revision is exhausted"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn runtime_profile_registry_round_trips_through_the_configuration_writer() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-runtime-profile-config-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        let config = Config {
            runtime_profiles: crate::profiles::ProfileRegistry {
                revision: 2,
                active_profile_id: Some("away".to_owned()),
                profiles: BTreeMap::from([(
                    "away".to_owned(),
                    RuntimeProfile {
                        id: "away".to_owned(),
                        name: "Away".to_owned(),
                        revision: 2,
                        cameras: BTreeMap::from([(
                            "front-door".to_owned(),
                            CameraProfileOverride {
                                recording_mode: Some(CameraRecordingMode::EventOnly),
                                ..CameraProfileOverride::default()
                            },
                        )]),
                    },
                )]),
            },
            ..Config::default()
        };
        let root: toml::Table = toml::Value::try_from(&config)
            .unwrap()
            .as_table()
            .unwrap()
            .clone();

        write_configuration_table(&path, &root).unwrap();
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.runtime_profiles, config.runtime_profiles);

        let mut invalid = root;
        invalid
            .get_mut("runtime_profiles")
            .unwrap()
            .as_table_mut()
            .unwrap()
            .insert(
                "active_profile_id".to_owned(),
                toml::Value::String("missing".to_owned()),
            );
        write_private_file(&path, toml::to_string(&invalid).unwrap().as_bytes()).unwrap();
        assert!(load_config(&path).is_err());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn operational_event_policy_resolves_camera_override_and_validates_order() {
        let config: Config = toml::from_str(
            r#"
                [operational_events]
                warning_hold_down_secs = 10
                outage_hold_down_secs = 30
                recovery_debounce_secs = 5

                [operational_events.cameras.front-door]
                warning_hold_down_secs = 2
                record_short_flaps = true
            "#,
        )
        .unwrap();
        config.operational_events.validate().unwrap();
        let policy = config
            .operational_events
            .policy_for("front-door", "192.0.2.10");
        assert_eq!(policy.warning_hold_down, Duration::from_secs(2));
        assert_eq!(policy.outage_hold_down, Duration::from_secs(30));
        assert_eq!(policy.recovery_debounce, Duration::from_secs(5));
        assert!(policy.record_short_flaps);

        let invalid: OperationalEventsConfig =
            toml::from_str("warning_hold_down_secs = 31\noutage_hold_down_secs = 30").unwrap();
        assert!(invalid.validate().is_err());
    }

    fn create_migration_catalog(catalog_path: &Path, recording_path: &Path) {
        let catalog = RecordingCatalog::open(catalog_path).unwrap();
        let handle = catalog.handle();
        handle
            .upsert_recording(CatalogRecording {
                id: "migration-recording".to_owned(),
                stream_id: "front_gate/main".to_owned(),
                source_id: Some("front_gate".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(2_000),
                path: recording_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: true,
            })
            .unwrap();
        handle
            .update_recording_path("migration-recording", recording_path, true)
            .unwrap();
        drop(handle);
        catalog.shutdown();
    }

    fn assert_migrated_catalog_path(catalog_path: &Path, expected_path: &Path) {
        let catalog = RecordingCatalog::open(catalog_path).unwrap();
        let handle = catalog.handle();
        let candidate = handle.claim_cleanup_candidate().unwrap().unwrap();
        assert_eq!(candidate.path, expected_path);
        drop(handle);
        catalog.shutdown();
    }

    #[test]
    fn battery_wake_config_is_not_treated_as_camera_configuration() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-battery-wake-config-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [battery_wake]
                enabled = true
                bind = "192.0.2.1"
                middleman_port = 9999
                register_port = 58200
                heartbeat_secs = 20
                stale_after_secs = 80

                [cameras.battery]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
                uid = "BATTERYCAMERA0001"
                backend = "reo-proto"
                transport = "udp"
            "#,
        )
        .unwrap();

        let config: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        config.battery_wake.validate().unwrap();
        let cameras = load_cameras(&path).unwrap();
        assert_eq!(cameras.len(), 1);
        assert_eq!(cameras["cameras"].len(), 1);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn access_config_is_not_treated_as_camera_configuration() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-access-config-{}", uuid::Uuid::new_v4()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [access]
                local_networks = ["127.0.0.0/8", "192.168.1.0/24"]
                trusted_proxies = ["127.0.0.1/32"]
                require_secure_remote = true
                failed_authentication_limit = 5
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        assert!(cameras.is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn operational_event_config_is_not_treated_as_camera_configuration() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-operational-event-config-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [operational_events]
                warning_hold_down_secs = 15
                outage_hold_down_secs = 60
                recovery_debounce_secs = 10

                [operational_events.cameras]

                [cameras.front]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        assert_eq!(cameras.len(), 1);
        assert_eq!(cameras["cameras"].len(), 1);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn homekit_config_is_not_treated_as_camera_configuration() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-homekit-config-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [homekit]
                enabled = true
                bind = "0.0.0.0"
                name = "KeepPeek"
                port = 32010

                [cameras.front]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        assert_eq!(cameras.len(), 1);
        assert_eq!(cameras["cameras"].len(), 1);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn service_logging_config_is_not_treated_as_camera_configuration() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-service-logging-config-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [logging]
                service = "event_log"

                [cameras.front]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        let config: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(config.logging.service, ServiceLogDestination::EventLog);
        let cameras = load_cameras(&path).unwrap();
        assert_eq!(cameras.len(), 1);
        assert_eq!(cameras["cameras"].len(), 1);

        std::fs::remove_dir_all(directory).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only() {
        use std::{
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-private-file-{}-{unique}",
            std::process::id()
        ));
        let path = directory.join("config.toml");

        write_private_file(&path, b"host = 'localhost'").unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_event_policy_survives_loading() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-event-policy-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [cameras.front]
                ip = "192.0.2.10"

                [cameras.front.events]
                mode = "onvif-pullpoint"
                metadata_stream = "disabled"
                event_service_url = "http://192.0.2.10/onvif/events"
                source_tokens = ["channel-1"]
                snapshots = false
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        let serialized = toml::Value::try_from(&cameras["cameras"][0]).unwrap();
        std::fs::remove_dir_all(directory).unwrap();

        assert_eq!(
            serialized
                .get("events")
                .and_then(|events| events.get("mode")),
            Some(&toml::Value::String("onvif-pullpoint".to_owned()))
        );
    }

    #[test]
    fn camera_event_policy_rejects_foreign_url_on_load() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-event-policy-invalid-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [cameras.front]
                ip = "192.0.2.10"

                [cameras.front.events]
                event_service_url = "http://198.51.100.20/private-event-path"
            "#,
        )
        .unwrap();

        let result = load_cameras(&path);
        std::fs::remove_dir_all(directory).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(error.contains("event"));
        assert!(!error.contains("private-event-path"));
    }

    #[test]
    fn camera_event_policy_upsert_preserves_nested_secret_references() {
        let (path, expected) = camera_event_policy_fixture();
        let mut camera = load_cameras(&path).unwrap()["cameras"][0].clone();
        camera.display_name = Some("Front entrance".to_owned());
        upsert_camera(&path, &camera).unwrap();
        let saved = load_configuration_table(&path).unwrap();
        let reloaded = load_cameras(&path).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

        assert_eq!(saved["cameras"]["front"]["events"], expected);
        assert_eq!(reloaded["cameras"][0].events, camera.events);
        let persisted = toml::to_string(&saved).unwrap();
        assert!(!persisted.contains("private-event-path"));
        assert!(!persisted.contains("private-channel-token"));
    }

    #[test]
    fn camera_event_policy_legacy_upsert_preserves_saved_policy() {
        let (path, expected) = camera_event_policy_fixture();
        let legacy: CameraConfig =
            toml::from_str("ip = '192.0.2.10'\ndisplay_name = 'Updated by API'").unwrap();
        upsert_camera(&path, &legacy).unwrap();
        let saved = load_configuration_table(&path).unwrap();
        let reloaded = load_cameras(&path).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

        assert_eq!(saved["cameras"]["front"]["events"], expected);
        assert_eq!(
            reloaded["cameras"][0].display_name(),
            Some("Updated by API")
        );
        assert_eq!(
            reloaded["cameras"][0].events.mode,
            crate::cameras::events::EventMode::Vendor
        );
    }

    fn camera_event_policy_fixture() -> (PathBuf, toml::Value) {
        let path = std::env::temp_dir()
            .join(format!(
                "keeppeek-camera-event-upsert-{}",
                uuid::Uuid::new_v4()
            ))
            .join("config.toml");
        let text = r#"
            [cameras.front]
            ip = "192.0.2.10"

            [cameras.front.events]
            mode = "vendor"
            metadata_stream = "enabled"
            event_service_url = "http://192.0.2.10/{secret:ISSUE96_EVENT_PATH|url}"
            source_tokens = ["{secret:ISSUE96_SOURCE_TOKEN}", "channel-2"]
            include_topics = ["{http://www.onvif.org/ver10/topics}VideoSource/MotionAlarm"]
            exclude_topics = []
            snapshots = false
        "#;
        write_private_file(&path, text.as_bytes()).unwrap();
        write_private_file(
            &secrets_path(&path),
            b"ISSUE96_EVENT_PATH = 'private-event-path'\nISSUE96_SOURCE_TOKEN = 'private-channel-token'",
        )
        .unwrap();
        let root: toml::Table = toml::from_str(text).unwrap();
        (path, root["cameras"]["front"]["events"].clone())
    }

    #[test]
    fn camera_profile_defaults_to_auto_backend_and_tcp_transport() {
        let config: CameraConfig = toml::from_str(
            r#"
                ip = "192.168.1.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        assert_eq!(config.backend, CameraBackend::Auto);
        assert_eq!(config.transport, CameraTransport::Tcp);
        assert_eq!(config.http_port, None);
        assert_eq!(config.uid, None);
    }

    #[test]
    fn camera_config_debug_output_is_redacted() {
        let config: CameraConfig = toml::from_str(
            r#"
                ip = "192.168.1.10"
                username = "operator"
                password = "camera-password"
                main_rtsp_url = "rtsp://private-camera.internal/main"
                uid = "PRIVATE-CAMERA-UID"
            "#,
        )
        .unwrap();

        let debug = format!("{config:?}");

        assert!(debug.contains("username_configured: true"));
        assert!(debug.contains("password_configured: true"));
        assert!(!debug.contains("operator"));
        assert!(!debug.contains("camera-password"));
        assert!(!debug.contains("private-camera.internal"));
        assert!(!debug.contains("PRIVATE-CAMERA-UID"));
    }

    #[test]
    fn camera_credentials_resolve_from_defaults_and_camera_references() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-secrets-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [camera_defaults]
                username = "{secret:CAMERA_USERNAME}"
                password = "{secret:CAMERA_PASSWORD}"

                [cameras.front]
                ip = "192.0.2.10"
                password = "{secret:FRONT_CAMERA_PASSWORD}"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            br#"
                CAMERA_USERNAME = "default-user"
                CAMERA_PASSWORD = "default-password"
                FRONT_CAMERA_PASSWORD = " specific password "
                HOME_ASSISTANT_TOKEN = "integration-token"
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        let camera = &cameras["cameras"][0];
        assert_eq!(camera.username, "default-user");
        assert_eq!(camera.password, " specific password ");
        let secrets = load_secrets(&path).unwrap();
        assert_eq!(
            secrets.0.get("HOME_ASSISTANT_TOKEN").map(String::as_str),
            Some("integration-token")
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pre_recording_configuration_inherits_round_trips_and_rejects_invalid_values() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-preroll-config-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        let text = r#"
            [camera_defaults]
            event_pre_recording_duration_secs = 12
            event_recording_stream = "sub"
            [cameras.front]
            ip = "192.0.2.10"
            username = "user"
            password = "password"
            recording_mode = "event-only"
            [cameras.back]
            ip = "192.0.2.11"
            username = "user"
            password = "password"
            event_pre_recording_duration_secs = 0
            event_recording_stream = "main"
        "#;
        write_private_file(&path, text.as_bytes()).unwrap();
        let cameras = load_cameras(&path).unwrap();
        let front = cameras["cameras"]
            .iter()
            .find(|camera| camera.ip.to_string() == "192.0.2.10")
            .unwrap();
        let back = cameras["cameras"]
            .iter()
            .find(|camera| camera.ip.to_string() == "192.0.2.11")
            .unwrap();
        assert_eq!(front.event_pre_recording_duration_secs, 12);
        assert_eq!(front.event_recording_stream, EventRecordingStream::Sub);
        assert_eq!(front.recording_mode, CameraRecordingMode::EventOnly);
        assert_eq!(back.event_pre_recording_duration_secs, 0);
        assert_eq!(back.event_recording_stream, EventRecordingStream::Main);
        let roundtrip: CameraConfig = toml::from_str(&toml::to_string(front).unwrap()).unwrap();
        assert_eq!(roundtrip.event_pre_recording_duration_secs, 12);
        assert_eq!(roundtrip.event_recording_stream, EventRecordingStream::Sub);
        for invalid in [
            text.replace("= 12", "= 31"),
            text.replace("= 12", "= -1"),
            text.replace("= \"sub\"", "= \"invalid\""),
        ] {
            write_private_file(&path, invalid.as_bytes()).unwrap();
            assert!(load_cameras(&path).is_err());
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pre_recording_storage_budgets_have_compatible_defaults_and_validate() {
        let original: StorageToml = toml::from_str("").unwrap();
        assert_eq!(original.pre_recording_stream_max_bytes, 67_108_864);
        assert_eq!(original.pre_recording_global_max_bytes, 268_435_456);
        assert!(original.validate_safety_thresholds().is_ok());
        for (stream, global) in [(0, 100), (100, 0), (101, 100), (1, u64::MAX)] {
            let storage = StorageToml {
                pre_recording_stream_max_bytes: stream,
                pre_recording_global_max_bytes: global,
                ..original.clone()
            };
            assert!(storage.validate_safety_thresholds().is_err());
        }
        let restored: StorageToml = toml::from_str(&toml::to_string(&original).unwrap()).unwrap();
        assert_eq!(
            restored.pre_recording_stream_max_bytes,
            original.pre_recording_stream_max_bytes
        );
    }

    #[test]
    fn storage_profiles_resolve_defaults_allow_overrides_and_support_custom() {
        let omitted: StorageToml = toml::from_str("").unwrap();
        let balanced = StorageProfile::Balanced.settings();
        assert_eq!(omitted.profile, None);
        assert_eq!(omitted.short_term_secs, balanced.short_term_secs);
        assert_eq!(omitted.flush_interval_secs, balanced.flush_interval_secs);
        assert_eq!(omitted.medium_term_secs, balanced.medium_term_secs);
        assert_eq!(omitted.write_buffer_bytes, balanced.write_buffer_bytes);
        assert_eq!(omitted.short_term_max_bytes, balanced.short_term_max_bytes);

        for profile in StorageProfile::PRESETS {
            let parsed: StorageToml =
                toml::from_str(&format!("profile = \"{}\"\n", profile.as_str())).unwrap();
            let expected = profile.settings();
            assert_eq!(parsed.profile, Some(profile));
            assert_eq!(parsed.short_term_secs, expected.short_term_secs);
            assert_eq!(parsed.medium_term_secs, expected.medium_term_secs);
            assert_eq!(parsed.flush_interval_secs, expected.flush_interval_secs);
            assert_eq!(parsed.write_buffer_bytes, expected.write_buffer_bytes);
            assert_eq!(parsed.short_term_max_bytes, expected.short_term_max_bytes);
            assert_eq!(
                parsed.pre_recording_stream_max_bytes,
                expected.pre_recording_stream_max_bytes
            );
            assert_eq!(
                parsed.pre_recording_global_max_bytes,
                expected.pre_recording_global_max_bytes
            );
            assert!(parsed.validate_safety_thresholds().is_ok());
            assert_eq!(
                StorageProfile::match_runtime_settings(
                    parsed.short_term_secs,
                    parsed.medium_term_secs,
                    parsed.flush_interval_secs,
                    parsed.write_buffer_bytes,
                    parsed.pre_recording_stream_max_bytes,
                    parsed.pre_recording_global_max_bytes,
                ),
                Some(profile)
            );
        }

        let custom: StorageToml = toml::from_str(
            r#"
                profile = "custom"
                short_term_secs = 45
                flush_interval_secs = 15
            "#,
        )
        .unwrap();
        assert_eq!(custom.profile, Some(StorageProfile::Custom));
        assert_eq!(custom.short_term_secs, 45);
        assert_eq!(custom.flush_interval_secs, 15);
        assert_eq!(custom.write_buffer_bytes, balanced.write_buffer_bytes);
        assert_eq!(
            StorageProfile::match_runtime_settings(
                custom.short_term_secs,
                custom.medium_term_secs,
                custom.flush_interval_secs,
                custom.write_buffer_bytes,
                custom.pre_recording_stream_max_bytes,
                custom.pre_recording_global_max_bytes,
            ),
            None
        );

        let overridden: StorageToml = toml::from_str(
            r#"
                profile = "low-disk-writes"
                medium_term_secs = 1800
                short_term_max_bytes = 536870912
            "#,
        )
        .unwrap();
        assert_eq!(overridden.profile, Some(StorageProfile::LowDiskWrites));
        assert_eq!(overridden.short_term_secs, 300);
        assert_eq!(overridden.flush_interval_secs, 180);
        assert_eq!(overridden.write_buffer_bytes, 1_048_576);
        assert_eq!(overridden.medium_term_secs, 1_800);
        assert_eq!(overridden.short_term_max_bytes, 536_870_912);

        let invalid = StorageToml {
            short_term_max_bytes: u64::MAX,
            ..StorageToml::default()
        };
        assert!(invalid.validate_safety_thresholds().is_err());

        let directory = std::env::temp_dir().join(format!(
            "keeppeek-storage-profile-roundtrip-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(&path, b"[storage]\n").unwrap();
        let low_mem = StorageProfile::LowMemory.settings();
        let settings = Config {
            storage: StorageToml {
                profile: Some(StorageProfile::LowMemory),
                short_term_secs: low_mem.short_term_secs,
                medium_term_secs: low_mem.medium_term_secs,
                flush_interval_secs: low_mem.flush_interval_secs,
                write_buffer_bytes: low_mem.write_buffer_bytes,
                short_term_max_bytes: low_mem.short_term_max_bytes,
                pre_recording_stream_max_bytes: low_mem.pre_recording_stream_max_bytes,
                pre_recording_global_max_bytes: low_mem.pre_recording_global_max_bytes,
                ..StorageToml::default()
            },
            ..Config::default()
        };
        let saved = update_settings(&path, &settings).unwrap();
        assert_eq!(saved.storage.profile, Some(StorageProfile::LowMemory));
        assert_eq!(saved.storage.short_term_max_bytes, 0);
        assert_eq!(saved.storage.pre_recording_stream_max_bytes, 16 * 1_048_576);
        assert_eq!(saved.storage.pre_recording_global_max_bytes, 64 * 1_048_576);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn event_recording_rejects_invalid_effective_post_duration_before_persistence() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-invalid-event-post-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        let valid = "[camera_defaults]\nusername='user'\npassword='password'\n[cameras.front]\nip='192.0.2.10'\nrecording_mode='event-only'\nevent_recording_duration_secs=60\n";
        for invalid in [
            valid.replace("=60", "=0"),
            valid.replace("=60", "=3601"),
            valid
                .replace(
                    "[camera_defaults]",
                    "[camera_defaults]\nevent_recording_duration_secs=0",
                )
                .replace("event_recording_duration_secs=60\n", ""),
            valid
                .replace("event-only", "event-boost")
                .replace("=60", "=0\nevent_pre_recording_duration_secs=1"),
        ] {
            write_private_file(&path, invalid.as_bytes()).unwrap();
            assert!(load_cameras(&path).is_err());
        }
        write_private_file(&path, valid.as_bytes()).unwrap();
        let mut camera = load_cameras(&path)
            .unwrap()
            .remove("cameras")
            .unwrap()
            .remove(0);
        camera.event_recording_duration_secs = 0;
        let before = std::fs::read(&path).unwrap();
        assert!(upsert_camera(&path, &camera).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let legacy = valid
            .replace("event-only", "event-boost")
            .replace("=60", "=0");
        write_private_file(&path, legacy.as_bytes()).unwrap();
        assert!(load_cameras(&path).is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_policy_defaults_flow_to_fields_without_overrides() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-defaults-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [camera_defaults]
                backend = "reo-proto"
                transport = "udp"
                record_generic_motion_events = true
                recording_mode = "main"
                event_recording_duration_secs = 90

                [cameras.front]
                ip = "192.0.2.10"
                username = "operator"
                password = "password"
                transport = "tcp"
                recording_mode = "sub"
            "#,
        )
        .unwrap();

        let first = load_cameras(&path).unwrap();
        let camera = &first["cameras"][0];
        assert_eq!(camera.backend, CameraBackend::ReoProto);
        assert_eq!(camera.transport, CameraTransport::Tcp);
        assert!(camera.record_generic_motion_events);
        assert_eq!(camera.recording_mode, CameraRecordingMode::Sub);
        assert_eq!(camera.event_recording_duration_secs, 90);

        let updated = std::fs::read_to_string(&path)
            .unwrap()
            .replace("backend = \"reo-proto\"", "backend = \"retina\"")
            .replace(
                "event_recording_duration_secs = 90",
                "event_recording_duration_secs = 120",
            );
        write_private_file(&path, updated.as_bytes()).unwrap();

        let second = load_cameras(&path).unwrap();
        let camera = &second["cameras"][0];
        assert_eq!(camera.backend, CameraBackend::Retina);
        assert_eq!(camera.transport, CameraTransport::Tcp);
        assert_eq!(camera.recording_mode, CameraRecordingMode::Sub);
        assert_eq!(camera.event_recording_duration_secs, 120);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_upsert_preserves_inherited_policy_and_unknown_fields() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-camera-default-round-trip-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                [camera_defaults]
                username = "{secret:CAMERA_USERNAME}"
                password = "{secret:CAMERA_PASSWORD}"
                backend = "reo-proto"
                transport = "udp"
                recording_mode = "main"
                event_recording_duration_secs = 90

                [cameras.front]
                ip = "192.0.2.10"
                future_setting = "keep-me"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            b"CAMERA_USERNAME = \"operator\"\nCAMERA_PASSWORD = \"password\"\n",
        )
        .unwrap();

        let mut camera = load_cameras(&path).unwrap()["cameras"][0].clone();
        camera.display_name = Some("Front entrance".to_owned());
        upsert_camera(&path, &camera).unwrap();

        let root: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let saved = root["cameras"]["front"].as_table().unwrap();
        assert_eq!(saved["future_setting"].as_str(), Some("keep-me"));
        assert!(!saved.contains_key("username"));
        assert!(!saved.contains_key("password"));
        assert!(!saved.contains_key("backend"));
        assert!(!saved.contains_key("transport"));
        assert!(!saved.contains_key("recording_mode"));
        assert!(!saved.contains_key("event_recording_duration_secs"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn inline_camera_credentials_override_referenced_defaults() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-inline-secrets-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            r#"
                [camera_defaults]
                username = "{secret:CAMERA_USERNAME}"
                password = "{secret:CAMERA_PASSWORD}"

                [cameras.front]
                ip = "192.0.2.10"
                username = "legacy-user"
                password = "legacy-password"
            "#
            .as_bytes(),
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            b"CAMERA_USERNAME = \"default-user\"\nCAMERA_PASSWORD = \"default-password\"\n",
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        assert_eq!(cameras["cameras"][0].username, "legacy-user");
        assert_eq!(cameras["cameras"][0].password, "legacy-password");

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn secrets_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let directory = std::env::temp_dir().join(format!(
            "keeppeek-private-secrets-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(&secrets_path(&path), b"CAMERA_USERNAME = \"operator\"\n").unwrap();
        load_secrets(&path).unwrap();

        let mode = std::fs::metadata(secrets_path(&path))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn first_start_creates_the_secrets_template() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-secrets-template-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");

        let secrets = ensure_secrets_file(&path).unwrap();

        assert!(secrets.0.is_empty());
        let template = std::fs::read_to_string(secrets_path(&path)).unwrap();
        assert!(template.contains("CAMERA_USERNAME"));
        assert!(template.contains("FRONT_CAMERA_PASSWORD"));
        assert!(template.contains("HOME_ASSISTANT_TOKEN"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn generated_access_key_is_stored_only_in_the_secret_file() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-access-key-secret-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        let mut secrets = ensure_secrets_file(&path).unwrap();

        let access_key = ensure_access_key_secret(&path, &mut secrets).unwrap();

        let secret_file = std::fs::read_to_string(secrets_path(&path)).unwrap();
        assert!(secret_file.contains("KEEPPEEK_ACCESS_KEY"));
        assert!(secret_file.contains(&access_key.canonical()));
        let mut config = toml::Table::new();
        config.insert(
            "access_key".to_owned(),
            toml::Value::String("{secret:KEEPPEEK_ACCESS_KEY}".to_owned()),
        );
        write_private_file(&path, toml::to_string_pretty(&config).unwrap().as_bytes()).unwrap();
        let raw_config = std::fs::read_to_string(&path).unwrap();
        assert!(raw_config.contains("{secret:KEEPPEEK_ACCESS_KEY}"));
        assert!(!raw_config.contains(&access_key.canonical()));
        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.access_key, access_key);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn existing_access_key_can_be_migrated_to_the_secret_file() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-access-key-migration-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        let access_key = AccessKey::parse("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let mut secrets = ensure_secrets_file(&path).unwrap();

        store_access_key_secret(&path, &mut secrets, access_key).unwrap();

        let saved = load_secrets(&path).unwrap();
        assert_eq!(
            saved.0.get(ACCESS_KEY_SECRET).map(String::as_str),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn access_key_rotation_replaces_only_the_owner_only_secret() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-access-key-rotation-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(&path, b"access_key = \"{secret:KEEPPEEK_ACCESS_KEY}\"\n").unwrap();
        write_private_file(
            &secrets_path(&path),
            b"CAMERA_PASSWORD = \"camera-secret\"\nKEEPPEEK_ACCESS_KEY = \"550e8400-e29b-41d4-a716-446655440000\"\n",
        )
        .unwrap();

        let rotated = rotate_access_key_secret(&path).unwrap();

        assert_ne!(
            rotated,
            AccessKey::parse("550e8400-e29b-41d4-a716-446655440000").unwrap()
        );
        let secrets = load_secrets(&path).unwrap();
        assert_eq!(
            secrets.0.get(ACCESS_KEY_SECRET).map(String::as_str),
            Some(rotated.canonical().as_str())
        );
        assert_eq!(
            secrets.0.get("CAMERA_PASSWORD").map(String::as_str),
            Some("camera-secret")
        );
        let raw_config = std::fs::read_to_string(&path).unwrap();
        assert!(raw_config.contains("{secret:KEEPPEEK_ACCESS_KEY}"));
        assert!(!raw_config.contains(&rotated.canonical()));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn secret_references_support_interpolation_url_encoding_and_environment_precedence() {
        let secrets = Secrets(BTreeMap::from([
            ("CAMERA_USER".to_owned(), "viewer".to_owned()),
            (
                "CAMERA_PASSWORD".to_owned(),
                "p@ss word/with+specials".to_owned(),
            ),
        ]));
        let resolved = resolve_secret_references_with(
            "rtsp://{secret:CAMERA_USER}:{secret:CAMERA_PASSWORD|url}@camera.local/live",
            &secrets,
            |key| Ok((key == "CAMERA_USER").then(|| "operator".to_owned())),
        )
        .unwrap();

        assert_eq!(
            resolved,
            "rtsp://operator:p%40ss%20word%2Fwith%2Bspecials@camera.local/live"
        );
    }

    #[test]
    fn missing_and_malformed_secret_references_fail_without_values() {
        let secrets = Secrets(BTreeMap::from([(
            "KNOWN_SECRET".to_owned(),
            "must-not-appear".to_owned(),
        )]));

        let missing =
            resolve_secret_references_with("{secret:MISSING_SECRET}", &secrets, |_| Ok(None))
                .unwrap_err()
                .to_string();
        assert!(missing.contains("MISSING_SECRET"));
        assert!(!missing.contains("must-not-appear"));
        assert!(
            resolve_secret_references_with("{secret:KNOWN_SECRET", &secrets, |_| Ok(None))
                .unwrap_err()
                .to_string()
                .contains("malformed secret reference")
        );
    }

    #[test]
    fn nested_secrets_toml_is_rejected_without_echoing_values() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-nested-secrets-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(
            &secrets_path(&path),
            b"[nested]\nPASSWORD = \"must-not-appear\"\n",
        )
        .unwrap();

        let error = match load_secrets(&path) {
            Ok(_) => panic!("nested secrets must be rejected"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("flat string-to-string TOML table"));
        assert!(!error.contains("must-not-appear"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn settings_round_trip_preserves_references_and_exposes_no_resolved_values() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-secret-roundtrip-{}",
            rand::random::<u64>()
        ));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                host = "{secret:BIND_HOST}"
                port = 8081

                [storage]
                medium_term_path = "{secret:RECORDING_PATH}"
                long_term_path = "{secret:RECORDING_PATH}"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            br#"
                BIND_HOST = "127.0.0.1"
                RECORDING_PATH = "/private/recordings"
            "#,
        )
        .unwrap();

        let loaded = load_config(&path).unwrap();
        assert_eq!(loaded.host, "127.0.0.1");
        assert_eq!(
            loaded.storage.long_term_path.as_deref(),
            Some("/private/recordings")
        );
        assert_eq!(
            loaded.reference_or_value(&["host"], &loaded.host),
            "{secret:BIND_HOST}"
        );

        update_settings(&path, &loaded).unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("host = \"{secret:BIND_HOST}\""));
        assert!(saved.contains("long_term_path = \"{secret:RECORDING_PATH}\""));
        assert!(!saved.contains("127.0.0.1"));
        assert!(!saved.contains("/private/recordings"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn archive_settings_reject_relative_root_before_persistence() {
        let directory =
            std::env::temp_dir().join(format!("archive-config-invalid-{}", uuid::Uuid::new_v4()));
        let path = directory.join("config.toml");
        let original = b"[storage.archive]\ntarget_id='archive'\nroot='relative/archive'\n";
        write_private_file(&path, original).unwrap();
        assert!(load_config(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn archive_configuration_fixture() -> (PathBuf, PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("archive-config-{}", uuid::Uuid::new_v4()));
        let path = directory.join("config.toml");
        let secrets = toml::Table::from_iter([
            (
                "ARCHIVE_ROOT".into(),
                directory
                    .join("archive-target")
                    .to_string_lossy()
                    .as_ref()
                    .into(),
            ),
            ("ARCHIVE_ID".into(), "local-archive".into()),
            ("ARCHIVE_SOURCE".into(), "192.0.2.10".into()),
        ]);
        write_private_file(
            &secrets_path(&path),
            toml::to_string(&secrets).unwrap().as_bytes(),
        )
        .unwrap();
        write_private_file(&path, b"[storage.archive]\ntarget_id='{secret:ARCHIVE_ID}'\nroot='{secret:ARCHIVE_ROOT}'\nsource_ids=['{secret:ARCHIVE_SOURCE}']\n").unwrap();
        (directory, path)
    }

    #[test]
    fn archive_settings_round_trip_preserves_references_and_omitted_wire_updates() {
        let (directory, path) = archive_configuration_fixture();
        let mut config = load_config(&path).unwrap();
        let archive = config.storage.archive.as_mut().unwrap();
        archive.source_ids.push("192.0.2.20".into());
        archive.minimum_age_secs = 42;
        let expected = archive.clone();
        update_settings(&path, &config).unwrap();
        assert_eq!(
            load_config(&path).unwrap().storage.archive,
            Some(expected.clone())
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("{secret:ARCHIVE_ROOT}"));
        assert!(raw.contains("{secret:ARCHIVE_ID}"));
        assert!(raw.contains("{secret:ARCHIVE_SOURCE}"));
        assert!(!raw.contains("192.0.2.10"));
        assert!(!directory.join("archive-target").exists());
        config.storage.archive = None;
        config.port += 1;
        update_settings(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().storage.archive, Some(expected));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn archive_settings_reject_invalid_write_and_import_without_mutation() {
        let (directory, path) = archive_configuration_fixture();
        let mut config = load_config(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        config
            .storage
            .archive
            .as_mut()
            .unwrap()
            .maximum_object_bytes = 64 * 1024 * 1024 * 1024 + 1;
        assert!(update_settings(&path, &config).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let mut candidate = load_configuration_table(&path).unwrap();
        candidate["storage"]["archive"]
            .as_table_mut()
            .unwrap()
            .insert("operation_timeout_secs".into(), 0.into());
        assert!(write_configuration_table(&path, &candidate).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn archive_settings_validated_import_preserves_raw_private_references() {
        let (directory, path) = archive_configuration_fixture();
        let candidate = load_configuration_table(&path).unwrap();
        let imported = directory.join("imported.toml");
        write_configuration_table(&imported, &candidate).unwrap();
        assert_eq!(
            load_config(&imported).unwrap().storage.archive,
            load_config(&path).unwrap().storage.archive
        );
        let raw = std::fs::read_to_string(imported).unwrap();
        assert!(raw.contains("{secret:ARCHIVE_ROOT}"));
        assert!(raw.contains("{secret:ARCHIVE_ID}"));
        assert!(raw.contains("{secret:ARCHIVE_SOURCE}"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn archive_settings_reject_roots_overlapping_existing_storage() {
        let (directory, path) = archive_configuration_fixture();
        let mut config = load_config(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        config.storage.long_term_path = Some(directory.to_string_lossy().into_owned());
        assert!(update_settings(&path, &config).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        config.storage.long_term_path = None;
        config.storage.recording_catalog_path =
            Some(directory.join("catalog.db").to_string_lossy().into_owned());
        assert!(update_settings(&path, &config).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn retention_settings_round_trip_preserves_private_references_and_rejects_invalid_writes() {
        let directory =
            std::env::temp_dir().join(format!("retention-config-{}", uuid::Uuid::new_v4()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
            host = "{secret:BIND_HOST}"
            [storage.retention.default]
            continuous_days = 1.0
            [storage.retention.default.events]
            person = 30.0
        "#,
        )
        .unwrap();
        write_private_file(&secrets_path(&path), b"BIND_HOST='127.0.0.1'\n").unwrap();
        let mut config = load_config(&path).unwrap();
        let before = config.storage.retention.clone();
        update_settings(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap().storage.retention, before);
        let saved = std::fs::read(&path).unwrap();
        let text = String::from_utf8(saved.clone()).unwrap();
        assert!(text.contains("{secret:BIND_HOST}"));
        assert!(!text.contains("127.0.0.1"));
        config
            .storage
            .retention
            .as_mut()
            .unwrap()
            .default
            .as_mut()
            .unwrap()
            .continuous_days = Some(-1.0);
        assert!(update_settings(&path, &config).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_profile_parses_explicit_backend_and_transport() {
        let config: CameraConfig = toml::from_str(
            r#"
                ip = "192.168.1.10"
                username = "operator"
                password = "secret"
                backend = "reo-proto"
                transport = "udp"
                http_port = 8080
                uid = "95270001UVBK2KJ6"
            "#,
        )
        .unwrap();

        assert_eq!(config.backend, CameraBackend::ReoProto);
        assert_eq!(config.transport, CameraTransport::Udp);
        assert_eq!(config.http_port, Some(8080));
        assert_eq!(config.uid.as_deref(), Some("95270001UVBK2KJ6"));
    }

    #[test]
    fn camera_display_name_does_not_replace_stable_name() {
        let config: CameraConfig = toml::from_str(
            r#"
                ip = "192.168.1.10"
                display_name = "North Garden"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        assert_eq!(config.name, None);
        assert_eq!(config.display_name(), Some("North Garden"));
    }

    #[test]
    fn settings_update_preserves_camera_entries_and_storage_paths() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-settings-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"
                host = "0.0.0.0"
                port = 8081
                access_key = "550e8400-e29b-41d4-a716-446655440000"
                unrelated_setting = "preserved"

                [direct_card]
                allowed_origins = ["https://home.example.net"]

                [storage]
                medium_term_path = "/media/keeppeek"
                long_term_path = "/archive/keeppeek"
                storage_extension = "preserved"

                [cameras.front]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();
        let settings = Config {
            host: "127.0.0.1".to_owned(),
            port: 3200,
            storage: StorageToml {
                retention: None,
                medium_term_path: None,
                long_term_path: None,
                recording_catalog_path: Some("/metadata/recordings.db".to_owned()),
                event_thumbnail_path: Some("/metadata/event-thumbnails".to_owned()),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                minimum_free_gb: 8,
                maximum_used_percent: Some(85),
                warning_free_gb: 12,
                critical_free_gb: 8,
                cleanup_hysteresis_gb: 2,
                pre_recording_stream_max_bytes: default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes: default_pre_recording_global_max_bytes(),
                ..StorageToml::default()
            },
            ..Config::default()
        };

        let updated = update_settings(&path, &settings).unwrap();

        assert_eq!(updated.host, "127.0.0.1");
        assert_eq!(updated.port, 3200);
        assert_eq!(
            updated.access_key.canonical(),
            "550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(
            updated.storage.medium_term_path.as_deref(),
            Some("/media/keeppeek")
        );
        assert_eq!(
            updated.storage.long_term_path.as_deref(),
            Some("/archive/keeppeek")
        );
        assert_eq!(
            updated.storage.recording_catalog_path.as_deref(),
            Some("/metadata/recordings.db")
        );
        assert_eq!(
            updated.storage.event_thumbnail_path.as_deref(),
            Some("/metadata/event-thumbnails")
        );
        assert_eq!(updated.storage.event_thumbnail_max_mb, 512);
        let saved: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["unrelated_setting"].as_str(), Some("preserved"));
        assert_eq!(
            saved["access_key"].as_str(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(
            saved["direct_card"]["allowed_origins"][0].as_str(),
            Some("https://home.example.net")
        );
        assert_eq!(
            saved["storage"]["storage_extension"].as_str(),
            Some("preserved")
        );
        assert_eq!(
            saved["cameras"]["front"]["password"].as_str(),
            Some("secret")
        );
        assert_eq!(saved["storage"]["short_term_secs"].as_integer(), Some(30));
        assert_eq!(saved["storage"]["long_term_max_gb"].as_integer(), Some(24));
        assert_eq!(saved["storage"]["minimum_free_gb"].as_integer(), Some(8));
        assert_eq!(
            saved["storage"]["maximum_used_percent"].as_integer(),
            Some(85)
        );
        assert_eq!(
            saved["storage"]["recording_catalog_path"].as_str(),
            Some("/metadata/recordings.db")
        );
        assert_eq!(
            saved["storage"]["event_thumbnail_path"].as_str(),
            Some("/metadata/event-thumbnails")
        );
        assert_eq!(
            saved["storage"]["event_thumbnail_max_mb"].as_integer(),
            Some(512)
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn mqtt_home_assistant_discovery_round_trips_and_validates() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-mqtt-ha-config-{}", uuid::Uuid::new_v4()));
        let path = directory.join("config.toml");
        write_private_file(
            &path,
            br#"host = "127.0.0.1"

[event_forwarder.mqtt]
enabled = false

[event_forwarder.mqtt.home_assistant]
enabled = true
discovery_prefix = "ha_test"
event_expiry_secs = 90
"#,
        )
        .unwrap();

        let loaded = load_config(&path).unwrap();
        assert!(loaded.event_forwarder.mqtt.home_assistant.enabled);
        assert_eq!(
            loaded.event_forwarder.mqtt.home_assistant.discovery_prefix,
            "ha_test"
        );
        assert_eq!(
            loaded.event_forwarder.mqtt.home_assistant.event_expiry_secs,
            90
        );

        let updated = update_mqtt_forwarder(
            &path,
            loaded.event_forwarder.mqtt,
            MqttPasswordUpdate::Preserve,
        )
        .unwrap();
        assert!(updated.event_forwarder.mqtt.home_assistant.enabled);
        assert_eq!(
            updated.event_forwarder.mqtt.home_assistant.discovery_prefix,
            "ha_test"
        );
        assert_eq!(
            updated
                .event_forwarder
                .mqtt
                .home_assistant
                .event_expiry_secs,
            90
        );

        write_private_file(
            &path,
            br#"host = "127.0.0.1"

[event_forwarder.mqtt.home_assistant]
enabled = true
discovery_prefix = "bad/+/prefix"
"#,
        )
        .unwrap();
        let invalid_table = load_configuration_table(&path).unwrap();
        assert!(validate_configuration_table(&path, &invalid_table).is_err());
        assert!(
            load_config(&path)
                .unwrap()
                .event_forwarder
                .mqtt
                .validate()
                .is_err()
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn direct_card_origins_are_exact_canonical_http_origins() {
        DirectCardConfig {
            allowed_origins: vec![
                "https://home.example.net".to_owned(),
                "http://127.0.0.1:4174".to_owned(),
            ],
        }
        .validate()
        .unwrap();

        for origin in [
            "*",
            "ftp://home.example.net",
            "https://home.example.net/",
            "https://home.example.net/card",
            "http://home.example.net:80",
        ] {
            assert!(
                DirectCardConfig {
                    allowed_origins: vec![origin.to_owned()],
                }
                .validate()
                .is_err(),
                "origin {origin} must be rejected"
            );
        }
        assert!(
            DirectCardConfig {
                allowed_origins: vec![
                    "https://home.example.net".to_owned(),
                    "https://home.example.net".to_owned(),
                ],
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn pending_storage_migration_locks_unchanged_catalog_before_moving_media() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-move-lease-{}", uuid::Uuid::new_v4()));
        let current = directory.join("current");
        let next = directory.join("next");
        std::fs::create_dir_all(&current).unwrap();
        let recording = current.join("recording.mp4");
        std::fs::write(&recording, b"retained").unwrap();
        let catalog_path = directory.join("external.db");
        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let migration = StorageMigration::between_with_metadata(
            StorageMigrationPaths::new(&current, &current, &catalog_path, &current.join("thumbs")),
            StorageMigrationPaths::new(&next, &next, &catalog_path, &next.join("thumbs")),
        )
        .unwrap()
        .unwrap();
        assert!(migration.apply().is_err());
        assert_eq!(std::fs::read(&recording).unwrap(), b"retained");
        assert!(!next.join("recording.mp4").exists());
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pending_relocation_blocks_storage_migration_before_media_or_catalog_handoff() {
        for transfer_catalog in [false, true] {
            let directory = std::env::temp_dir().join(format!(
                "keeppeek-relocation-migration-{}",
                uuid::Uuid::new_v4()
            ));
            let current = directory.join("medium");
            let archive = directory.join("archive");
            let next = directory.join("new-medium");
            let source = current.join("front_gate/main/2026-08-12/12/0000000.mp4");
            let destination = archive.join(source.strip_prefix(&current).unwrap());
            let thumbnail = current.join("thumbs/event.jpg");
            let catalog_path = directory.join("catalog.db");
            let next_catalog = if transfer_catalog {
                directory.join("new-catalog.db")
            } else {
                catalog_path.clone()
            };
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::create_dir_all(thumbnail.parent().unwrap()).unwrap();
            std::fs::write(&source, b"retained").unwrap();
            std::fs::write(&thumbnail, b"thumbnail").unwrap();
            create_migration_catalog(&catalog_path, &source);
            {
                let mut lease =
                    crate::storage::catalog::authority::Lease::acquire(&catalog_path).unwrap();
                let db = lease.connect().unwrap();
                lease.initialize(&db).unwrap();
                let affected = pollster::block_on(db.execute(
                    "INSERT INTO legacy_recording_relocations(id,stream,source,destination,stage,source_identity)
                     SELECT id,stream_id,path,?1,?2,file_identity FROM recording_files WHERE id='migration-recording'",
                    (destination.to_str().unwrap(), uuid::Uuid::new_v4().to_string()),
                )).unwrap();
                assert_eq!(affected, 1);
            }
            let migration = StorageMigration::between_with_metadata(
                StorageMigrationPaths::new(
                    &current,
                    &archive,
                    &catalog_path,
                    &current.join("thumbs"),
                ),
                StorageMigrationPaths::new(&next, &archive, &next_catalog, &next.join("thumbs")),
            )
            .unwrap()
            .unwrap();
            let error = migration.apply().unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("finish pending recording relocations"),
                "{error:#}"
            );
            assert_eq!(std::fs::read(&source).unwrap(), b"retained");
            assert_eq!(std::fs::read(&thumbnail).unwrap(), b"thumbnail");
            assert!(!next.exists());
            if transfer_catalog {
                assert!(!next_catalog.exists());
            }
            let catalog = RecordingCatalog::open(&catalog_path).unwrap();
            let handle = catalog.handle();
            let job = handle.next_relocation("").unwrap().unwrap();
            assert_eq!(job.source, source);
            assert_eq!(job.destination, destination);
            assert!(!job.destination_published);
            drop(handle);
            catalog.shutdown();
            std::fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn pending_storage_migration_moves_existing_recordings_and_clears_marker() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-storage-move-{}", rand::random::<u64>()));
        let current = directory.join("current");
        let next = directory.join("next");
        let recording = current.join("front_gate/main/2026-08-12/12/0000.mp4");
        let catalog = current.join("recordings.db");
        let thumbnail = current.join(".event-thumbnails/event-1.jpg");
        std::fs::create_dir_all(recording.parent().unwrap()).unwrap();
        std::fs::create_dir_all(thumbnail.parent().unwrap()).unwrap();
        std::fs::write(&recording, b"recording").unwrap();
        create_migration_catalog(&catalog, &recording);
        std::fs::write(&thumbnail, b"thumbnail").unwrap();

        let migration = StorageMigration::between_with_metadata(
            StorageMigrationPaths::new(
                &current,
                &current,
                &catalog,
                &current.join(".event-thumbnails"),
            ),
            StorageMigrationPaths::new(
                &next,
                &next,
                &next.join("recordings.db"),
                &next.join(".event-thumbnails"),
            ),
        )
        .unwrap()
        .unwrap();
        let mut root = toml::Table::new();
        root.insert(
            STORAGE_MIGRATION_SECTION.to_owned(),
            toml::Value::try_from(&migration).unwrap(),
        );

        apply_pending_storage_migration(&mut root).unwrap();

        assert!(!root.contains_key(STORAGE_MIGRATION_SECTION));
        assert!(catalog.is_file());
        assert!(RecordingCatalog::open(&catalog).is_err());
        assert!(current.join("recordings.db.authority.lock").is_file());
        assert!(!current.join("front_gate").exists());
        assert_eq!(
            std::fs::read(next.join("front_gate/main/2026-08-12/12/0000.mp4")).unwrap(),
            b"recording"
        );
        assert_migrated_catalog_path(
            &next.join("recordings.db"),
            &next.join("front_gate/main/2026-08-12/12/0000.mp4"),
        );
        assert_eq!(
            std::fs::read(next.join(".event-thumbnails/event-1.jpg")).unwrap(),
            b"thumbnail"
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pending_storage_migration_moves_custom_metadata_paths() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-custom-storage-move-{}",
            rand::random::<u64>()
        ));
        let current_recordings = directory.join("current-recordings");
        let next_recordings = directory.join("next-recordings");
        let current_catalog = directory.join("current-metadata/recordings.db");
        let next_catalog = directory.join("next-metadata/recordings.db");
        let current_thumbnails = directory.join("current-thumbnails");
        let next_thumbnails = directory.join("next-thumbnails");
        std::fs::create_dir_all(current_recordings.join("front_gate/main")).unwrap();
        std::fs::create_dir_all(current_catalog.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&current_thumbnails).unwrap();
        std::fs::write(
            current_recordings.join("front_gate/main/0000.mp4"),
            b"recording",
        )
        .unwrap();
        create_migration_catalog(
            &current_catalog,
            &current_recordings.join("front_gate/main/0000.mp4"),
        );
        std::fs::write(current_thumbnails.join("event-1.jpg"), b"thumbnail").unwrap();

        let migration = StorageMigration::between_with_metadata(
            StorageMigrationPaths::new(
                &current_recordings,
                &current_recordings,
                &current_catalog,
                &current_thumbnails,
            ),
            StorageMigrationPaths::new(
                &next_recordings,
                &next_recordings,
                &next_catalog,
                &next_thumbnails,
            ),
        )
        .unwrap()
        .unwrap();
        let mut root = toml::Table::new();
        root.insert(
            STORAGE_MIGRATION_SECTION.to_owned(),
            toml::Value::try_from(&migration).unwrap(),
        );

        apply_pending_storage_migration(&mut root).unwrap();
        migration.apply().unwrap();

        assert!(!root.contains_key(STORAGE_MIGRATION_SECTION));
        assert_eq!(
            std::fs::read(next_recordings.join("front_gate/main/0000.mp4")).unwrap(),
            b"recording"
        );
        assert_migrated_catalog_path(
            &next_catalog,
            &next_recordings.join("front_gate/main/0000.mp4"),
        );
        assert_eq!(
            std::fs::read(next_thumbnails.join("event-1.jpg")).unwrap(),
            b"thumbnail"
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn storage_migration_replays_a_committed_copy_before_source_cleanup() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-storage-copy-replay-{}",
            rand::random::<u64>()
        ));
        let current = directory.join("current");
        let next = directory.join("next");
        let source = current.join("front/main/recording.mp4");
        let destination = next.join("front/main/recording.mp4");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
        std::fs::write(&source, b"complete recording").unwrap();
        std::fs::write(&destination, b"complete recording").unwrap();
        let migration = StorageMigration::between(&current, &next, &current, &next)
            .unwrap()
            .unwrap();

        migration.apply().unwrap();
        migration.apply().unwrap();

        assert!(!current.exists());
        assert_eq!(std::fs::read(destination).unwrap(), b"complete recording");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn pending_storage_migration_moves_renamed_metadata_inside_recording_root() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-renamed-storage-move-{}",
            rand::random::<u64>()
        ));
        let current = directory.join("current");
        let next = directory.join("next");
        let current_catalog = current.join("metadata/recordings.db");
        let next_catalog = next.join("catalog/current.db");
        let current_thumbnails = current.join("event-images");
        let next_thumbnails = next.join("retained-images");
        std::fs::create_dir_all(current.join("front_gate/main")).unwrap();
        std::fs::create_dir_all(current_catalog.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&current_thumbnails).unwrap();
        std::fs::write(current.join("front_gate/main/0000.mp4"), b"recording").unwrap();
        create_migration_catalog(&current_catalog, &current.join("front_gate/main/0000.mp4"));
        std::fs::write(current_thumbnails.join("event-1.jpg"), b"thumbnail").unwrap();

        let migration = StorageMigration::between_with_metadata(
            StorageMigrationPaths::new(&current, &current, &current_catalog, &current_thumbnails),
            StorageMigrationPaths::new(&next, &next, &next_catalog, &next_thumbnails),
        )
        .unwrap()
        .unwrap();
        let mut root = toml::Table::new();
        root.insert(
            STORAGE_MIGRATION_SECTION.to_owned(),
            toml::Value::try_from(&migration).unwrap(),
        );

        apply_pending_storage_migration(&mut root).unwrap();

        assert_eq!(
            std::fs::read(next.join("front_gate/main/0000.mp4")).unwrap(),
            b"recording"
        );
        assert_migrated_catalog_path(&next_catalog, &next.join("front_gate/main/0000.mp4"));
        assert_eq!(
            std::fs::read(next_thumbnails.join("event-1.jpg")).unwrap(),
            b"thumbnail"
        );
        assert!(!next.join("metadata/recordings.db").exists());
        assert!(!next.join("event-images/event-1.jpg").exists());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn storage_settings_can_start_new_without_moving_existing_recordings() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-storage-start-new-{}",
            rand::random::<u64>()
        ));
        let config_path = directory.join("config.toml");
        let current = directory.join("current");
        let next = directory.join("next");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("existing.mp4"), b"existing recording").unwrap();
        write_private_file(
            &config_path,
            format!("[storage]\nmedium_term_path = {current:?}\nlong_term_path = {current:?}\n")
                .as_bytes(),
        )
        .unwrap();
        let settings = Config {
            host: "0.0.0.0".to_owned(),
            port: 8081,
            storage: StorageToml {
                medium_term_path: Some(next.to_string_lossy().into_owned()),
                long_term_path: Some(next.to_string_lossy().into_owned()),
                ..StorageToml::default()
            },
            ..Config::default()
        };
        let migration = StorageMigration::between(&current, &next, &current, &next)
            .unwrap()
            .unwrap();

        update_settings_with_migration(&config_path, &settings, Some(&migration)).unwrap();
        update_settings_with_migration(&config_path, &settings, None).unwrap();

        let saved: toml::Table =
            toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert!(!saved.contains_key(STORAGE_MIGRATION_SECTION));
        assert_eq!(
            std::fs::read(current.join("existing.mp4")).unwrap(),
            b"existing recording"
        );
        assert!(!next.exists());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn storage_migration_rejects_splitting_one_current_path() {
        let current = PathBuf::from("/recordings");
        let error = StorageMigration::between(
            &current,
            Path::new("/medium-recordings"),
            &current,
            Path::new("/long-recordings"),
        )
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("cannot split one current storage path")
        );
    }

    #[test]
    fn camera_manufacturer_override_is_persisted_and_can_be_cleared() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-manufacturer-{}", rand::random::<u64>()));
        let path = directory.join("cameras.toml");
        write_private_file(
            &path,
            br#"
                [cameras.back_yard]
                ip = "192.0.2.10"
                username = "operator"
                password = "secret"
            "#,
        )
        .unwrap();

        set_camera_manufacturer(&path, "192.0.2.10".parse().unwrap(), Some("Hikvision")).unwrap();
        let saved: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved["cameras"]["back_yard"]["manufacturer"].as_str(),
            Some("Hikvision")
        );

        set_camera_manufacturer(&path, "192.0.2.10".parse().unwrap(), None).unwrap();
        let cleared: toml::Table =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            cleared["cameras"]["back_yard"]
                .as_table()
                .is_some_and(|camera| !camera.contains_key("manufacturer"))
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn camera_upsert_preserves_unknown_fields_and_remove_deletes_the_entry() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-upsert-{}", rand::random::<u64>()));
        let path = directory.join("cameras.toml");
        write_private_file(
            &path,
            br#"
                [camera_defaults]
                username = "{secret:CAMERA_USERNAME}"

                [cameras.existing]
                ip = "192.0.2.10"
                password = "{secret:CAMERA_PASSWORD}"
                main_rtsp_url = "rtsp://{secret:CAMERA_HOST}/main"
                sub_rtsp_url = "rtsp://{secret:CAMERA_HOST}/sub"
                custom_option = "preserved"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            br#"
                CAMERA_USERNAME = "operator"
                CAMERA_PASSWORD = "camera-password"
                CAMERA_HOST = "192.0.2.10"
                SMTP_API_KEY = "mail-key"
            "#,
        )
        .unwrap();
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.10".parse().unwrap(),
            name: Some("ignored".to_owned()),
            display_name: Some("Back Yard".to_owned()),
            manufacturer: Some("Hikvision".to_owned()),
            username: "operator".to_owned(),
            password: "camera-password".to_owned(),
            onvif_port: Some(80),
            http_port: None,
            main_rtsp_url: Some("rtsp://192.0.2.10/main".to_owned()),
            sub_rtsp_url: Some("rtsp://192.0.2.10/sub".to_owned()),
            uid: None,
            backend: CameraBackend::Retina,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: Default::default(),
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };

        assert_eq!(upsert_camera(&path, &config).unwrap(), "existing");
        let saved: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            saved["cameras"]["existing"]["custom_option"].as_str(),
            Some("preserved")
        );
        assert_eq!(
            saved["cameras"]["existing"]["manufacturer"].as_str(),
            Some("Hikvision")
        );
        assert_eq!(
            saved["cameras"]["existing"]["main_rtsp_url"].as_str(),
            Some("rtsp://{secret:CAMERA_HOST}/main")
        );
        assert_eq!(
            saved["cameras"]["existing"]["sub_rtsp_url"].as_str(),
            Some("rtsp://{secret:CAMERA_HOST}/sub")
        );
        let saved_camera = saved["cameras"]["existing"].as_table().unwrap();
        assert!(!saved_camera.contains_key("username"));
        assert_eq!(
            saved_camera["password"].as_str(),
            Some("{secret:CAMERA_PASSWORD}")
        );
        let secrets = load_secrets(&path).unwrap();
        assert_eq!(
            secrets.0.get("SMTP_API_KEY").map(String::as_str),
            Some("mail-key")
        );
        let loaded = load_cameras(&path).unwrap();
        assert_eq!(loaded["cameras"][0].username, "operator");
        assert_eq!(loaded["cameras"][0].password, "camera-password");

        let mut changed = config;
        changed.password = "replacement-password".to_owned();
        upsert_camera(&path, &changed).unwrap();
        let changed_saved: toml::Table =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            changed_saved["cameras"]["existing"]["password"].as_str(),
            Some("replacement-password")
        );

        remove_camera(&path, "192.0.2.10".parse().unwrap()).unwrap();
        let saved: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            saved["cameras"]
                .as_table()
                .is_some_and(|cameras| !cameras.contains_key("existing"))
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn mqtt_update_keeps_password_write_only_and_supports_preserve_and_clear() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-mqtt-config-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");
        write_private_file(&path, b"host = \"127.0.0.1\"\n").unwrap();
        let settings = MqttForwarderConfig {
            enabled: true,
            broker_url: "mqtts://broker.example:8883".to_owned(),
            username: Some("operator".to_owned()),
            tls_ca_path: Some(PathBuf::from("/etc/keeppeek/mqtt-ca.pem")),
            ..MqttForwarderConfig::default()
        };

        let saved = update_mqtt_forwarder(
            &path,
            settings.clone(),
            MqttPasswordUpdate::Set("write-only-secret".to_owned()),
        )
        .unwrap();
        assert_eq!(saved.event_forwarder.mqtt.revision, 2);
        assert_eq!(
            saved.event_forwarder.mqtt.password.as_deref(),
            Some("write-only-secret")
        );
        let public = std::fs::read_to_string(&path).unwrap();
        assert!(public.contains("password = \"{secret:MQTT_PASSWORD}\""));
        assert!(!public.contains("write-only-secret"));
        let private = std::fs::read_to_string(secrets_path(&path)).unwrap();
        assert!(private.contains("MQTT_PASSWORD = \"write-only-secret\""));

        let preserved =
            update_mqtt_forwarder(&path, settings.clone(), MqttPasswordUpdate::Preserve).unwrap();
        assert_eq!(preserved.event_forwarder.mqtt.revision, 3);
        assert_eq!(
            preserved.event_forwarder.mqtt.password.as_deref(),
            Some("write-only-secret")
        );

        let cleared = update_mqtt_forwarder(&path, settings, MqttPasswordUpdate::Clear).unwrap();
        assert_eq!(cleared.event_forwarder.mqtt.revision, 4);
        assert!(cleared.event_forwarder.mqtt.password.is_none());
        let public = std::fs::read_to_string(&path).unwrap();
        let private = std::fs::read_to_string(secrets_path(&path)).unwrap();
        assert!(!public.contains("MQTT_PASSWORD"));
        assert!(!private.contains("MQTT_PASSWORD"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_private_file_write_replaces_an_existing_file() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-atomic-write-{}", rand::random::<u64>()));
        let path = directory.join("config.toml");

        write_private_file_atomically(&path, b"first").unwrap();
        write_private_file_atomically(&path, b"second").unwrap();
        write_private_file_atomically(&path, b"third").unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"third");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn privacy_schedule_resolution_prefers_id_then_ip_then_default() {
        let default = crate::privacy::PrivacySchedule {
            enabled: true,
            timezone: "UTC".into(),
            windows: vec![],
            temporary_override: None,
            keep_camera_connected: true,
        };
        let ip = crate::privacy::PrivacySchedule {
            timezone: "America/Los_Angeles".into(),
            ..default.clone()
        };
        let id = crate::privacy::PrivacySchedule {
            timezone: "Europe/Berlin".into(),
            ..default.clone()
        };
        let config = PrivacyConfig {
            default: Some(default),
            cameras: BTreeMap::from([
                (String::from("192.0.2.10"), ip),
                (String::from("front"), id),
            ]),
        };

        assert_eq!(
            config.schedule_for("front", "192.0.2.10").unwrap().timezone,
            "Europe/Berlin"
        );
        assert_eq!(
            config.schedule_for("side", "192.0.2.10").unwrap().timezone,
            "America/Los_Angeles"
        );
        assert_eq!(
            config.schedule_for("side", "192.0.2.11").unwrap().timezone,
            "UTC"
        );
    }

    #[test]
    fn legacy_desktop_section_remains_reserved_and_is_not_treated_as_camera_namespace() {
        assert!(is_reserved_section("desktop"));
        let root: toml::Table = toml::from_str(
            r#"
                [desktop]
                server_url = "http://127.0.0.1:8081"
                manage_local_server = true
            "#,
        )
        .unwrap();
        let secrets = Secrets::default();
        let cameras = cameras_from_table(&root, &secrets).unwrap();
        assert!(cameras.is_empty());
        let identities = camera_profile_identities_from_table(&root, &secrets).unwrap();
        assert!(identities.is_empty());
    }

    #[test]
    fn updates_section_is_reserved_rejects_local_and_preserves_across_settings_save() {
        assert!(is_reserved_section("updates"));
        assert!(UpdatesConfig::default().is_empty());

        let parsed: UpdatesConfig = toml::from_str(
            r#"
                channel = "main"
                mode = "auto"
            "#,
        )
        .unwrap();
        assert_eq!(parsed.channel, Some(UpdatesChannel::Main));
        assert_eq!(parsed.mode, UpdatesMode::Auto);
        assert!(!parsed.is_empty());

        let release: UpdatesConfig = toml::from_str(r#"channel = "release""#).unwrap();
        assert_eq!(release.channel, Some(UpdatesChannel::Release));
        assert_eq!(release.mode, UpdatesMode::Notify);

        let manual: UpdatesConfig = toml::from_str(r#"mode = "manual""#).unwrap();
        assert_eq!(manual.channel, None);
        assert_eq!(manual.mode, UpdatesMode::Manual);
        assert!(!manual.is_empty());
        assert_eq!(
            toml::to_string(&manual).unwrap().trim(),
            r#"mode = "manual""#
        );

        assert!(toml::from_str::<UpdatesConfig>(r#"channel = "local""#).is_err());
        assert!(toml::from_str::<UpdatesConfig>(r#"unexpected = true"#).is_err());

        let root =
            std::env::temp_dir().join(format!("keeppeek-updates-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(not(windows))]
        let root = root.canonicalize().unwrap();
        let config_path = root.join("config.toml");
        std::fs::write(
            &config_path,
            r#"host = "127.0.0.1"
port = 8081

[updates]
channel = "main"
mode = "notify"
"#,
        )
        .unwrap();
        let (mut loaded, _) = load_from_path(config_path.clone()).unwrap();
        assert_eq!(loaded.updates.channel, Some(UpdatesChannel::Main));
        assert_eq!(loaded.updates.mode, UpdatesMode::Notify);
        assert!(loaded.camera_configurations().unwrap().is_empty());

        loaded.port = 8082;
        loaded.updates.channel = Some(UpdatesChannel::Release);
        let saved = update_settings(&config_path, &loaded).unwrap();
        assert_eq!(saved.port, 8082);
        assert_eq!(saved.updates.channel, Some(UpdatesChannel::Main));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_updates_settings_persists_atomically_and_preserves_other_sections_and_secrets() {
        let root =
            std::env::temp_dir().join(format!("keeppeek-updates-save-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let config_path = root.join("config.toml");
        write_private_file(
            &secrets_path(&config_path),
            b"CAM_PASS = \"super-secret-value\"\n",
        )
        .unwrap();
        std::fs::write(
            &config_path,
            r#"host = "127.0.0.1"
port = 8091

[cameras.front]
ip = "192.0.2.44"
username = "admin"
password = "{secret:CAM_PASS}"

[custom_plugin]
enabled = true
"#,
        )
        .unwrap();

        let updated =
            update_updates_settings(&config_path, Some(UpdatesChannel::Main), UpdatesMode::Auto)
                .unwrap();
        assert_eq!(updated.port, 8091);
        assert_eq!(updated.updates.channel, Some(UpdatesChannel::Main));
        assert_eq!(updated.updates.mode, UpdatesMode::Auto);

        let raw = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw.contains("{secret:CAM_PASS}"));
        assert!(!raw.contains("super-secret-value"));
        assert!(raw.contains("[custom_plugin]"));
        assert!(raw.contains("mode = \"auto\""));
        assert!(raw.contains("channel = \"main\""));

        let manual = update_updates_settings(&config_path, None, UpdatesMode::Manual).unwrap();
        assert_eq!(manual.updates.channel, None);
        assert_eq!(manual.updates.mode, UpdatesMode::Manual);
        let raw_manual = std::fs::read_to_string(&config_path).unwrap();
        assert!(raw_manual.contains("mode = \"manual\""));
        assert!(!raw_manual.contains("channel ="));
        assert!(raw_manual.contains("{secret:CAM_PASS}"));

        let reset = update_updates_settings(&config_path, None, UpdatesMode::Notify).unwrap();
        assert!(reset.updates.is_empty());
        let raw_reset = std::fs::read_to_string(&config_path).unwrap();
        assert!(!raw_reset.contains("[updates]"));
        assert!(raw_reset.contains("{secret:CAM_PASS}"));

        std::fs::write(&config_path, "updates = \"not-a-table\"\n").unwrap();
        assert!(
            update_updates_settings(
                &config_path,
                Some(UpdatesChannel::Release),
                UpdatesMode::Auto
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            "updates = \"not-a-table\"\n"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn tapo_camera_config_resolves_preserves_secret_refs_and_rolls_back_on_error() {
        let dir =
            std::env::temp_dir().join(format!("keeppeek-tapo-config-{}", rand::random::<u64>()));
        let path = dir.join("config.toml");
        write_private_file(
            &path,
            br#"
                [cameras.tapo_cam]
                ip = "192.0.2.50"
                username = "{secret:TAPO_USER}"
                password = "{secret:TAPO_PASS}"

                [cameras.tapo_cam.tapo]
                protocol = "legacy_https"
                cloud_email = "{secret:TAPO_CLOUD_EMAIL}"
                cloud_password = "{secret:TAPO_CLOUD_PASS}"
                tls_mode = "pinned_sha256"
                tls_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            br#"
                TAPO_USER = "Admin1"
                TAPO_PASS = "camera-secret"
                TAPO_CLOUD_EMAIL = "owner@example.invalid"
                TAPO_CLOUD_PASS = "cloud-secret"
            "#,
        )
        .unwrap();

        let cameras = load_cameras(&path).unwrap();
        let mut cam = cameras["cameras"][0].clone();
        assert_eq!(
            cam.tapo.as_ref().unwrap().cloud_password.as_deref(),
            Some("cloud-secret")
        );

        cam.display_name = Some("Updated Tapo".to_owned());
        upsert_camera(&path, &cam).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("{secret:TAPO_CLOUD_PASS}"));
        assert!(!saved.contains("cloud-secret"));

        let before = std::fs::read(&path).unwrap();
        let mut invalid = cam.clone();
        invalid.tapo.as_mut().unwrap().event_poll_interval_secs = Some(0);
        assert!(upsert_camera(&path, &invalid).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        cam.tapo = None;
        upsert_camera(&path, &cam).unwrap();
        let cleared = load_cameras(&path).unwrap();
        assert!(cleared["cameras"][0].tapo.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn update_homekit_preserves_unknown_sections_secrets_checks_revision_and_survives_update_settings()
     {
        use crate::homekit::config::{
            CameraHomeKitConfig, HomeKitConfig, HomeKitProfile, HomeKitStreamPreference,
        };

        let dir =
            std::env::temp_dir().join(format!("keeppeek-homekit-update-{}", rand::random::<u64>()));
        let path = dir.join("config.toml");
        write_private_file(
            &path,
            br#"
                host = "0.0.0.0"
                port = 8081

                [custom_unknown]
                keep = "preserved"

                [cameras.front]
                ip = "192.0.2.10"
                username = "{secret:CAM_USER}"
                password = "{secret:CAM_PASS}"
            "#,
        )
        .unwrap();
        write_private_file(
            &secrets_path(&path),
            br#"
                CAM_USER = "operator"
                CAM_PASS = "super-secret"
            "#,
        )
        .unwrap();

        let initial = load_config(&path).unwrap();
        assert_eq!(initial.homekit, HomeKitConfig::default());

        let mut next = HomeKitConfig {
            enabled: true,
            bind: "192.168.1.20".to_owned(),
            port_start: 32_100,
            port_end: 32_131,
            profile: HomeKitProfile::Legacy,
            revision: 0,
            cameras: BTreeMap::new(),
        };
        next.cameras.insert(
            "cam-front-uuid".to_owned(),
            CameraHomeKitConfig {
                enabled: true,
                name: Some("Front Porch".to_owned()),
                port: Some(32_200),
                stream_preference: HomeKitStreamPreference::Main,
                audio_enabled: true,
                motion_enabled: false,
            },
        );
        next.cameras
            .insert("cam-back-uuid".to_owned(), CameraHomeKitConfig::default());

        let saved = update_homekit(&path, next.clone(), Some(0)).unwrap();
        assert_eq!(saved.homekit.revision, 1);
        assert!(saved.homekit.is_camera_exported("cam-front-uuid"));
        assert!(!saved.homekit.is_camera_exported("cam-back-uuid"));

        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("[custom_unknown]"));
        assert!(raw.contains("keep = \"preserved\""));
        assert!(raw.contains("{secret:CAM_USER}"));
        assert!(raw.contains("{secret:CAM_PASS}"));
        assert!(!raw.contains("super-secret"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Stale expected_revision must fail with RevisionConflict and leave disk untouched.
        let before_conflict = std::fs::read(&path).unwrap();
        let conflict = match update_homekit(&path, next.clone(), Some(0)) {
            Err(error) => error,
            Ok(_) => panic!("stale expected_revision must fail"),
        };
        assert!(matches!(
            conflict,
            UpdateHomeKitError::RevisionConflict {
                expected: 0,
                current: 1
            }
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before_conflict);

        // Invalid candidate must fail without modifying disk.
        let mut invalid = next.clone();
        invalid.bind = "not-an-ip".to_owned();
        assert!(update_homekit(&path, invalid, Some(1)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before_conflict);

        // Runtime settings update must preserve [homekit] intact.
        let mut runtime_cfg = load_config(&path).unwrap();
        runtime_cfg.port = 8089;
        let after_settings = update_settings(&path, &runtime_cfg).unwrap();
        assert_eq!(after_settings.port, 8089);
        assert_eq!(after_settings.homekit, saved.homekit);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_site_timezone_validates_bounds_and_rejects_invalid_inputs() {
        assert!(ServerConfig::default().is_default());
        assert!(ServerConfig::default().validate().is_ok());

        for valid in [
            "UTC",
            "America/Los_Angeles",
            "Asia/Kolkata",
            "Asia/Kathmandu",
        ] {
            let cfg = ServerConfig {
                site_timezone: Some(valid.to_owned()),
            };
            assert!(!cfg.is_default(), "{valid}");
            assert!(cfg.validate().is_ok(), "{valid}");
        }

        let oversized = "A".repeat(crate::health::MAX_TIMEZONE_NAME_BYTES + 1);
        for invalid in [
            "",
            "   ",
            " America/Los_Angeles",
            "America/Los_Angeles ",
            "UTC\n",
            "America/Los_Angeles\0",
            "America/Los_Angeles\x7f",
            oversized.as_str(),
            "Mars/Olympus",
        ] {
            let cfg = ServerConfig {
                site_timezone: Some(invalid.to_owned()),
            };
            assert!(cfg.validate().is_err(), "must reject {invalid:?}");
        }

        assert!(toml::from_str::<ServerConfig>(r#"unexpected = true"#).is_err());

        let invalid_table: toml::Table = toml::from_str(
            r#"
                [server]
                site_timezone = "Mars/Olympus"
            "#,
        )
        .unwrap();
        let secrets = Secrets::default();
        assert!(config_from_table_for_test(&invalid_table).is_err());

        let dir =
            std::env::temp_dir().join(format!("keeppeek-server-tz-err-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert!(
            validated_configuration_table_with_secrets(&path, &invalid_table, &secrets).is_err()
        );
        std::fs::write(&path, "[server]\nsite_timezone = \"Mars/Olympus\"\n").unwrap();
        assert!(load_from_path(path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_section_is_reserved_omitted_by_default_and_preserved_across_settings_update() {
        assert!(is_reserved_section("server"));

        let default_toml = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(!default_toml.contains("[server]"));

        let root: toml::Table = toml::from_str(
            r#"
                [server]
                site_timezone = "America/Los_Angeles"
            "#,
        )
        .unwrap();
        let secrets = Secrets::default();
        assert!(cameras_from_table(&root, &secrets).unwrap().is_empty());
        assert!(
            camera_profile_identities_from_table(&root, &secrets)
                .unwrap()
                .is_empty()
        );

        let dir =
            std::env::temp_dir().join(format!("keeppeek-server-tz-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(not(windows))]
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r#"host = "127.0.0.1"
port = 8081

[server]
site_timezone = "America/Los_Angeles"
"#,
        )
        .unwrap();

        let (mut loaded, _) = load_from_path(path.clone()).unwrap();
        assert_eq!(
            loaded.server.site_timezone.as_deref(),
            Some("America/Los_Angeles")
        );
        assert!(loaded.camera_configurations().unwrap().is_empty());

        loaded.port = 8082;
        loaded.server = ServerConfig::default();
        let saved = update_settings_with_volume_draft(&path, &loaded, None, None).unwrap();
        assert_eq!(saved.port, 8082);
        assert_eq!(
            saved.server.site_timezone.as_deref(),
            Some("America/Los_Angeles")
        );
        let persisted = std::fs::read_to_string(&path).unwrap();
        assert!(persisted.contains("site_timezone = \"America/Los_Angeles\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn service_bootstrap_ignores_unknown_fields_and_reports_syntax_errors() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-service-bootstrap-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let missing = load_service_bootstrap_from_path(dir.join("missing.toml"));
        assert_eq!(missing.config_error, None);
        assert_eq!(missing.logging_service, ServiceLogDestination::File);
        assert_eq!(missing.host, None);
        assert_eq!(missing.port, None);

        let future_path = dir.join("future.toml");
        std::fs::write(
            &future_path,
            r#"host = "127.0.0.1"
port = 9091

[logging]
service = "event_log"
unknown_log_key = true

[server]
site_timezone = "UTC"
future_unknown_field = "must-not-break-older-service"

[brand_new_section]
enabled = true
"#,
        )
        .unwrap();
        let future = load_service_bootstrap_from_path(future_path);
        assert_eq!(future.config_error, None);
        assert_eq!(future.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(future.port, Some(9091));
        assert_eq!(future.logging_service, ServiceLogDestination::EventLog);

        let broken_path = dir.join("broken.toml");
        std::fs::write(&broken_path, "host = [unclosed").unwrap();
        let broken = load_service_bootstrap_from_path(broken_path);
        assert!(
            broken
                .config_error
                .as_deref()
                .is_some_and(|message| message.contains("invalid TOML")),
            "expected TOML syntax error, got {:?}",
            broken.config_error
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn webrtc_config_round_trip_defaults_validation_and_reserved_section() {
        assert!(is_reserved_section("webrtc"));

        let default_cfg = Config::default();
        assert_eq!(default_cfg.webrtc.udp_port, DEFAULT_WEBRTC_UDP_PORT);
        assert_eq!(default_cfg.webrtc.nat_mapping, WebRtcNatMappingMode::Auto);
        assert_eq!(default_cfg.webrtc.public_ip, None);
        assert!(default_cfg.webrtc.is_default());
        assert!(!default_cfg.webrtc.network_config(false).nat_mapping);
        assert!(default_cfg.webrtc.network_config(true).nat_mapping);

        let serialized_default = toml::to_string_pretty(&default_cfg).unwrap();
        assert!(!serialized_default.contains("[webrtc]"));

        let parsed_table: toml::Table = toml::from_str(
            r#"
[webrtc]
udp_port = 8555
nat_mapping = "enabled"
public_ip = "203.0.113.7"
"#,
        )
        .unwrap();
        let parsed = config_from_table_for_test(&parsed_table).unwrap();
        assert_eq!(parsed.webrtc.udp_port, 8555);
        assert_eq!(parsed.webrtc.nat_mapping, WebRtcNatMappingMode::Enabled);
        assert_eq!(
            parsed.webrtc.public_ip,
            Some("203.0.113.7".parse::<Ipv4Addr>().unwrap())
        );
        assert!(parsed.webrtc.network_config(false).nat_mapping);
        assert!(!parsed.webrtc.is_default());

        for bad_ip in ["0.0.0.0", "127.0.0.1", "192.168.1.5", "100.64.1.2", "::1"] {
            let invalid_table: toml::Table =
                toml::from_str(&format!("[webrtc]\npublic_ip = \"{bad_ip}\"\n")).unwrap();
            assert!(
                config_from_table_for_test(&invalid_table).is_err(),
                "expected webrtc.public_ip = {bad_ip} to fail validation"
            );
        }

        let unknown_key: toml::Table = toml::from_str(
            r#"
[webrtc]
unknown_option = true
"#,
        )
        .unwrap();
        assert!(config_from_table_for_test(&unknown_key).is_err());
    }
}
