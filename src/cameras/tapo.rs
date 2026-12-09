//! TP-Link Tapo camera configuration, TLS policy, control pooling, and read-only enrichment.

use std::collections::HashMap;
use std::fmt;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ::tapo::blocking::{ControlClient, ControlTransport};
use ::tapo::credentials::{CameraCredentials, KlapCredentials};
use ::tapo::model::{ChildDevice, DeviceInfo as TapoDeviceInfo};
use ::tapo::tls::TlsPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::identify::is_tapo_camera_identity;
use super::{
    Camera, CameraBackend, CameraBrand, CameraConfig, DiscoveredCamera, MediaProfile, PtzInfo,
    PtzPreset, clean_identity_text, credential_free_rtsp_url, network, record_endpoint_port,
};

const CONTROL_POOL_ENTRIES_MAX: usize = 256;
const CREDENTIAL_FIELD_BYTES_MAX: usize = 1024;
const CHILD_DEVICE_ID_BYTES_MAX: usize = 128;
const EVENT_POLL_INTERVAL_SECS_MAX: u64 = 86_400;
const MEDIA_CHANNEL_MAX: u32 = 15;
const PTZ_STEP_MS_MIN: u64 = 50;
const PTZ_STEP_MS_MAX: u64 = 10_000;
const RTSP_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const DUAL_LENS_STREAMS: [&str; 2] = ["stream6", "stream7"];

const _: () = {
    assert!(CONTROL_POOL_ENTRIES_MAX > 0);
    assert!(CREDENTIAL_FIELD_BYTES_MAX >= 64);
    assert!(PTZ_STEP_MS_MIN > 0 && PTZ_STEP_MS_MIN <= PTZ_STEP_MS_MAX);
};

/// Resolves `{secret:KEY}` references in Tapo configuration strings.
pub trait ResolveSecrets {
    /// Resolves any secret references inside `raw` into a plaintext string.
    ///
    /// # Errors
    /// Returns an error if a secret reference is malformed or missing.
    fn resolve_secret_str(&self, raw: &str) -> anyhow::Result<String>;
}

impl<F> ResolveSecrets for F
where
    F: Fn(&str) -> anyhow::Result<String>,
{
    fn resolve_secret_str(&self, raw: &str) -> anyhow::Result<String> {
        self(raw)
    }
}

/// Tapo control transport protocol configured under `[cameras.<id>.tapo]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TapoControlProtocol {
    /// Select KLAP on port 80 or Legacy HTTPS on other control ports.
    #[default]
    Auto,
    /// Legacy HTTPS control on TCP 443 (`encrypt_type=3` or hashed login).
    LegacyHttps,
    /// KLAP v1 HTTP control protocol on TCP 80.
    KlapV1,
    /// KLAP v2 HTTP control protocol on TCP 80.
    KlapV2,
    /// KLAP v1 with automatic fallback to v2 on expected v1 rejection.
    KlapAuto,
}

impl TapoControlProtocol {
    /// Returns the default TCP control port for this protocol.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Auto | Self::LegacyHttps => 443,
            Self::KlapV1 | Self::KlapV2 | Self::KlapAuto => 80,
        }
    }

    /// Returns whether this protocol uses KLAP transport for `control_port`.
    #[must_use]
    pub const fn uses_klap(self, control_port: u16) -> bool {
        match self {
            Self::KlapV1 | Self::KlapV2 | Self::KlapAuto => true,
            Self::LegacyHttps => false,
            Self::Auto => control_port == 80,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::LegacyHttps => "legacy_https",
            Self::KlapV1 => "klap_v1",
            Self::KlapV2 => "klap_v2",
            Self::KlapAuto => "klap_auto",
        }
    }
}

/// Tapo media ingress transport preference under `[cameras.<id>.tapo]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TapoMediaBackend {
    /// Standard Retina RTSP ingress on port 554.
    #[default]
    #[serde(rename = "rtsp")]
    Rtsp,
    /// Tapo proprietary TCP 8800 media stream for non-RTSP or battery cameras.
    #[serde(rename = "tapo-8800")]
    Tapo8800,
}

impl TapoMediaBackend {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Rtsp => "rtsp",
            Self::Tapo8800 => "tapo-8800",
        }
    }
}

/// Explicit TLS verification mode for Tapo HTTPS control endpoints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TapoTlsMode {
    /// Pin the exact 64-hex SHA-256 digest of the leaf certificate.
    PinnedSha256,
    /// Verify the certificate chain against system/WebPKI root certificates.
    #[default]
    Strict,
    /// Accept self-signed certificates on a trusted local network.
    InsecureLocal,
}

impl TapoTlsMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::PinnedSha256 => "pinned_sha256",
            Self::Strict => "strict",
            Self::InsecureLocal => "insecure_local",
        }
    }
}

/// Per-camera TP-Link Tapo configuration stored under `[cameras.<id>.tapo]`.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TapoCameraConfig {
    /// Preferred Tapo control protocol (`auto`, `legacy_https`, `klap_v1`, `klap_v2`, `klap_auto`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<TapoControlProtocol>,
    /// TCP control port override (defaults to 443 for Legacy HTTPS or 80 for KLAP).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_port: Option<u16>,
    /// TCP media port override (defaults to 8800).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_port: Option<u16>,
    /// Media transport preference (`rtsp` default, or `tapo-8800` for non-RTSP cameras).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_backend: Option<TapoMediaBackend>,
    /// Camera Account username override for RTSP, ONVIF, and port 8800.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_username: Option<String>,
    /// Camera Account password override for RTSP, ONVIF, and port 8800.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_password: Option<String>,
    /// TP-Link Cloud email for port 443/80 control authentication.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_email: Option<String>,
    /// TP-Link Cloud password for port 443/80 control authentication.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_password: Option<String>,
    /// Explicit TLS verification mode (`pinned_sha256`, `strict`, `insecure_local`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_mode: Option<TapoTlsMode>,
    /// Expected 64-hex SHA-256 fingerprint of the camera leaf TLS certificate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_sha256: Option<String>,
    /// Hub child `device_id` when this camera is paired behind an H200/H100 hub.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_device_id: Option<String>,
    /// Optional bounded `searchDetectionList` event reconciliation interval in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_poll_interval_secs: Option<u64>,
    /// Optional bounded PTZ step cadence in milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ptz_step_ms: Option<u64>,
    /// Opt-in flag enabling the unauthenticated best-effort UDP 20005 doorbell listener.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doorbell_listen_udp: Option<bool>,
    /// Opt-in flag enabling `stream6` and `stream7` RTSP probing for dual-lens models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dual_lens: Option<bool>,
    /// Optional TCP `8800` preview stream channel selector (`0..=15`) for multi-lens cameras.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_channel: Option<u32>,
}

impl fmt::Debug for TapoCameraConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TapoCameraConfig")
            .field("protocol", &self.protocol)
            .field("control_port", &self.control_port)
            .field("media_port", &self.media_port)
            .field("media_backend", &self.media_backend)
            .field(
                "account_username_configured",
                &self.account_username.is_some(),
            )
            .field(
                "account_password_configured",
                &self.account_password.is_some(),
            )
            .field("cloud_email_configured", &self.cloud_email.is_some())
            .field("cloud_password_configured", &self.cloud_password.is_some())
            .field("tls_mode", &self.tls_mode)
            .field("tls_sha256_configured", &self.tls_sha256.is_some())
            .field("child_device_id", &self.child_device_id)
            .field("event_poll_interval_secs", &self.event_poll_interval_secs)
            .field("ptz_step_ms", &self.ptz_step_ms)
            .field("doorbell_listen_udp", &self.doorbell_listen_udp)
            .field("dual_lens", &self.dual_lens)
            .field("media_channel", &self.media_channel)
            .finish()
    }
}

impl fmt::Display for TapoCameraConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "tapo(protocol={}, media_backend={}, tls_mode={})",
            self.protocol.unwrap_or_default().as_str(),
            self.effective_media_backend().as_str(),
            self.effective_tls_mode().as_str(),
        )
    }
}

impl TapoCameraConfig {
    /// Returns the effective control protocol (defaults to [`TapoControlProtocol::Auto`]).
    #[must_use]
    pub const fn effective_protocol(&self) -> TapoControlProtocol {
        match self.protocol {
            Some(protocol) => protocol,
            None => TapoControlProtocol::Auto,
        }
    }

    /// Returns the effective TCP control port.
    #[must_use]
    pub const fn effective_control_port(&self) -> u16 {
        match self.control_port {
            Some(port) => port,
            None => self.effective_protocol().default_port(),
        }
    }

    /// Returns the effective TCP media port (defaults to `8800`).
    #[must_use]
    pub const fn effective_media_port(&self) -> u16 {
        match self.media_port {
            Some(port) => port,
            None => 8800,
        }
    }

    /// Returns the effective media backend (defaults to [`TapoMediaBackend::Rtsp`]).
    #[must_use]
    pub const fn effective_media_backend(&self) -> TapoMediaBackend {
        match self.media_backend {
            Some(backend) => backend,
            None => TapoMediaBackend::Rtsp,
        }
    }

    /// Returns the effective TLS mode, defaulting to [`TapoTlsMode::PinnedSha256`] when a pin is set.
    #[must_use]
    pub const fn effective_tls_mode(&self) -> TapoTlsMode {
        match (self.tls_mode, &self.tls_sha256) {
            (Some(mode), _) => mode,
            (None, Some(_)) => TapoTlsMode::PinnedSha256,
            (None, None) => TapoTlsMode::Strict,
        }
    }

    /// Returns true when both TP-Link Cloud email and password are configured.
    #[must_use]
    pub const fn has_cloud_credentials(&self) -> bool {
        self.cloud_email.is_some() && self.cloud_password.is_some()
    }

    /// Returns true when required control credentials exist for the effective Tapo protocol.
    #[must_use]
    pub const fn has_control_credentials(&self) -> bool {
        if self
            .effective_protocol()
            .uses_klap(self.effective_control_port())
        {
            self.has_cloud_credentials()
        } else {
            self.cloud_password.is_some()
        }
    }

    /// Returns literal credential values so log and MCP redactors can scrub them.
    #[must_use]
    pub fn redaction_values(&self) -> Vec<String> {
        [
            self.account_username.as_deref(),
            self.account_password.as_deref(),
            self.cloud_email.as_deref(),
            self.cloud_password.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty() && !value.contains("{secret:"))
        .map(str::to_owned)
        .collect()
    }

    /// Resolves any `{secret:KEY}` references in Tapo string fields via `resolver`.
    ///
    /// # Errors
    /// Returns an error if secret resolution fails for any field.
    pub fn resolve_secrets(&self, resolver: &impl ResolveSecrets) -> anyhow::Result<Self> {
        let mut resolved = self.clone();
        resolve_opt(&mut resolved.account_username, resolver)?;
        resolve_opt(&mut resolved.account_password, resolver)?;
        resolve_opt(&mut resolved.cloud_email, resolver)?;
        resolve_opt(&mut resolved.cloud_password, resolver)?;
        resolve_opt(&mut resolved.tls_sha256, resolver)?;
        resolve_opt(&mut resolved.child_device_id, resolver)?;
        Ok(resolved)
    }

    /// Validates all configured bounds, credential fields, and TLS policy fields.
    ///
    /// # Errors
    /// Rejects zero ports, empty or `"none"` credentials, control characters, out-of-range
    /// intervals, or conflicting/malformed TLS pinning configuration.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.control_port == Some(0) {
            anyhow::bail!("tapo.control_port must be nonzero");
        }
        if self.media_port == Some(0) {
            anyhow::bail!("tapo.media_port must be nonzero");
        }
        if let Some(username) = self.account_username.as_deref() {
            validate_username_field("tapo.account_username", username, true)?;
        }
        if let Some(password) = self.account_password.as_deref() {
            validate_secret_field("tapo.account_password", password)?;
        }
        if let Some(email) = self.cloud_email.as_deref() {
            validate_username_field("tapo.cloud_email", email, false)?;
        }
        if let Some(password) = self.cloud_password.as_deref() {
            validate_secret_field("tapo.cloud_password", password)?;
        }
        if let Some(child_id) = self.child_device_id.as_deref() {
            validate_child_device_id(child_id)?;
        }
        validate_numeric_cadences(
            self.event_poll_interval_secs,
            self.ptz_step_ms,
            self.media_channel,
        )?;
        let _ = TapoTlsPolicy::resolve(self.tls_mode, self.tls_sha256.as_deref())?;
        if self
            .effective_protocol()
            .uses_klap(self.effective_control_port())
            && (self.tls_sha256.is_some() || self.tls_mode == Some(TapoTlsMode::PinnedSha256))
        {
            anyhow::bail!(
                "tapo.tls_sha256 and tapo.tls_mode = 'pinned_sha256' require legacy HTTPS (not plain HTTP KLAP)"
            );
        }
        Ok(())
    }
}

fn resolve_opt(slot: &mut Option<String>, resolver: &impl ResolveSecrets) -> anyhow::Result<()> {
    if let Some(raw) = slot.as_deref() {
        *slot = Some(resolver.resolve_secret_str(raw)?);
    }
    Ok(())
}

fn validate_secret_field(field_name: &str, value: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!value.is_empty(), "{field_name} must not be empty");
    anyhow::ensure!(
        value.len() <= CREDENTIAL_FIELD_BYTES_MAX,
        "{field_name} exceeds {CREDENTIAL_FIELD_BYTES_MAX} bytes"
    );
    anyhow::ensure!(
        !value.bytes().any(|byte| byte.is_ascii_control()),
        "{field_name} must not contain control characters"
    );
    Ok(())
}

fn validate_username_field(
    field_name: &str,
    value: &str,
    reject_digest_delimiters: bool,
) -> anyhow::Result<()> {
    validate_secret_field(field_name, value)?;
    anyhow::ensure!(
        !value.trim().is_empty(),
        "{field_name} must not be whitespace-only"
    );
    anyhow::ensure!(
        !value.eq_ignore_ascii_case("none"),
        "{field_name} cannot be \"none\""
    );
    if reject_digest_delimiters {
        anyhow::ensure!(
            !value
                .bytes()
                .any(|byte| matches!(byte, b'"' | b'\\' | b':')),
            "{field_name} contains unsupported credential characters"
        );
    }
    Ok(())
}

fn validate_child_device_id(child_id: &str) -> anyhow::Result<()> {
    let trimmed = child_id.trim();
    anyhow::ensure!(
        !trimmed.is_empty(),
        "tapo.child_device_id must not be empty"
    );
    anyhow::ensure!(
        child_id.len() <= CHILD_DEVICE_ID_BYTES_MAX,
        "tapo.child_device_id exceeds {CHILD_DEVICE_ID_BYTES_MAX} bytes"
    );
    anyhow::ensure!(
        !child_id.bytes().any(|byte| byte.is_ascii_control()),
        "tapo.child_device_id must not contain control characters"
    );
    Ok(())
}

fn validate_numeric_cadences(
    event_poll_interval_secs: Option<u64>,
    ptz_step_ms: Option<u64>,
    media_channel: Option<u32>,
) -> anyhow::Result<()> {
    if let Some(secs) = event_poll_interval_secs {
        anyhow::ensure!(
            (1..=EVENT_POLL_INTERVAL_SECS_MAX).contains(&secs),
            "tapo.event_poll_interval_secs must be between 1 and {EVENT_POLL_INTERVAL_SECS_MAX}"
        );
    }
    if let Some(step_ms) = ptz_step_ms {
        anyhow::ensure!(
            (PTZ_STEP_MS_MIN..=PTZ_STEP_MS_MAX).contains(&step_ms),
            "tapo.ptz_step_ms must be between {PTZ_STEP_MS_MIN} and {PTZ_STEP_MS_MAX}"
        );
    }
    if let Some(channel) = media_channel {
        anyhow::ensure!(
            channel <= MEDIA_CHANNEL_MAX,
            "tapo.media_channel must be at most {MEDIA_CHANNEL_MAX}"
        );
    }
    Ok(())
}

/// Fail-closed TLS policy resolver for Tapo HTTPS endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapoTlsPolicy;

impl TapoTlsPolicy {
    /// Resolves `tls_mode` and `tls_sha256` into a [`TlsPolicy`].
    ///
    /// Defaults to [`TlsPolicy::Strict`] unless a 64-hex pin is provided or
    /// [`TapoTlsMode::InsecureLocal`] is selected explicitly.
    ///
    /// # Errors
    /// Rejects malformed pins, `pinned_sha256` without a pin, or `strict` combined with a pin.
    pub fn resolve(
        mode: Option<TapoTlsMode>,
        tls_sha256: Option<&str>,
    ) -> anyhow::Result<TlsPolicy> {
        let parsed_pin = tls_sha256.map(parse_sha256_pin).transpose()?;
        match (mode, parsed_pin) {
            (Some(TapoTlsMode::Strict), Some(_)) => {
                anyhow::bail!("tapo.tls_mode = \"strict\" cannot be combined with tapo.tls_sha256")
            }
            (Some(TapoTlsMode::Strict) | None, None) => Ok(TlsPolicy::Strict),
            (Some(TapoTlsMode::PinnedSha256), None) => {
                anyhow::bail!("tapo.tls_mode = \"pinned_sha256\" requires tapo.tls_sha256")
            }
            (Some(TapoTlsMode::PinnedSha256) | None, Some(pin)) => Ok(TlsPolicy::PinnedSha256(pin)),
            (Some(TapoTlsMode::InsecureLocal), _) => Ok(TlsPolicy::InsecureLocal),
        }
    }

    /// Resolves the effective [`TlsPolicy`] from a [`TapoCameraConfig`].
    ///
    /// # Errors
    /// Propagates validation failures from [`TapoTlsPolicy::resolve`].
    pub fn from_config(config: &TapoCameraConfig) -> anyhow::Result<TlsPolicy> {
        Self::resolve(config.tls_mode, config.tls_sha256.as_deref())
    }
}

fn parse_sha256_pin(raw: &str) -> anyhow::Result<[u8; 32]> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        trimmed.len() == 64 && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "tapo.tls_sha256 must be a 64-character hexadecimal SHA-256 digest"
    );
    let mut out = [0_u8; 32];
    for (idx, byte) in out.iter_mut().enumerate() {
        let pair = &trimmed[idx * 2..idx * 2 + 2];
        *byte = u8::from_str_radix(pair, 16)
            .map_err(|_| anyhow::anyhow!("tapo.tls_sha256 contains invalid hex digits"))?;
    }
    Ok(out)
}

/// Physical Tapo endpoint key for serialized [`TapoControlPool`] sharing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TapoControlKey {
    /// Camera or hub host string.
    pub host: String,
    /// TCP control port (`443` for Legacy HTTPS, `80` for KLAP).
    pub control_port: u16,
    /// Configured Tapo control protocol mode.
    pub protocol: TapoControlProtocol,
}

impl TapoControlKey {
    /// Builds the physical control pool key for `config` using `tapo_cfg`.
    #[must_use]
    pub fn from_camera_config(config: &CameraConfig, tapo_cfg: &TapoCameraConfig) -> Self {
        Self {
            host: config.ip.to_string(),
            control_port: tapo_cfg.effective_control_port(),
            protocol: tapo_cfg.effective_protocol(),
        }
    }
}

struct PoolEntry {
    fingerprint: [u8; 32],
    client: Arc<ControlClient>,
}

/// Process-wide or test-scoped pool sharing one serialized [`ControlClient`] per physical device.
///
/// Concurrent callers (enrichment, PTZ, MCP settings, H200 hub children, and event
/// reconciliation) share one worker queue, monotonic `seq`, session state, and lockout window.
#[derive(Default)]
pub struct TapoControlPool {
    entries: Mutex<HashMap<TapoControlKey, PoolEntry>>,
}

impl fmt::Debug for TapoControlPool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TapoControlPool")
            .field("entry_count", &self.len())
            .finish()
    }
}

impl TapoControlPool {
    /// Creates an empty control pool (useful for isolated tests).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the shared process-wide Tapo control pool.
    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<TapoControlPool> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    /// Returns the number of cached physical device clients.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns true when no physical device clients are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Removes a cached physical device client if present.
    pub fn invalidate(&self, key: &TapoControlKey) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(key)
            .is_some()
    }

    /// Returns or builds the shared [`ControlClient`] for `config`.
    ///
    /// Also returns `(key, is_klap)` so callers know whether to send KLAP or Legacy methods.
    ///
    /// # Errors
    /// Fails if Tapo control credentials are missing/invalid, TLS policy is invalid, or
    /// the pool reaches its bounded entry cap.
    pub fn get_or_create_for_camera(
        &self,
        config: &CameraConfig,
    ) -> anyhow::Result<(TapoControlKey, bool, Arc<ControlClient>)> {
        let tapo_cfg = config
            .tapo
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("tapo configuration is absent"))?;
        let spec = build_control_spec(config, tapo_cfg)?;
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = entries.get(&spec.key)
            && existing.fingerprint == spec.fingerprint
        {
            return Ok((spec.key, spec.is_klap, Arc::clone(&existing.client)));
        }
        if entries.len() >= CONTROL_POOL_ENTRIES_MAX && !entries.contains_key(&spec.key) {
            anyhow::bail!("tapo control pool capacity ({CONTROL_POOL_ENTRIES_MAX}) exceeded");
        }
        let client = Arc::new(
            ControlClient::builder(&spec.origin, spec.transport)
                .tls_policy(spec.tls_policy)
                .build()?,
        );
        entries.insert(
            spec.key.clone(),
            PoolEntry {
                fingerprint: spec.fingerprint,
                client: Arc::clone(&client),
            },
        );
        Ok((spec.key, spec.is_klap, client))
    }
}

struct ControlClientSpec {
    key: TapoControlKey,
    origin: String,
    transport: ControlTransport,
    tls_policy: TlsPolicy,
    is_klap: bool,
    fingerprint: [u8; 32],
}

fn build_control_spec(
    config: &CameraConfig,
    tapo_cfg: &TapoCameraConfig,
) -> anyhow::Result<ControlClientSpec> {
    tapo_cfg.validate()?;
    let key = TapoControlKey::from_camera_config(config, tapo_cfg);
    let is_klap = key.protocol.uses_klap(key.control_port);
    let tls_policy = TapoTlsPolicy::from_config(tapo_cfg)?;
    let (user, pass) = resolve_control_credentials(config, tapo_cfg, is_klap)?;
    let addr = SocketAddr::new(config.ip, key.control_port);
    let origin = if is_klap {
        format!("http://{addr}")
    } else {
        format!("https://{addr}")
    };
    let transport = if is_klap {
        let creds = KlapCredentials::new(user, pass)?;
        match key.protocol {
            TapoControlProtocol::KlapV1 => ControlTransport::KlapV1(creds),
            TapoControlProtocol::KlapV2 => ControlTransport::KlapV2(creds),
            TapoControlProtocol::KlapAuto | TapoControlProtocol::Auto => {
                ControlTransport::KlapAuto(creds)
            }
            TapoControlProtocol::LegacyHttps => {
                unreachable!("legacy_https never uses KLAP")
            }
        }
    } else {
        let creds = CameraCredentials::new(user, pass)?;
        ControlTransport::LegacyHttps(creds)
    };
    let fingerprint = hash_control_spec(&key, is_klap, tls_policy, user, pass);
    Ok(ControlClientSpec {
        key,
        origin,
        transport,
        tls_policy,
        is_klap,
        fingerprint,
    })
}

fn resolve_control_credentials<'a>(
    config: &'a CameraConfig,
    tapo_cfg: &'a TapoCameraConfig,
    is_klap: bool,
) -> anyhow::Result<(&'a str, &'a str)> {
    if is_klap {
        if let (Some(email), Some(password)) = (
            tapo_cfg.cloud_email.as_deref(),
            tapo_cfg.cloud_password.as_deref(),
        ) {
            return Ok((email, password));
        }
        anyhow::bail!("tapo KLAP control requires both cloud_email and cloud_password")
    }
    if let Some(password) = tapo_cfg.cloud_password.as_deref() {
        return Ok(("admin", password));
    }
    if tapo_cfg.protocol == Some(TapoControlProtocol::LegacyHttps) {
        let user = tapo_cfg
            .account_username
            .as_deref()
            .unwrap_or(&config.username);
        let pass = tapo_cfg
            .account_password
            .as_deref()
            .unwrap_or(&config.password);
        if !user.is_empty() && !pass.is_empty() {
            return Ok((user, pass));
        }
    }
    anyhow::bail!(
        "tapo Legacy HTTPS control requires cloud_password (or explicit account credentials)"
    )
}

fn hash_control_spec(
    key: &TapoControlKey,
    is_klap: bool,
    tls_policy: TlsPolicy,
    username: &str,
    password: &str,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(key.host.as_bytes());
    hasher.update(key.control_port.to_le_bytes());
    hasher.update([u8::from(is_klap)]);
    hasher.update(key.protocol.as_str().as_bytes());
    match tls_policy {
        TlsPolicy::Strict => hasher.update([0_u8]),
        TlsPolicy::PinnedSha256(pin) => {
            hasher.update([1_u8]);
            hasher.update(pin);
        }
        TlsPolicy::InsecureLocal => hasher.update([2_u8]),
    }
    hasher.update((username.len() as u64).to_le_bytes());
    hasher.update(username.as_bytes());
    hasher.update((password.len() as u64).to_le_bytes());
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// Derives validated Camera Account credentials for RTSP, ONVIF, and port 8800.
///
/// # Errors
/// Returns an error if the effective username or password is empty, `"none"`, or invalid.
pub fn camera_account_credentials(config: &CameraConfig) -> anyhow::Result<CameraCredentials> {
    let tapo = config.tapo.as_ref();
    let username = tapo
        .and_then(|cfg| cfg.account_username.as_deref())
        .unwrap_or(&config.username);
    let password = tapo
        .and_then(|cfg| cfg.account_password.as_deref())
        .unwrap_or(&config.password);
    Ok(CameraCredentials::new(username, password)?)
}

/// Stable logical identity for a Tapo hub child device paired via `getChildDeviceList`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TapoChildIdentity {
    /// Stable hub-assigned child device ID (`child.device_id`).
    pub child_device_id: String,
    /// Normalized parent hub MAC address when known.
    pub parent_mac: Option<String>,
    /// Parent hub serial or device ID when known.
    pub parent_serial: Option<String>,
    /// Observed position in the latest `getChildDeviceList` response (diagnostic only).
    pub tapo_index: Option<usize>,
}

impl TapoChildIdentity {
    /// Returns a stable logical storage key invariant to `getChildDeviceList` reordering.
    #[must_use]
    pub fn stable_key(&self) -> String {
        let parent = self
            .parent_mac
            .as_deref()
            .or(self.parent_serial.as_deref())
            .unwrap_or("hub");
        format!("tapo:{parent}:{}", self.child_device_id)
    }
}

/// Resolves a hub child device strictly by `child.device_id`, independent of array ordering.
#[must_use]
pub fn resolve_hub_child<'a>(
    children: &'a [ChildDevice],
    child_device_id: &str,
    parent_mac: Option<&str>,
    parent_serial: Option<&str>,
) -> Option<(&'a ChildDevice, TapoChildIdentity)> {
    let target = child_device_id.trim();
    if target.is_empty() {
        return None;
    }
    children
        .iter()
        .enumerate()
        .find(|(_, child)| child.device_id == target)
        .map(|(index, child)| {
            let identity = TapoChildIdentity {
                child_device_id: child.device_id.clone(),
                parent_mac: parent_mac.and_then(clean_identity_text),
                parent_serial: parent_serial.and_then(clean_identity_text),
                tapo_index: Some(index),
            };
            (child, identity)
        })
}

/// Diagnostic outcome returned by [`enrich_camera_with_pool`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TapoEnrichmentOutcome {
    /// True if Tapo control queries or dual-lens stream probes succeeded.
    pub enriched: bool,
    /// Non-fatal diagnostic summary if Tapo control enrichment failed.
    pub diagnostic: Option<String>,
    /// Resolved hub child logical identity when `child_device_id` matched.
    pub child_identity: Option<TapoChildIdentity>,
    /// Discovered dual-lens RTSP paths (`stream6`, `stream7`) that returned `200 DESCRIBE`.
    pub dual_lens_paths: Vec<String>,
}

/// Tapo camera brand matcher for discovery and enrichment routing.
pub struct Tapo;

impl CameraBrand for Tapo {
    fn name(&self) -> &'static str {
        "tapo"
    }

    fn claims_device(&self, name: &str, hardware: &str) -> bool {
        is_tapo_identity(Some(name), Some(hardware), &[], None)
            || is_tapo_model(hardware)
            || is_tapo_model(name)
    }

    fn discover_extra(
        &self,
        _already_claimed: &[IpAddr],
        _networks: &[network::LocalNetwork],
        _cancelled: &std::sync::atomic::AtomicBool,
    ) -> anyhow::Result<Vec<DiscoveredCamera>> {
        Ok(Vec::new())
    }
}

/// Reports whether `text` matches an authentic Tapo RTSP or port-8800 server banner.
#[must_use]
pub fn is_tapo_rtsp_banner(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.contains("tp-link rtsp server") || lower.contains("tp-link ip-camera")
}

/// Reports whether `model` matches a known TP-Link Tapo camera, hub, or doorbell model.
#[must_use]
pub fn is_tapo_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() || is_non_tapo_tplink_model(&lower) {
        return false;
    }
    if lower == "tapo"
        || lower.starts_with("tapo ")
        || lower.starts_with("tapo-")
        || lower.starts_with("tapo_")
    {
        return true;
    }
    is_bare_tapo_model_code(&lower)
}

fn is_non_tapo_tplink_model(lower: &str) -> bool {
    const EXCLUDED_PREFIXES: &[&str] = &[
        "archer", "tl-", "deco", "omada", "eap", "vigi", "kasa", "er", "sg", "re", "cpe", "ax",
    ];
    EXCLUDED_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || lower.contains("router")
        || lower.contains("switch")
}

fn is_bare_tapo_model_code(lower: &str) -> bool {
    let (prefix_len, min_digits, max_digits) = if lower.starts_with("tc") {
        (2, 2, 3)
    } else if lower.starts_with(['c', 'd', 'h']) {
        (1, 3, 3)
    } else {
        return false;
    };
    let rest = &lower[prefix_len..];
    let digit_count = rest.bytes().take_while(u8::is_ascii_digit).count();
    if !(min_digits..=max_digits).contains(&digit_count) {
        return false;
    }
    let suffix = &rest[digit_count..];
    suffix.is_empty()
        || (suffix.len() <= 3 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

/// Conservatively identifies whether a camera is a Tapo device without misclassifying routers.
#[must_use]
pub fn is_tapo_identity(
    manufacturer: Option<&str>,
    model: Option<&str>,
    clues: &[String],
    config: Option<&CameraConfig>,
) -> bool {
    is_tapo_camera_identity(manufacturer, model, clues, config)
}

/// Reports whether `[cameras.<id>.tapo]` is explicitly configured on `config`.
#[must_use]
pub const fn is_explicit_tapo_config(config: &CameraConfig) -> bool {
    config.tapo.is_some()
}

/// Reports whether read-only Tapo enrichment should run for `camera`.
#[must_use]
pub fn should_enrich(camera: &Camera) -> bool {
    if camera.is_reolink || camera.config.backend == CameraBackend::ReoProto {
        return false;
    }
    camera.config.tapo.is_some()
        || is_tapo_camera_identity(
            camera.device.manufacturer.as_deref(),
            camera.device.model.as_deref(),
            &[],
            Some(&camera.config),
        )
}

/// Enriches a Tapo camera in memory using [`TapoControlPool::global`].
pub fn enrich_camera(camera: &mut Camera) {
    let _ = enrich_camera_with_pool(camera, TapoControlPool::global());
}

/// Enriches a Tapo camera in memory and returns whether control or dual-lens enrichment succeeded.
pub fn enrich_camera_checked(camera: &mut Camera) -> bool {
    enrich_camera_with_pool(camera, TapoControlPool::global()).enriched
}

/// Enriches a Tapo camera in memory using `pool`, never breaking existing ONVIF/RTSP profiles.
pub fn enrich_camera_with_pool(
    camera: &mut Camera,
    pool: &TapoControlPool,
) -> TapoEnrichmentOutcome {
    let mut outcome = TapoEnrichmentOutcome::default();
    if !should_enrich(camera) {
        return outcome;
    }
    apply_tapo_port_defaults(camera);
    if should_probe_dual_lens(camera) {
        let added = probe_dual_lens_streams(camera);
        if !added.is_empty() {
            outcome.enriched = true;
            outcome.dual_lens_paths = added;
        }
    }
    if !has_control_credentials(&camera.config) {
        return outcome;
    }
    match enrich_via_control_pool(camera, pool) {
        Ok(child_identity) => {
            outcome.enriched = true;
            outcome.child_identity = child_identity;
        }
        Err(error) => {
            let safe_diag = error.to_string();
            tracing::warn!(
                ip = %camera.config.ip,
                diagnostic = %safe_diag,
                "Tapo control enrichment failed; preserving ONVIF/RTSP configuration"
            );
            outcome.diagnostic = Some(safe_diag);
        }
    }
    outcome
}

fn apply_tapo_port_defaults(camera: &mut Camera) {
    let Some(tapo_cfg) = &camera.config.tapo else {
        return;
    };
    if tapo_cfg.media_port.is_some()
        || tapo_cfg.effective_media_backend() == TapoMediaBackend::Tapo8800
    {
        camera
            .ports
            .media
            .get_or_insert_with(|| tapo_cfg.effective_media_port());
    }
}

fn has_control_credentials(config: &CameraConfig) -> bool {
    let Some(tapo_cfg) = &config.tapo else {
        return false;
    };
    tapo_cfg.has_control_credentials()
        || (tapo_cfg.protocol == Some(TapoControlProtocol::LegacyHttps)
            && !tapo_cfg
                .account_username
                .as_deref()
                .unwrap_or(&config.username)
                .is_empty()
            && !tapo_cfg
                .account_password
                .as_deref()
                .unwrap_or(&config.password)
                .is_empty())
}

fn enrich_via_control_pool(
    camera: &mut Camera,
    pool: &TapoControlPool,
) -> anyhow::Result<Option<TapoChildIdentity>> {
    let (key, is_klap, client) = pool.get_or_create_for_camera(&camera.config)?;
    if is_klap {
        camera.ports.http.get_or_insert(key.control_port);
    } else {
        camera.ports.https.get_or_insert(key.control_port);
    }
    let info = client.device_info(is_klap)?;
    merge_tapo_device_info(camera, &info);
    let mut child_identity = None;
    if !is_klap {
        let child_id = camera
            .config
            .tapo
            .as_ref()
            .and_then(|cfg| cfg.child_device_id.clone());
        if let Some(child_id) = child_id {
            child_identity = enrich_hub_child(camera, &client, &info, &child_id)?;
        }
        if let Ok(presets) = client.presets() {
            merge_tapo_presets(camera, presets);
        }
    }
    Ok(child_identity)
}

fn enrich_hub_child(
    camera: &mut Camera,
    client: &ControlClient,
    parent_info: &TapoDeviceInfo,
    child_device_id: &str,
) -> anyhow::Result<Option<TapoChildIdentity>> {
    let children = client.child_devices(0)?;
    let parent_mac = camera.mac_address.as_deref().or(parent_info.mac.as_deref());
    let parent_serial = camera
        .device
        .serial_number
        .as_deref()
        .or(parent_info.device_id.as_deref());
    let Some((child, identity)) =
        resolve_hub_child(&children, child_device_id, parent_mac, parent_serial)
    else {
        return Ok(None);
    };
    if let Some(model) = child.model.as_deref().and_then(clean_identity_text) {
        camera.device.model = Some(model);
    }
    if let Some(fw) = child
        .firmware_version
        .as_deref()
        .and_then(clean_identity_text)
    {
        camera.device.firmware_version = Some(fw);
    }
    if let Some(alias) = child.alias.as_deref().and_then(clean_identity_text) {
        camera.hostname.get_or_insert(alias);
    }
    if child.components.iter().any(|comp| comp.id == "ptz") {
        camera.capabilities.ptz = true;
    }
    Ok(Some(identity))
}

fn merge_tapo_device_info(camera: &mut Camera, info: &TapoDeviceInfo) {
    if is_missing_or_generic(camera.device.manufacturer.as_deref())
        && let Some(mfr) = info.manufacturer.as_deref().and_then(clean_identity_text)
    {
        camera.device.manufacturer = Some(mfr);
    }
    fill_if_missing(&mut camera.device.model, info.model.as_deref());
    fill_if_missing(
        &mut camera.device.firmware_version,
        info.firmware_version.as_deref(),
    );
    fill_if_missing(&mut camera.device.serial_number, info.device_id.as_deref());
    fill_if_missing(
        &mut camera.device.hardware_id,
        info.hardware_version.as_deref().or(info.hw_id.as_deref()),
    );
    fill_if_missing(&mut camera.hostname, info.alias.as_deref());
    if camera.mac_address.is_none()
        && let Some(mac) = info.mac.as_deref().and_then(normalize_mac_text)
    {
        camera.mac_address = Some(mac);
    }
    if info.lens_mask_supported == Some(true) {
        camera.capabilities.imaging = true;
    }
}

fn merge_tapo_presets(camera: &mut Camera, presets: Vec<::tapo::model::Preset>) {
    if presets.is_empty() {
        return;
    }
    camera.capabilities.ptz = true;
    let mapped: Vec<PtzPreset> = presets
        .into_iter()
        .map(|preset| PtzPreset {
            token: preset.id,
            name: clean_identity_text(&preset.name),
        })
        .collect();
    if let Some(existing) = &mut camera.ptz {
        if existing.presets.is_empty() {
            existing.presets = mapped;
        }
    } else {
        camera.ptz = Some(PtzInfo {
            continuous_move: true,
            presets: mapped,
            ..PtzInfo::default()
        });
    }
}

fn should_probe_dual_lens(camera: &Camera) -> bool {
    let Some(tapo_cfg) = &camera.config.tapo else {
        return false;
    };
    tapo_cfg.dual_lens == Some(true)
        && tapo_cfg.effective_media_backend() != TapoMediaBackend::Tapo8800
}

fn probe_dual_lens_streams(camera: &mut Camera) -> Vec<String> {
    let rtsp_port = effective_rtsp_port(camera);
    let Ok(creds) = camera_account_credentials(&camera.config) else {
        return Vec::new();
    };
    let mut added = Vec::new();
    for path in DUAL_LENS_STREAMS {
        let already_present = camera.profiles.iter().any(|profile| {
            profile
                .stream_uri
                .as_deref()
                .is_some_and(|uri| uri.contains(&format!("/{path}")))
        });
        if already_present {
            continue;
        }
        let uri = format_rtsp_url(camera.config.ip, rtsp_port, path);
        if rtsp_describe_is_ok(camera.config.ip, rtsp_port, &uri, &creds) {
            record_endpoint_port(&mut camera.ports, &uri);
            camera.profiles.push(MediaProfile {
                token: path.to_owned(),
                name: path.to_owned(),
                stream_uri: credential_free_rtsp_url(&uri).or(Some(uri)),
                snapshot_uri: None,
                video: None,
                audio: None,
            });
            added.push(path.to_owned());
        }
    }
    added
}

fn effective_rtsp_port(camera: &Camera) -> u16 {
    camera
        .ports
        .rtsp
        .or_else(|| {
            camera
                .config
                .main_rtsp_url
                .as_deref()
                .and_then(url_rtsp_port)
        })
        .or_else(|| {
            camera
                .profiles
                .iter()
                .filter_map(|p| p.stream_uri.as_deref())
                .find_map(url_rtsp_port)
        })
        .unwrap_or(554)
}

fn url_rtsp_port(raw: &str) -> Option<u16> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    match parsed.scheme() {
        "rtsp" => Some(parsed.port().unwrap_or(554)),
        "rtsps" => Some(parsed.port().unwrap_or(322)),
        _ => None,
    }
}

fn format_rtsp_url(ip: IpAddr, port: u16, path: &str) -> String {
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    if port == 554 {
        format!("rtsp://{host}/{path}")
    } else {
        format!("rtsp://{host}:{port}/{path}")
    }
}

fn rtsp_describe_is_ok(ip: IpAddr, port: u16, uri: &str, creds: &CameraCredentials) -> bool {
    let addr = SocketAddr::new(ip, port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, RTSP_PROBE_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(RTSP_PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RTSP_PROBE_TIMEOUT));
    let req1 = format!(
        "DESCRIBE {uri} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\nUser-Agent: KeepPeek\r\n\r\n"
    );
    if stream.write_all(req1.as_bytes()).is_err() {
        return false;
    }
    let Some(resp1) = super::identify::read_rtsp_message(&mut stream) else {
        return false;
    };
    if resp1.starts_with("RTSP/1.0 200") {
        return true;
    }
    if resp1.starts_with("RTSP/1.0 401")
        && let Some(auth) =
            super::identify::build_rtsp_auth_header(&resp1, uri, creds.username(), creds.password())
    {
        let req2 = format!(
            "DESCRIBE {uri} RTSP/1.0\r\nCSeq: 2\r\nAccept: application/sdp\r\nAuthorization: {auth}\r\nUser-Agent: KeepPeek\r\n\r\n"
        );
        if stream.write_all(req2.as_bytes()).is_ok()
            && let Some(resp2) = super::identify::read_rtsp_message(&mut stream)
        {
            return resp2.starts_with("RTSP/1.0 200");
        }
    }
    false
}

fn fill_if_missing(slot: &mut Option<String>, candidate: Option<&str>) {
    if slot
        .as_deref()
        .is_some_and(|existing| clean_identity_text(existing).is_some())
    {
        return;
    }
    if let Some(clean) = candidate.and_then(clean_identity_text) {
        *slot = Some(clean);
    }
}

fn is_missing_or_generic(value: Option<&str>) -> bool {
    value.is_none_or(|text| {
        let lower = text.trim().to_ascii_lowercase();
        lower.is_empty() || matches!(lower.as_str(), "general" | "unknown" | "manufacturer")
    })
}

fn normalize_mac_text(value: &str) -> Option<String> {
    let hex: String = value
        .trim()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if hex.len() != 12 || hex == "000000000000" || hex == "FFFFFFFFFFFF" {
        return None;
    }
    Some(format!(
        "{}:{}:{}:{}:{}:{}",
        &hex[0..2],
        &hex[2..4],
        &hex[4..6],
        &hex[6..8],
        &hex[8..10],
        &hex[10..12]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tapo_tls_policy_is_fail_closed_and_parses_pins() {
        assert_eq!(
            TapoTlsPolicy::resolve(None, None).unwrap(),
            TlsPolicy::Strict
        );
        assert_eq!(
            TapoTlsPolicy::resolve(Some(TapoTlsMode::Strict), None).unwrap(),
            TlsPolicy::Strict
        );
        assert_eq!(
            TapoTlsPolicy::resolve(Some(TapoTlsMode::InsecureLocal), None).unwrap(),
            TlsPolicy::InsecureLocal
        );
        let pin_hex = "a".repeat(64);
        assert_eq!(
            TapoTlsPolicy::resolve(None, Some(&pin_hex)).unwrap(),
            TlsPolicy::PinnedSha256([0xAA; 32])
        );
        assert_eq!(
            TapoTlsPolicy::resolve(Some(TapoTlsMode::PinnedSha256), Some(&pin_hex)).unwrap(),
            TlsPolicy::PinnedSha256([0xAA; 32])
        );
        assert!(TapoTlsPolicy::resolve(Some(TapoTlsMode::PinnedSha256), None).is_err());
        assert!(TapoTlsPolicy::resolve(Some(TapoTlsMode::Strict), Some(&pin_hex)).is_err());
        assert!(TapoTlsPolicy::resolve(None, Some("not-hex")).is_err());
    }

    #[test]
    fn tapo_config_redacts_secrets_and_rejects_none_username() {
        let mut cfg: TapoCameraConfig = toml::from_str(
            r#"
            protocol = "legacy_https"
            account_username = "Admin1"
            account_password = "secret-account-value"
            cloud_email = "user@example.invalid"
            cloud_password = "secret-cloud-value"
            tls_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            "#,
        )
        .unwrap();
        cfg.validate().unwrap();
        let debug = format!("{cfg:?}");
        let display = format!("{cfg}");
        assert!(!debug.contains("Admin1"));
        assert!(!debug.contains("secret-account-value"));
        assert!(!debug.contains("user@example.invalid"));
        assert!(!debug.contains("secret-cloud-value"));
        assert!(!debug.contains("0123456789abcdef"));
        assert!(!display.contains("secret-"));

        cfg.account_username = Some("none".to_owned());
        assert!(cfg.validate().is_err());
        cfg.account_username = Some("Admin1".to_owned());
        cfg.cloud_password = Some(String::new());
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn hub_child_identity_is_stable_across_child_list_reordering() {
        let child_a = ChildDevice {
            device_id: "CHILD-AAA".to_owned(),
            alias: Some("Front".to_owned()),
            model: Some("Tapo C420".to_owned()),
            device_type: None,
            firmware_version: Some("1.0".to_owned()),
            hardware_version: None,
            mac: None,
            status: Some("online".to_owned()),
            battery_percent: Some(90),
            components: Vec::new(),
        };
        let child_b = ChildDevice {
            device_id: "CHILD-BBB".to_owned(),
            alias: Some("Back".to_owned()),
            model: Some("Tapo C420".to_owned()),
            device_type: None,
            firmware_version: Some("1.0".to_owned()),
            hardware_version: None,
            mac: None,
            status: Some("online".to_owned()),
            battery_percent: Some(80),
            components: Vec::new(),
        };
        let order1 = [child_a.clone(), child_b.clone()];
        let order2 = [child_b, child_a];
        let (match1, id1) =
            resolve_hub_child(&order1, "CHILD-BBB", Some("AA:BB:CC:DD:EE:FF"), None).unwrap();
        let (match2, id2) =
            resolve_hub_child(&order2, "CHILD-BBB", Some("AA:BB:CC:DD:EE:FF"), None).unwrap();
        assert_eq!(match1.alias.as_deref(), Some("Back"));
        assert_eq!(match2.alias.as_deref(), Some("Back"));
        assert_eq!(id1.tapo_index, Some(1));
        assert_eq!(id2.tapo_index, Some(0));
        assert_eq!(id1.stable_key(), id2.stable_key());
        assert_eq!(id1.stable_key(), "tapo:AA:BB:CC:DD:EE:FF:CHILD-BBB");
    }

    #[test]
    fn conservative_tapo_model_rejects_routers_and_unrelated_brands() {
        assert!(is_tapo_model("Tapo C121"));
        assert!(is_tapo_model("C225"));
        assert!(is_tapo_model("C200"));
        assert!(is_tapo_model("H200"));
        assert!(is_tapo_model("D210"));
        assert!(is_tapo_model("D235"));
        assert!(!is_tapo_model("Archer AX73"));
        assert!(!is_tapo_model("TL-SG108E"));
        assert!(!is_tapo_model("VIGI C300"));
        assert!(!is_tapo_model("Deco X50"));
        assert!(!is_tapo_identity(
            Some("TP-Link"),
            Some("Archer AX73"),
            &[],
            None
        ));
        assert!(!is_tapo_identity(Some("Generic"), Some("C200"), &[], None));
        assert!(is_tapo_identity(Some("tp-link"), Some("C225"), &[], None));
        assert!(is_tapo_identity(
            None,
            None,
            &[String::from("Server: TP-Link RTSP Server")],
            None
        ));
    }

    #[test]
    fn resolve_secrets_and_redaction_values_work_without_leaking() {
        let cfg: TapoCameraConfig = toml::from_str(
            r#"
            account_username = "{secret:ACC_U}"
            account_password = "{secret:ACC_P}"
            cloud_email = "{secret:CLD_E}"
            cloud_password = "{secret:CLD_P}"
            tls_sha256 = "{secret:TLS_PIN}"
            "#,
        )
        .unwrap();
        assert!(cfg.redaction_values().is_empty());
        let resolved = cfg
            .resolve_secrets(&|raw: &str| match raw {
                "{secret:ACC_U}" => Ok("Admin1".to_owned()),
                "{secret:ACC_P}" => Ok("acc-secret".to_owned()),
                "{secret:CLD_E}" => Ok("owner@example.invalid".to_owned()),
                "{secret:CLD_P}" => Ok("cloud-secret".to_owned()),
                "{secret:TLS_PIN}" => Ok("b".repeat(64)),
                other => Ok(other.to_owned()),
            })
            .unwrap();
        resolved.validate().unwrap();
        assert_eq!(resolved.redaction_values().len(), 4);
        let debug = format!("{resolved:?}");
        assert!(!debug.contains("acc-secret"));
        assert!(!debug.contains("cloud-secret"));
    }

    #[test]
    fn legacy_https_uses_admin_username_even_when_cloud_email_present() {
        let legacy_only_pw: CameraConfig = toml::from_str(
            r#"
            ip = "192.0.2.10"
            username = "Admin1"
            password = "cam-password"
            [tapo]
            protocol = "legacy_https"
            cloud_password = "cloud-secret"
            "#,
        )
        .unwrap();
        let tapo_cfg = legacy_only_pw.tapo.as_ref().unwrap();
        assert!(tapo_cfg.has_control_credentials());
        assert_eq!(
            resolve_control_credentials(&legacy_only_pw, tapo_cfg, false).unwrap(),
            ("admin", "cloud-secret")
        );
        assert!(resolve_control_credentials(&legacy_only_pw, tapo_cfg, true).is_err());

        let with_email: CameraConfig = toml::from_str(
            r#"
            ip = "192.0.2.11"
            username = "Admin1"
            password = "cam-password"
            [tapo]
            protocol = "auto"
            cloud_email = "owner@example.invalid"
            cloud_password = "cloud-secret"
            "#,
        )
        .unwrap();
        let email_tapo = with_email.tapo.as_ref().unwrap();
        assert!(email_tapo.has_control_credentials());
        assert_eq!(
            resolve_control_credentials(&with_email, email_tapo, false).unwrap(),
            ("admin", "cloud-secret")
        );
        assert_eq!(
            resolve_control_credentials(&with_email, email_tapo, true).unwrap(),
            ("owner@example.invalid", "cloud-secret")
        );
    }

    #[test]
    fn klap_rejects_pinned_tls_configuration() {
        let pin = "b".repeat(64);
        let klap_with_sha: TapoCameraConfig = toml::from_str(&format!(
            r#"
            protocol = "klap_v2"
            tls_sha256 = "{pin}"
            "#
        ))
        .unwrap();
        assert!(klap_with_sha.validate().is_err());

        let port80_with_pinned_mode: TapoCameraConfig = toml::from_str(
            r#"
            control_port = 80
            tls_mode = "pinned_sha256"
            "#,
        )
        .unwrap();
        assert!(port80_with_pinned_mode.validate().is_err());
    }
}
