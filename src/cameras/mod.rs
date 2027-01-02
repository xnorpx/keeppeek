pub mod dahua;
pub mod events;
mod hikvision;
pub(crate) mod identify;
mod network;
mod recorded_audio;
pub mod reolink;
pub mod tapo;

pub(crate) use recorded_audio::AudioOffsetSettings;
pub use recorded_audio::{
    LiveAudioSettings, MAX_LIVE_AUDIO_OFFSET_MS, MAX_RECORDED_AUDIO_OFFSET_MS,
    RecordedAudioSettings,
};

use crate::camera_catalog::common_onvif_probe_ports;
use ipnet::Ipv4Net;
use onvif::{
    discovery,
    soap::client::{AuthType, ClientBuilder, Credentials},
};
use schema::{
    devicemgmt, media as onvif_media, onvif as onvif_xsd, transport::Error as SoapTransportError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use url::Url;

const DEFAULT_DISCOVERY_DURATION: Duration = Duration::from_secs(5);
const MAX_CONCURRENT_CANDIDATE_STREAM_PROBES: usize = 4;
pub(crate) const BAICHUAN_PORT: u16 = 9000;
const RTSP_PORT: u16 = 554;
const PORT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_PORT_PROBES: usize = 200;
const EVENT_SERVICE_COUNT_MAX: usize = 256;
const EVENT_SERVICE_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct SessionTimestampNormalizer {
    session_origin: Option<Duration>,
    session_offset: Duration,
    previous_timestamp: Option<Duration>,
    previous_step: Duration,
}

impl SessionTimestampNormalizer {
    pub(crate) const fn new() -> Self {
        Self {
            session_origin: None,
            session_offset: Duration::ZERO,
            previous_timestamp: None,
            previous_step: Duration::ZERO,
        }
    }

    pub(crate) const fn begin_session(&mut self) {
        self.session_origin = None;
    }

    pub(crate) fn normalize(&mut self, timestamp: Duration) -> Duration {
        let Some(session_origin) = self.session_origin else {
            self.session_origin = Some(timestamp);
            self.session_offset = self.previous_timestamp.map_or(Duration::ZERO, |previous| {
                previous.saturating_add(self.previous_step.max(Duration::from_nanos(1)))
            });
            let normalized = self.session_offset;
            if let Some(previous) = self.previous_timestamp {
                self.previous_step = normalized
                    .saturating_sub(previous)
                    .max(Duration::from_nanos(1));
            }
            tracing::debug!(
                raw_pts_ms = timestamp.as_millis(),
                session_offset_ms = normalized.as_millis(),
                previous_step_ms = self.previous_step.as_millis(),
                "re-anchored camera session timestamp origin"
            );
            self.previous_timestamp = Some(normalized);
            return normalized;
        };

        if timestamp < session_origin {
            tracing::debug!(
                raw_pts_ms = timestamp.as_millis(),
                session_origin_ms = session_origin.as_millis(),
                session_offset_ms = self.session_offset.as_millis(),
                "clamped backward camera session timestamp jump"
            );
        }
        let normalized = self
            .session_offset
            .saturating_add(timestamp.saturating_sub(session_origin));
        if let Some(previous) = self.previous_timestamp
            && normalized > previous
        {
            self.previous_step = normalized - previous;
        }
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(
                raw_pts_ms = timestamp.as_millis(),
                normalized_pts_ms = normalized.as_millis(),
                step_ms = self.previous_step.as_millis(),
                "normalized session timestamp"
            );
        }
        self.previous_timestamp = Some(normalized);
        normalized
    }
}

fn safe_url_display(raw: &str) -> String {
    let Ok(url) = Url::parse(raw) else {
        return "<invalid-url>".to_owned();
    };
    let mut out = format!("{}://{}", url.scheme(), url.host_str().unwrap_or("<none>"));
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    out.push_str(url.path());
    if url.query().is_some() {
        out.push_str("?<query>");
    }
    out
}

pub(crate) fn local_broadcasts() -> anyhow::Result<Vec<Ipv4Addr>> {
    let mut broadcasts = Vec::new();
    for network in network::local_networks()? {
        if network.interface_ip.is_link_local() || network.broadcast.is_link_local() {
            continue;
        }
        if !broadcasts.contains(&network.broadcast) {
            broadcasts.push(network.broadcast);
        }
    }
    Ok(broadcasts)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CameraDiscoveryNetwork {
    pub(crate) cidr: String,
    pub(crate) interface_name: String,
    pub(crate) preferred: bool,
}

pub(crate) fn camera_discovery_networks() -> anyhow::Result<Vec<CameraDiscoveryNetwork>> {
    let preferred_ip = network::preferred_local_ipv4();
    let mut networks = BTreeMap::<Ipv4Net, CameraDiscoveryNetwork>::new();
    for local in network::local_networks()? {
        if !local.interface_ip.is_private() {
            continue;
        }
        let network = Ipv4Net::new(local.interface_ip, 24)?.trunc();
        let preferred = preferred_ip.is_some_and(|ip| network.contains(&ip));
        networks
            .entry(network)
            .and_modify(|existing| {
                existing.preferred |= preferred;
                if !existing
                    .interface_name
                    .split(", ")
                    .any(|name| name == local.interface_name)
                {
                    existing.interface_name.push_str(", ");
                    existing.interface_name.push_str(&local.interface_name);
                }
            })
            .or_insert_with(|| CameraDiscoveryNetwork {
                cidr: network.to_string(),
                interface_name: local.interface_name,
                preferred,
            });
    }
    let mut networks = networks.into_values().collect::<Vec<_>>();
    networks.sort_by(|left, right| {
        right
            .preferred
            .cmp(&left.preferred)
            .then_with(|| left.cidr.cmp(&right.cidr))
    });
    Ok(networks)
}

pub(crate) fn parallel_filter_map<T, F>(
    ips: Vec<Ipv4Addr>,
    max_workers: usize,
    cancelled: &AtomicBool,
    probe: F,
) -> Vec<T>
where
    T: Send,
    F: Fn(Ipv4Addr) -> Option<T> + Sync,
{
    if ips.is_empty() || max_workers == 0 {
        return Vec::new();
    }

    let jobs = Mutex::new(ips.into_iter().collect::<VecDeque<_>>());
    let results = Mutex::new(Vec::new());
    let worker_count = max_workers.min(jobs.lock().map_or(0, |jobs| jobs.len()));

    thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                loop {
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let ip = match jobs.lock() {
                        Ok(mut jobs) => jobs.pop_front(),
                        Err(poisoned) => poisoned.into_inner().pop_front(),
                    };
                    let Some(ip) = ip else {
                        break;
                    };

                    if let Some(result) = probe(ip) {
                        match results.lock() {
                            Ok(mut results) => results.push(result),
                            Err(poisoned) => poisoned.into_inner().push(result),
                        }
                    }
                }
            });
        }
    });

    match results.into_inner() {
        Ok(results) => results,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredCamera {
    pub ip: IpAddr,
    pub brand: &'static str,
    pub name: Option<String>,
    pub model: Option<String>,
    pub onvif_urls: Vec<Url>,
    pub sources: Vec<&'static str>,
}

#[derive(Debug, Clone)]
pub struct OnvifDevice {
    pub ip: IpAddr,
    pub name: Option<String>,
    pub hardware: Option<String>,
    pub urls: Vec<Url>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraConfig {
    pub ip: IpAddr,
    /// Stable configuration key used for recording storage identity.
    pub name: Option<String>,
    /// Human-readable label shown in the KeepPeek interface.
    #[serde(default)]
    pub display_name: Option<String>,
    /// User-selected manufacturer label that takes precedence over camera discovery.
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    /// ONVIF service port (defaults to 8000 when `None`).
    pub onvif_port: Option<u16>,
    /// HTTP API port used for direct camera controls (defaults to 80 when `None`).
    #[serde(default)]
    pub http_port: Option<u16>,
    /// Explicit RTSP URL for the main stream, taking precedence over ONVIF when set.
    #[serde(default)]
    pub main_rtsp_url: Option<String>,
    /// Explicit RTSP URL for the sub stream, taking precedence over ONVIF when set.
    #[serde(default)]
    pub sub_rtsp_url: Option<String>,
    /// Reolink P2P UID used for direct BCUDP discovery.
    #[serde(default)]
    pub uid: Option<String>,
    #[serde(default)]
    pub backend: CameraBackend,
    #[serde(default)]
    pub transport: CameraTransport,
    #[serde(default, skip_serializing_if = "events::EventConfig::is_default")]
    pub events: events::EventConfig,
    #[serde(default)]
    pub record_generic_motion_events: bool,
    #[serde(default)]
    pub recording_mode: CameraRecordingMode,
    #[serde(default = "default_event_recording_duration_secs")]
    pub event_recording_duration_secs: u64,
    #[serde(default)]
    pub event_pre_recording_duration_secs: u64,
    #[serde(default)]
    pub event_recording_stream: EventRecordingStream,
    #[serde(default, skip_serializing_if = "RecordedAudioSettings::is_default")]
    pub recorded_audio: RecordedAudioSettings,
    #[serde(default, skip_serializing_if = "LiveAudioSettings::is_default")]
    pub live_audio: LiveAudioSettings,
    /// Optional TP-Link Tapo protocol, credential, TLS pinning, and hardware settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tapo: Option<tapo::TapoCameraConfig>,
}

impl fmt::Debug for CameraConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CameraConfig")
            .field("ip", &self.ip)
            .field("name", &self.name)
            .field("display_name", &self.display_name)
            .field("manufacturer", &self.manufacturer)
            .field("username_configured", &!self.username.is_empty())
            .field("password_configured", &!self.password.is_empty())
            .field("onvif_port", &self.onvif_port)
            .field("http_port", &self.http_port)
            .field("main_rtsp_url_configured", &self.main_rtsp_url.is_some())
            .field("sub_rtsp_url_configured", &self.sub_rtsp_url.is_some())
            .field("uid_configured", &self.uid.is_some())
            .field("backend", &self.backend)
            .field("transport", &self.transport)
            .field("events", &self.events)
            .field(
                "record_generic_motion_events",
                &self.record_generic_motion_events,
            )
            .field(
                "event_pre_recording_duration_secs",
                &self.event_pre_recording_duration_secs,
            )
            .field("event_recording_stream", &self.event_recording_stream)
            .field("recorded_audio", &self.recorded_audio)
            .field("live_audio", &self.live_audio)
            .field("tapo", &self.tapo)
            .field("recording_mode", &self.recording_mode)
            .field(
                "event_recording_duration_secs",
                &self.event_recording_duration_secs,
            )
            .finish()
    }
}

impl CameraConfig {
    pub fn display_name(&self) -> Option<&str> {
        self.display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| {
                self.name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            })
    }

    pub fn manufacturer_override(&self) -> Option<&str> {
        self.manufacturer
            .as_deref()
            .map(str::trim)
            .filter(|manufacturer| !manufacturer.is_empty())
    }

    pub fn has_manual_rtsp_urls(&self) -> bool {
        [self.main_rtsp_url.as_deref(), self.sub_rtsp_url.as_deref()]
            .into_iter()
            .flatten()
            .any(|url| configured_rtsp_url(Some(url)).is_some())
    }
}

pub(crate) const fn default_event_recording_duration_secs() -> u64 {
    60
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CameraRecordingMode {
    Off,
    Sub,
    Main,
    Both,
    #[default]
    EventBoost,
    EventOnly,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventRecordingStream {
    Sub,
    #[default]
    Main,
}

fn configured_rtsp_url(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CameraBackend {
    #[default]
    Auto,
    Retina,
    ReoProto,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraTransport {
    #[default]
    Tcp,
    Udp,
}

#[derive(Debug, Clone)]
pub struct Camera {
    pub config: CameraConfig,
    pub device: DeviceInfo,
    pub reported_manufacturer: Option<String>,
    pub hostname: Option<String>,
    pub mac_address: Option<String>,
    pub ports: CameraPorts,
    pub capabilities: CameraCapabilities,
    /// Retains validated event evidence in memory, separate from configuration and public metadata.
    pub event_service: Option<onvif::event::Service>,
    pub profiles: Vec<MediaProfile>,
    pub is_reolink: bool,
    pub ptz: Option<PtzInfo>,
    pub imaging: Option<ImagingSettings>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeviceInfo {
    pub manufacturer: Option<String>,
    pub model: Option<String>,
    pub firmware_version: Option<String>,
    pub serial_number: Option<String>,
    pub hardware_id: Option<String>,
    pub p2p_uid: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CameraPorts {
    pub http: Option<u16>,
    pub https: Option<u16>,
    pub rtsp: Option<u16>,
    pub onvif: Option<u16>,
    /// Tapo proprietary TCP media/talkback port (defaults to 8800 when Tapo media is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<u16>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TalkbackDuplexMode {
    #[default]
    Unknown,
    HalfDuplex,
    FullDuplex,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TalkbackStatus {
    #[default]
    Pending,
    Supported,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TalkbackMethod {
    HikvisionIsapi,
    DahuaCgi,
    Tapo8800,
    TapoHub8800,
    ReolinkBaichuan,
}

/// Canonical talkback capability evaluation for a camera.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TalkbackCapability {
    pub status: TalkbackStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<TalkbackMethod>,
    #[serde(default)]
    pub duplex: TalkbackDuplexMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    pub label: String,
    pub reason: String,
}

impl Default for TalkbackCapability {
    fn default() -> Self {
        Self {
            status: TalkbackStatus::Pending,
            method: None,
            duplex: TalkbackDuplexMode::Unknown,
            codec: None,
            label: "Checking talkback".to_owned(),
            reason: "Talkback probe has not finished".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct DoorbellCapabilities {
    #[serde(default)]
    pub auto_reply: bool,
    #[serde(default)]
    pub doorbell_volumes: bool,
    #[serde(default)]
    pub button_sound: bool,
    #[serde(default)]
    pub doorbell_led: bool,
    #[serde(default)]
    pub chime_settings: bool,
    #[serde(default)]
    pub hardwired_chime: bool,
}

impl DoorbellCapabilities {
    pub const fn any(&self) -> bool {
        self.auto_reply
            || self.doorbell_volumes
            || self.button_sound
            || self.doorbell_led
            || self.chime_settings
            || self.hardwired_chime
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CameraCapabilities {
    pub ptz: bool,
    pub audio: bool,
    pub events: bool,
    pub recording: bool,
    pub analytics: bool,
    pub imaging: bool,
    pub two_way_audio: bool,
    pub quick_replies: Vec<CameraAudioAsset>,
    pub chimes: Vec<CameraAudioAsset>,
    #[serde(default)]
    pub talkback_duplex: TalkbackDuplexMode,
    #[serde(default)]
    pub doorbell: DoorbellCapabilities,
    #[serde(default)]
    pub talkback: TalkbackCapability,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CameraAudioAsset {
    pub asset_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaProfile {
    pub token: String,
    pub name: String,
    pub stream_uri: Option<String>,
    pub snapshot_uri: Option<String>,
    pub video: Option<VideoConfig>,
    pub audio: Option<AudioConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProbedStreamUrls {
    pub(crate) onvif_port: Option<u16>,
    pub(crate) main_rtsp_url: Option<String>,
    pub(crate) sub_rtsp_url: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProbedOnvifCamera {
    pub(crate) onvif_port: u16,
    pub(crate) device: DeviceInfo,
    pub(crate) hostname: Option<String>,
    pub(crate) mac_address: Option<String>,
    pub(crate) ports: CameraPorts,
    pub(crate) scopes: Vec<String>,
    pub(crate) event_service: Option<onvif::event::Service>,
    pub(crate) profiles: Vec<MediaProfile>,
    pub(crate) ptz: Option<PtzInfo>,
    pub(crate) main_rtsp_url: Option<String>,
    pub(crate) sub_rtsp_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoConfig {
    pub encoding: VideoEncoding,
    pub width: u32,
    pub height: u32,
    pub framerate: f64,
    pub bitrate_kbps: Option<u32>,
    pub quality: Option<f64>,
    pub gov_length: Option<u32>,
    pub h264_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoEncoding {
    H264,
    H265,
    JPEG,
    MPEG4,
    Unknown(String),
}

impl std::fmt::Display for VideoEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::H264 => f.write_str("h264"),
            Self::H265 => f.write_str("h265"),
            Self::JPEG => f.write_str("jpeg"),
            Self::MPEG4 => f.write_str("mpeg4"),
            Self::Unknown(v) => f.write_str(v),
        }
    }
}

impl Serialize for VideoEncoding {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioConfig {
    pub encoding: AudioEncoding,
    pub sample_rate: Option<u32>,
    pub bitrate_kbps: Option<u32>,
}

const ONVIF_AUDIO_SAMPLE_RATE_HZ_MAX: u32 = 1_000_000;
const ONVIF_AUDIO_BITRATE_KBPS_MAX: u32 = 10_000;

fn onvif_audio_rate_hz(raw: i32) -> Option<u32> {
    let rate = u32::try_from(raw).ok().filter(|rate| *rate > 0)?;
    if rate >= 1_000 {
        // Tapo ONVIF firmware reports Hz directly (for example 16000) instead of kHz.
        (rate <= ONVIF_AUDIO_SAMPLE_RATE_HZ_MAX).then_some(rate)
    } else {
        rate.checked_mul(1_000)
    }
}

fn onvif_audio_bitrate_kbps(raw: i32) -> Option<u32> {
    let bitrate = u32::try_from(raw).ok().filter(|bitrate| *bitrate > 0)?;
    if bitrate >= 1_000 {
        // Tapo ONVIF firmware reports bps directly (for example 65536) instead of kbps.
        let kbps = bitrate.saturating_add(500) / 1_000;
        (kbps <= ONVIF_AUDIO_BITRATE_KBPS_MAX).then_some(kbps)
    } else {
        Some(bitrate)
    }
}

fn onvif_video_bitrate_kbps(raw: i32) -> Option<u32> {
    u32::try_from(raw).ok().filter(|bitrate| *bitrate > 0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEncoding {
    G711,
    G726,
    AAC,
    Unknown(String),
}

impl std::fmt::Display for AudioEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::G711 => f.write_str("g711"),
            Self::G726 => f.write_str("g726"),
            Self::AAC => f.write_str("aac"),
            Self::Unknown(v) => f.write_str(v),
        }
    }
}

impl Serialize for AudioEncoding {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

/// ONVIF PTZ service endpoint and tokens captured during `GetServices` / `GetProfiles`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OnvifPtzInfo {
    /// Pinned ONVIF PTZ service endpoint URL (`ver20/ptz/wsdl`).
    pub service_url: String,
    /// ONVIF media profile token paired with PTZ control.
    pub profile_token: String,
    /// Optional ONVIF PTZ node token from `PTZConfiguration.NodeToken`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_token: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PtzInfo {
    pub continuous_move: bool,
    pub absolute_move: bool,
    pub relative_move: bool,
    pub home_support: bool,
    pub e_flip: bool,
    pub reverse: bool,
    pub presets: Vec<PtzPreset>,
    pub preset_tours: bool,
    /// Captured ONVIF PTZ endpoint and tokens for Camera-Account ONVIF PTZ fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onvif: Option<OnvifPtzInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PtzPreset {
    pub token: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImagingSettings {
    pub brightness: Option<f64>,
    pub contrast: Option<f64>,
    pub saturation: Option<f64>,
    pub sharpness: Option<f64>,
    pub ir_cut_filter: Option<IrCutMode>,
    pub backlight_compensation: Option<bool>,
    pub wide_dynamic_range: Option<bool>,
    pub image_stabilization: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrCutMode {
    On,
    Off,
    Auto,
}

impl Serialize for IrCutMode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::On => s.serialize_str("on"),
            Self::Off => s.serialize_str("off"),
            Self::Auto => s.serialize_str("auto"),
        }
    }
}

trait CameraBrand {
    fn name(&self) -> &'static str;
    fn claims_device(&self, name: &str, hardware: &str) -> bool;
    fn discover_extra(
        &self,
        already_claimed: &[IpAddr],
        networks: &[network::LocalNetwork],
        cancelled: &AtomicBool,
    ) -> anyhow::Result<Vec<DiscoveredCamera>>;
}

pub fn discover(
    duration: Option<Duration>,
    extra_subnets: &[u8],
) -> anyhow::Result<Vec<DiscoveredCamera>> {
    discover_with_progress(duration, extra_subnets, &AtomicBool::new(false), |_| {})
}

pub(crate) fn discover_with_progress(
    duration: Option<Duration>,
    extra_subnets: &[u8],
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(&[DiscoveredCamera]),
) -> anyhow::Result<Vec<DiscoveredCamera>> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(Vec::new());
    }
    let targets = network::scan_networks(extra_subnets)?;
    let listeners = network::local_networks()?;
    discover_scoped(duration, &targets, &listeners, cancelled, &mut on_progress)
}

pub(crate) fn discover_on_networks_with_progress(
    duration: Option<Duration>,
    networks: &[Ipv4Net],
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(&[DiscoveredCamera]),
) -> anyhow::Result<Vec<DiscoveredCamera>> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(Vec::new());
    }
    let targets = network::requested_networks(networks);
    let listeners = network::local_networks_in(&targets)?;
    discover_scoped(duration, &targets, &listeners, cancelled, &mut on_progress)
}

fn discover_scoped(
    duration: Option<Duration>,
    targets: &[network::LocalNetwork],
    listeners: &[network::LocalNetwork],
    cancelled: &AtomicBool,
    on_progress: &mut impl FnMut(&[DiscoveredCamera]),
) -> anyhow::Result<Vec<DiscoveredCamera>> {
    let (batch_tx, batch_rx) = mpsc::channel::<Vec<DiscoveredCamera>>();
    let all = thread::scope(|scope| {
        let tx = batch_tx.clone();
        scope.spawn(move || {
            let reolink = reolink::Reolink;
            let dahua = dahua::Dahua;
            let tapo = tapo::Tapo;
            let cameras = run_onvif(duration, listeners, cancelled)
                .map(|devices| {
                    devices
                        .into_iter()
                        .map(|device| {
                            let name = device.name.as_deref().unwrap_or("");
                            let hardware = device.hardware.as_deref().unwrap_or("");
                            DiscoveredCamera {
                                ip: device.ip,
                                brand: if reolink.claims_device(name, hardware) {
                                    reolink.name()
                                } else if dahua.claims_device(name, hardware) {
                                    dahua.name()
                                } else if tapo.claims_device(name, hardware) {
                                    tapo.name()
                                } else {
                                    "unknown"
                                },
                                name: device.name,
                                model: device.hardware,
                                onvif_urls: device.urls,
                                sources: vec!["onvif"],
                            }
                        })
                        .collect()
                })
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "ONVIF discovery failed");
                    Vec::new()
                });
            let _ = tx.send(cameras);
        });

        let tx = batch_tx.clone();
        scope.spawn(move || {
            let cameras = reolink::Reolink
                .discover_extra(&[], targets, cancelled)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "Reolink discovery failed");
                    Vec::new()
                });
            let _ = tx.send(cameras);
        });

        let tx = batch_tx.clone();
        scope.spawn(move || {
            let cameras = hikvision::discover(
                duration.unwrap_or(DEFAULT_DISCOVERY_DURATION),
                listeners,
                cancelled,
            )
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "Hikvision SADP discovery failed");
                Vec::new()
            });
            let _ = tx.send(cameras);
        });

        for (port, label, brand, source) in [
            (BAICHUAN_PORT, "Baichuan", "reolink", "baichuan"),
            (RTSP_PORT, "RTSP", "unknown", "rtsp"),
        ] {
            let tx = batch_tx.clone();
            scope.spawn(move || {
                let cameras = run_port_scan(port, label, targets, cancelled)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|ip| DiscoveredCamera {
                        ip,
                        brand,
                        name: None,
                        model: None,
                        onvif_urls: Vec::new(),
                        sources: vec![source],
                    })
                    .collect();
                let _ = tx.send(cameras);
            });
        }
        drop(batch_tx);

        let mut all = Vec::new();
        for cameras in batch_rx {
            if cancelled.load(Ordering::Acquire) {
                break;
            }
            for camera in cameras {
                match all
                    .iter_mut()
                    .find(|existing: &&mut DiscoveredCamera| existing.ip == camera.ip)
                {
                    Some(existing) => merge_camera(existing, camera),
                    None => all.push(camera),
                }
            }
            all.retain(|camera| {
                let IpAddr::V4(ip) = camera.ip else {
                    return false;
                };
                targets.iter().any(|target| target.network.contains(&ip))
            });
            all.sort_by_key(|camera| match camera.ip {
                IpAddr::V4(ip) => u32::from(ip),
                IpAddr::V6(_) => u32::MAX,
            });
            on_progress(&all);
        }
        all
    });
    Ok(all)
}

fn run_onvif(
    duration: Option<Duration>,
    networks: &[network::LocalNetwork],
    cancelled: &AtomicBool,
) -> anyhow::Result<Vec<OnvifDevice>> {
    let duration = duration.unwrap_or(DEFAULT_DISCOVERY_DURATION);
    let devices = Mutex::new(Vec::new());

    thread::scope(|scope| {
        for local in networks {
            let devices = &devices;
            scope.spawn(move || {
                let deadline = std::time::Instant::now() + duration;
                while !cancelled.load(Ordering::Acquire) {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let result = discovery::DiscoveryBuilder::default()
                        .duration(remaining.min(Duration::from_millis(500)))
                        .listen_address(IpAddr::V4(local.interface_ip))
                        .discover();
                    match result {
                        Ok(found) => match devices.lock() {
                            Ok(mut devices) => devices.extend(found),
                            Err(poisoned) => poisoned.into_inner().extend(found),
                        },
                        Err(error) => tracing::debug!(
                            interface = local.interface_name,
                            ip = %local.interface_ip,
                            "ONVIF discovery attempt failed: {error}"
                        ),
                    }
                }
            });
        }
    });

    let devices = match devices.into_inner() {
        Ok(devices) => devices,
        Err(poisoned) => poisoned.into_inner(),
    };

    let mut by_ip: HashMap<IpAddr, OnvifDevice> = HashMap::new();

    for dev in devices {
        for url in &dev.urls {
            if let Some(host) = url.host_str()
                && let Ok(ip) = host.parse::<IpAddr>()
            {
                let entry = by_ip.entry(ip).or_insert_with(|| OnvifDevice {
                    ip,
                    name: None,
                    hardware: None,
                    urls: vec![],
                });
                entry.name = entry.name.take().or_else(|| dev.name.clone());
                entry.hardware = entry.hardware.take().or_else(|| dev.hardware.clone());
                if !entry.urls.contains(url) {
                    entry.urls.push(url.clone());
                }
            }
        }
    }

    Ok(by_ip.into_values().collect())
}

fn merge_camera(existing: &mut DiscoveredCamera, new: DiscoveredCamera) {
    if existing.brand == "unknown" && new.brand != "unknown" {
        existing.brand = new.brand;
    }
    if existing.name.is_none() {
        existing.name = new.name;
    }
    if existing.model.is_none() {
        existing.model = new.model;
    }
    for url in new.onvif_urls {
        if !existing.onvif_urls.contains(&url) {
            existing.onvif_urls.push(url);
        }
    }
    for src in new.sources {
        if !existing.sources.contains(&src) {
            existing.sources.push(src);
        }
    }
}

fn run_port_scan(
    port: u16,
    label: &str,
    networks: &[network::LocalNetwork],
    cancelled: &AtomicBool,
) -> anyhow::Result<Vec<IpAddr>> {
    let ips = network::scan_targets(networks);
    tracing::debug!(
        "{} port scan: scanning {} IPs on port {}",
        label,
        ips.len(),
        port
    );
    let found = parallel_filter_map(ips, MAX_CONCURRENT_PORT_PROBES, cancelled, |ip| {
        probe_tcp_port(ip, port)
    });

    tracing::debug!("{} port scan: found {} open ports", label, found.len());
    Ok(found)
}

fn probe_tcp_port(ip: Ipv4Addr, port: u16) -> Option<IpAddr> {
    let addr = SocketAddr::new(IpAddr::V4(ip), port);
    match TcpStream::connect_timeout(&addr, PORT_PROBE_TIMEOUT) {
        Ok(_) => {
            tracing::debug!("TCP port {} open at {}", port, ip);
            Some(IpAddr::V4(ip))
        }
        _ => None,
    }
}

fn event_service_from_services(
    device: &onvif::event::Endpoint,
    services: &[devicemgmt::Service],
) -> anyhow::Result<Option<onvif::event::Endpoint>> {
    anyhow::ensure!(
        services.len() <= EVENT_SERVICE_COUNT_MAX,
        "ONVIF service count exceeds the event discovery limit"
    );
    let mut events = services
        .iter()
        .filter(|service| service.namespace == "http://www.onvif.org/ver10/events/wsdl");
    let Some(service) = events.next() else {
        return Ok(None);
    };
    anyhow::ensure!(
        events.next().is_none(),
        "multiple ONVIF event services advertised"
    );
    Ok(Some(device.resolve(&service.x_addr)?))
}

fn query_event_service(
    config: &CameraConfig,
    services: &[devicemgmt::Service],
) -> Option<onvif::event::Service> {
    let result: anyhow::Result<_> = (|| {
        let address = SocketAddr::new(config.ip, config.onvif_port.unwrap_or(8000));
        let device = onvif::event::Endpoint::new(format!("http://{address}/onvif/device_service"))?;
        let Some(endpoint) = event_service_from_services(&device, services)? else {
            return Ok(None);
        };
        let mut client = onvif::event::Client::new(
            device,
            Credentials {
                username: config.username.clone(),
                password: config.password.clone(),
            },
        )?;
        Ok(Some(client.event_service(endpoint, EVENT_SERVICE_TIMEOUT)?))
    })();
    match result {
        Ok(service) => service,
        Err(error) => {
            tracing::debug!(name: "camera.events.discovery.unavailable", camera_ip = %config.ip, %error, "ONVIF event evidence unavailable; media discovery remains usable");
            None
        }
    }
}

/// Typed failure kind for bounded ONVIF camera probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OnvifProbeFailureKind {
    LockoutOrRateLimited,
    AuthFailed,
    RejectedEndpoint,
    Timeout,
    Unreachable,
}

impl OnvifProbeFailureKind {
    const fn priority(self) -> u8 {
        match self {
            Self::LockoutOrRateLimited => 5,
            Self::AuthFailed => 4,
            Self::RejectedEndpoint => 3,
            Self::Timeout => 2,
            Self::Unreachable => 1,
        }
    }
}

/// Structured error returned by [`probe_onvif_camera_with_deadline`].
#[derive(Debug, Clone)]
pub(crate) struct OnvifProbeError {
    pub(crate) kind: OnvifProbeFailureKind,
    pub(crate) port: Option<u16>,
    pub(crate) message: String,
}

impl OnvifProbeError {
    fn new(kind: OnvifProbeFailureKind, port: Option<u16>, message: impl Into<String>) -> Self {
        Self {
            kind,
            port,
            message: message.into(),
        }
    }

    fn from_soap(operation: &str, port: u16, error: &SoapTransportError) -> Self {
        Self::new(
            classify_soap_error(error),
            Some(port),
            format!("ONVIF {operation}: {error}"),
        )
    }
}

impl fmt::Display for OnvifProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OnvifProbeError {}

const fn normalize_ip_addr(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

/// Validates that a camera-supplied ONVIF endpoint URL stays pinned to `camera_ip`.
///
/// Rejects non-HTTP(S) schemes, embedded credentials, fragments, DNS hostnames, and foreign IPs.
/// Rewrites unspecified hosts (`0.0.0.0` or `::`) to `camera_ip`.
pub(crate) fn validate_pinned_onvif_endpoint(raw: &str, camera_ip: IpAddr) -> anyhow::Result<Url> {
    validate_pinned_endpoint(raw, camera_ip, &["http", "https"])
}

/// Rejects non-RTSP schemes, embedded credentials, fragments, DNS hostnames, and foreign IPs.
/// Rewrites unspecified hosts (`0.0.0.0` or `::`) to `camera_ip`.
pub(crate) fn validate_pinned_rtsp_endpoint(raw: &str, camera_ip: IpAddr) -> anyhow::Result<Url> {
    validate_pinned_endpoint(raw, camera_ip, &["rtsp"])
}

fn validate_pinned_endpoint(
    raw: &str,
    camera_ip: IpAddr,
    allowed_schemes: &[&str],
) -> anyhow::Result<Url> {
    let mut endpoint = Url::parse(raw.trim())?;
    if !allowed_schemes.contains(&endpoint.scheme()) {
        anyhow::bail!(
            "camera endpoint scheme {:?} is not allowed",
            endpoint.scheme()
        );
    }
    if !endpoint.username().is_empty() || endpoint.password().is_some() {
        anyhow::bail!("camera endpoint must not contain credentials");
    }
    if endpoint.fragment().is_some() {
        anyhow::bail!("camera endpoint must not contain a fragment");
    }
    let host_str = endpoint
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("camera endpoint has no host"))?;
    let trimmed_host = host_str
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_str);
    let endpoint_ip = normalize_ip_addr(
        trimmed_host
            .parse::<IpAddr>()
            .map_err(|_| anyhow::anyhow!("camera endpoint host must be an IP literal"))?,
    );
    let target_ip = normalize_ip_addr(camera_ip);
    if endpoint_ip.is_unspecified() {
        endpoint
            .set_ip_host(target_ip)
            .map_err(|()| anyhow::anyhow!("failed to rewrite unspecified camera endpoint host"))?;
    } else if endpoint_ip != target_ip {
        anyhow::bail!("camera endpoint host does not match the camera IP address");
    }
    Ok(endpoint)
}

fn classify_soap_error(error: &SoapTransportError) -> OnvifProbeFailureKind {
    match error {
        SoapTransportError::Authorization(_) => OnvifProbeFailureKind::AuthFailed,
        SoapTransportError::Redirection(_) => OnvifProbeFailureKind::RejectedEndpoint,
        SoapTransportError::Timeout(_) => OnvifProbeFailureKind::Timeout,
        SoapTransportError::Other(msg) => {
            let trimmed = msg.trim_start();
            let lower = trimmed.to_ascii_lowercase();
            if trimmed.starts_with("429")
                || lower.contains("too many requests")
                || lower.contains("locked")
                || lower.contains("lockout")
                || lower.contains("rate limit")
            {
                OnvifProbeFailureKind::LockoutOrRateLimited
            } else if trimmed.starts_with("401") || trimmed.starts_with("403") {
                OnvifProbeFailureKind::AuthFailed
            } else {
                OnvifProbeFailureKind::Unreachable
            }
        }
        SoapTransportError::Connection(_)
        | SoapTransportError::Protocol(_)
        | SoapTransportError::Serialization(_)
        | SoapTransportError::Deserialization(_) => OnvifProbeFailureKind::Unreachable,
    }
}

fn onvif_call_timeout(deadline: Option<Instant>, port: u16) -> Result<Duration, OnvifProbeError> {
    const MAX_CALL_TIMEOUT: Duration = Duration::from_secs(10);
    let Some(deadline) = deadline else {
        return Ok(MAX_CALL_TIMEOUT);
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(OnvifProbeError::new(
            OnvifProbeFailureKind::Timeout,
            Some(port),
            "ONVIF probe deadline reached",
        ));
    }
    Ok(remaining.min(MAX_CALL_TIMEOUT))
}

fn build_pinned_soap_client(
    url: &Url,
    creds: Option<Credentials>,
    deadline: Option<Instant>,
    port: u16,
) -> Result<onvif::soap::client::Client, OnvifProbeError> {
    let timeout = onvif_call_timeout(deadline, port)?;
    Ok(ClientBuilder::new(url)
        .credentials(creds)
        .auth_type(AuthType::Any)
        .timeout(timeout)
        .follow_redirects(false)
        .build())
}

fn query_onvif_services(
    url: &Url,
    creds: Option<Credentials>,
    deadline: Option<Instant>,
    port: u16,
) -> Result<devicemgmt::GetServicesResponse, OnvifProbeError> {
    let client = build_pinned_soap_client(url, creds.clone(), deadline, port)?;
    match devicemgmt::get_services(
        &client,
        &devicemgmt::GetServices {
            include_capability: true,
        },
    ) {
        Ok(resp) => {
            tracing::debug!(
                port,
                services = resp.service.len(),
                include_capability = true,
                "ONVIF GetServices ok"
            );
            Ok(resp)
        }
        Err(first_err) => {
            let kind = classify_soap_error(&first_err);
            tracing::debug!(port, ?kind, "ONVIF GetServices with capabilities failed");
            // Never retry GetServices on auth, lockout, redirect, or timeout errors.
            if matches!(
                kind,
                OnvifProbeFailureKind::AuthFailed
                    | OnvifProbeFailureKind::LockoutOrRateLimited
                    | OnvifProbeFailureKind::RejectedEndpoint
                    | OnvifProbeFailureKind::Timeout
            ) {
                return Err(OnvifProbeError::from_soap("get_services", port, &first_err));
            }
            let retry_client = build_pinned_soap_client(url, creds, deadline, port)?;
            let resp = devicemgmt::get_services(
                &retry_client,
                &devicemgmt::GetServices {
                    include_capability: false,
                },
            )
            .map_err(|error| OnvifProbeError::from_soap("get_services", port, &error))?;
            tracing::debug!(
                port,
                services = resp.service.len(),
                include_capability = false,
                "ONVIF GetServices fallback ok"
            );
            Ok(resp)
        }
    }
}

pub(crate) fn clean_identity_text(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "unknown" | "n/a" | "na" | "none" | "null" | "-" | "--" | "00:00:00:00:00:00"
    ) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn query_onvif(config: &CameraConfig) -> anyhow::Result<Camera> {
    query_onvif_with_deadline(config, None).map_err(anyhow::Error::new)
}

fn query_onvif_with_deadline(
    config: &CameraConfig,
    deadline: Option<Instant>,
) -> Result<Camera, OnvifProbeError> {
    let port = config.onvif_port.unwrap_or(8000);
    let address = SocketAddr::new(config.ip, port);
    let url = Url::parse(&format!("http://{address}/onvif/device_service")).map_err(|error| {
        OnvifProbeError::new(
            OnvifProbeFailureKind::Unreachable,
            Some(port),
            error.to_string(),
        )
    })?;
    query_onvif_at_url(
        config,
        &url,
        port,
        OnvifProbeOptions::from_deadline(deadline),
    )
    .map(|(camera, _)| camera)
}

#[derive(Clone, Copy)]
struct OnvifProbeOptions {
    deadline: Option<Instant>,
    include_snapshot_uri: bool,
}

impl OnvifProbeOptions {
    const fn from_deadline(deadline: Option<Instant>) -> Self {
        Self {
            deadline,
            include_snapshot_uri: deadline.is_none(),
        }
    }
}

fn query_onvif_at_url(
    config: &CameraConfig,
    url: &Url,
    port: u16,
    options: OnvifProbeOptions,
) -> Result<(Camera, Vec<String>), OnvifProbeError> {
    let deadline = options.deadline;
    let creds = Some(Credentials {
        username: config.username.clone(),
        password: config.password.clone(),
    });
    let services = match query_onvif_services(url, creds.clone(), deadline, port) {
        Ok(resp) => resp.service,
        Err(error)
            if !matches!(
                error.kind,
                OnvifProbeFailureKind::AuthFailed
                    | OnvifProbeFailureKind::LockoutOrRateLimited
                    | OnvifProbeFailureKind::RejectedEndpoint
                    | OnvifProbeFailureKind::Timeout
            ) =>
        {
            tracing::debug!(
                port,
                %error,
                "ONVIF GetServices failed; attempting GetDeviceInformation directly"
            );
            Vec::new()
        }
        Err(error) => return Err(error),
    };
    let mut ports = CameraPorts {
        onvif: Some(port),
        ..CameraPorts::default()
    };
    for service in &services {
        record_endpoint_port(&mut ports, &service.x_addr);
    }
    let dev_client = build_pinned_soap_client(url, creds.clone(), deadline, port)?;
    let dev_resp =
        devicemgmt::get_device_information(&dev_client, &devicemgmt::GetDeviceInformation {})
            .map_err(|error| OnvifProbeError::from_soap("get_device_information", port, &error))?;
    let (mac_address, hostname, scopes) =
        query_optional_device_meta(url, creds.clone(), deadline, port);
    let model =
        clean_identity_text(&dev_resp.model).or_else(|| onvif_scope_value(&scopes, "hardware/"));
    let device = DeviceInfo {
        manufacturer: clean_identity_text(&dev_resp.manufacturer),
        model,
        firmware_version: clean_identity_text(&dev_resp.firmware_version),
        serial_number: clean_identity_text(&dev_resp.serial_number),
        hardware_id: clean_identity_text(&dev_resp.hardware_id),
        p2p_uid: None,
    };
    let (profiles, ptz) = if services.is_empty() {
        (Vec::new(), None)
    } else {
        query_onvif_media_profiles(config.ip, port, &services, creds, options, &mut ports)?
    };
    let event_service = if deadline.is_none() && !services.is_empty() {
        query_event_service(config, &services)
    } else {
        None
    };
    let has_ptz = ptz.is_some();
    let has_events = event_service
        .as_ref()
        .is_some_and(onvif::event::Service::pull_supported);
    Ok((
        Camera {
            config: config.clone(),
            reported_manufacturer: device.manufacturer.clone(),
            device,
            hostname,
            mac_address,
            ports,
            capabilities: CameraCapabilities {
                ptz: has_ptz,
                events: has_events,
                ..CameraCapabilities::default()
            },
            event_service,
            profiles,
            is_reolink: false,
            ptz,
            imaging: None,
        },
        scopes,
    ))
}

fn onvif_scope_value(scopes: &[String], prefix: &str) -> Option<String> {
    const BASE: &str = "onvif://www.onvif.org/";
    for scope in scopes {
        let Some(rest) = scope.strip_prefix(BASE) else {
            continue;
        };
        if rest.len() <= prefix.len() || !rest[..prefix.len()].eq_ignore_ascii_case(prefix) {
            continue;
        }
        let decoded = rest[prefix.len()..].replace("%20", " ");
        if let Some(clean) = clean_identity_text(&decoded) {
            return Some(clean);
        }
    }
    None
}

fn query_optional_device_meta(
    url: &Url,
    creds: Option<Credentials>,
    deadline: Option<Instant>,
    port: u16,
) -> (Option<String>, Option<String>, Vec<String>) {
    const SCOPES_MAX: usize = 32;
    let Ok(client) = build_pinned_soap_client(url, creds.clone(), deadline, port) else {
        return (None, None, Vec::new());
    };
    let mac_address =
        devicemgmt::get_network_interfaces(&client, &devicemgmt::GetNetworkInterfaces {})
            .ok()
            .and_then(|response| {
                response
                    .network_interfaces
                    .into_iter()
                    .find_map(|interface| {
                        interface
                            .info
                            .and_then(|info| clean_identity_text(&info.hw_address.0))
                    })
            });
    let Ok(client) = build_pinned_soap_client(url, creds.clone(), deadline, port) else {
        return (mac_address, None, Vec::new());
    };
    let hostname = devicemgmt::get_hostname(&client, &devicemgmt::GetHostname {})
        .ok()
        .and_then(|r| {
            r.hostname_information
                .name
                .and_then(|name| clean_identity_text(&name))
        });
    let Ok(client) = build_pinned_soap_client(url, creds, deadline, port) else {
        return (mac_address, hostname, Vec::new());
    };
    let scopes: Vec<String> = devicemgmt::get_scopes(&client, &devicemgmt::GetScopes {})
        .ok()
        .map(|r| {
            r.scopes
                .into_iter()
                .map(|scope| scope.scope_item)
                .filter(|item| !item.trim().is_empty())
                .take(SCOPES_MAX)
                .collect()
        })
        .unwrap_or_default();
    let mac_address = mac_address.or_else(|| onvif_scope_value(&scopes, "MAC/"));
    let scope_name = onvif_scope_value(&scopes, "name/");
    (mac_address, scope_name.or(hostname), scopes)
}

fn query_onvif_media_profiles(
    camera_ip: IpAddr,
    port: u16,
    services: &[devicemgmt::Service],
    creds: Option<Credentials>,
    options: OnvifProbeOptions,
    ports: &mut CameraPorts,
) -> Result<(Vec<MediaProfile>, Option<PtzInfo>), OnvifProbeError> {
    let deadline = options.deadline;
    let Some(media_url_str) = services
        .iter()
        .find(|s| s.namespace.contains("media/wsdl"))
        .map(|s| s.x_addr.as_str())
    else {
        return Ok((Vec::new(), None));
    };
    let parsed = validate_pinned_onvif_endpoint(media_url_str, camera_ip).map_err(|error| {
        OnvifProbeError::new(
            OnvifProbeFailureKind::RejectedEndpoint,
            Some(port),
            error.to_string(),
        )
    })?;
    let media_client = build_pinned_soap_client(&parsed, creds.clone(), deadline, port)?;
    let resp = match onvif_media::get_profiles(&media_client, &onvif_media::GetProfiles {}) {
        Ok(resp) => {
            tracing::debug!(port, profiles = resp.profiles.len(), "ONVIF GetProfiles ok");
            resp
        }
        Err(error) => {
            let mapped = OnvifProbeError::from_soap("get_profiles", port, &error);
            tracing::debug!(port, kind = ?mapped.kind, "ONVIF GetProfiles failed");
            if matches!(
                mapped.kind,
                OnvifProbeFailureKind::AuthFailed
                    | OnvifProbeFailureKind::LockoutOrRateLimited
                    | OnvifProbeFailureKind::RejectedEndpoint
                    | OnvifProbeFailureKind::Timeout
            ) {
                return Err(mapped);
            }
            return Ok((Vec::new(), None));
        }
    };
    let ptz = extract_onvif_ptz(camera_ip, services, &resp.profiles);
    let mut profiles = Vec::new();
    for p in &resp.profiles {
        profiles.push(build_onvif_media_profile(
            &parsed,
            creds.clone(),
            options,
            port,
            p,
            ports,
        )?);
    }
    Ok((profiles, ptz))
}

fn extract_onvif_ptz(
    camera_ip: IpAddr,
    services: &[devicemgmt::Service],
    profiles: &[onvif_xsd::Profile],
) -> Option<PtzInfo> {
    let service = services
        .iter()
        .find(|svc| svc.namespace.contains("ptz/wsdl"))?;
    let ptz_url = validate_pinned_onvif_endpoint(&service.x_addr, camera_ip).ok()?;
    let profile = profiles
        .iter()
        .find(|p| p.ptz_configuration.is_some())
        .or_else(|| profiles.first())?;
    let profile_token = clean_identity_text(&profile.token.0)?;
    let cfg = profile.ptz_configuration.as_ref();
    let node_token = cfg.and_then(|c| clean_identity_text(&c.node_token.0));
    let (continuous_move, absolute_move, relative_move) = cfg.map_or((true, false, false), |c| {
        let cont = c.default_continuous_pan_tilt_velocity_space.is_some()
            || c.default_continuous_zoom_velocity_space.is_some();
        let abs = c.default_absolute_pant_tilt_position_space.is_some()
            || c.default_absolute_zoom_position_space.is_some();
        let rel = c.default_relative_pan_tilt_translation_space.is_some()
            || c.default_relative_zoom_translation_space.is_some();
        (cont || (!abs && !rel), abs, rel)
    });
    Some(PtzInfo {
        continuous_move,
        absolute_move,
        relative_move,
        onvif: Some(OnvifPtzInfo {
            service_url: ptz_url.into(),
            profile_token,
            node_token,
        }),
        ..PtzInfo::default()
    })
}

fn build_onvif_media_profile(
    media_url: &Url,
    creds: Option<Credentials>,
    options: OnvifProbeOptions,
    port: u16,
    p: &onvif_xsd::Profile,
    ports: &mut CameraPorts,
) -> Result<MediaProfile, OnvifProbeError> {
    let deadline = options.deadline;
    let token = p.token.0.clone();
    let name = p.name.0.clone();
    let video = p.video_encoder_configuration.as_ref().map(|v| {
        let encoding = match v.encoding {
            onvif_xsd::VideoEncoding::Jpeg => VideoEncoding::JPEG,
            onvif_xsd::VideoEncoding::Mpeg4 => VideoEncoding::MPEG4,
            onvif_xsd::VideoEncoding::H264 => VideoEncoding::H264,
            onvif_xsd::VideoEncoding::__Unknown__(ref s) => {
                if s.to_lowercase().contains("265") {
                    VideoEncoding::H265
                } else {
                    VideoEncoding::Unknown(s.clone())
                }
            }
        };
        let (fps, bitrate) = v
            .rate_control
            .as_ref()
            .map(|rc| {
                (
                    rc.frame_rate_limit as f64,
                    onvif_video_bitrate_kbps(rc.bitrate_limit),
                )
            })
            .unwrap_or((0.0, None));
        VideoConfig {
            encoding,
            width: v.resolution.width as u32,
            height: v.resolution.height as u32,
            framerate: fps,
            bitrate_kbps: bitrate,
            quality: Some(v.quality),
            gov_length: v.h264.as_ref().map(|h| h.gov_length as u32),
            h264_profile: v.h264.as_ref().map(|h| format!("{:?}", h.h264_profile)),
        }
    });
    let audio = p.audio_encoder_configuration.as_ref().map(|a| {
        let encoding = match a.encoding {
            onvif_xsd::AudioEncoding::G711 => AudioEncoding::G711,
            onvif_xsd::AudioEncoding::G726 => AudioEncoding::G726,
            onvif_xsd::AudioEncoding::Aac => AudioEncoding::AAC,
            onvif_xsd::AudioEncoding::__Unknown__(ref s) => AudioEncoding::Unknown(s.clone()),
        };
        AudioConfig {
            encoding,
            sample_rate: onvif_audio_rate_hz(a.sample_rate),
            bitrate_kbps: onvif_audio_bitrate_kbps(a.bitrate),
        }
    });
    let uri_client = build_pinned_soap_client(media_url, creds.clone(), deadline, port)?;
    let stream_uri = onvif_media::get_stream_uri(
        &uri_client,
        &onvif_media::GetStreamUri {
            stream_setup: onvif_xsd::StreamSetup {
                stream: onvif_xsd::StreamType::RtpUnicast,
                transport: onvif_xsd::Transport {
                    protocol: onvif_xsd::TransportProtocol::Rtsp,
                    tunnel: vec![],
                },
            },
            profile_token: onvif_xsd::ReferenceToken(token.clone()),
        },
    )
    .ok()
    .map(|r| r.media_uri.uri);
    if let Some(stream_uri) = &stream_uri {
        record_endpoint_port(ports, stream_uri);
    }
    let snapshot_uri = if options.include_snapshot_uri {
        build_pinned_soap_client(media_url, creds, deadline, port)
            .ok()
            .and_then(|snap_client| {
                onvif_media::get_snapshot_uri(
                    &snap_client,
                    &onvif_media::GetSnapshotUri {
                        profile_token: onvif_xsd::ReferenceToken(token.clone()),
                    },
                )
                .ok()
                .map(|r| r.media_uri.uri)
            })
    } else {
        None
    };
    Ok(MediaProfile {
        token,
        name,
        stream_uri,
        snapshot_uri,
        video,
        audio,
    })
}

fn configured_camera(config: &CameraConfig) -> Camera {
    let manufacturer = config.manufacturer_override().map(str::to_owned);
    let mut ports = CameraPorts {
        http: config.http_port,
        onvif: config.onvif_port,
        media: config.tapo.as_ref().and_then(|tapo_cfg| {
            if tapo_cfg.media_port.is_some()
                || tapo_cfg.effective_media_backend() == tapo::TapoMediaBackend::Tapo8800
            {
                Some(tapo_cfg.effective_media_port())
            } else {
                None
            }
        }),
        ..CameraPorts::default()
    };
    let main_rtsp_url = configured_rtsp_url(config.main_rtsp_url.as_deref());
    let sub_rtsp_url = configured_rtsp_url(config.sub_rtsp_url.as_deref());
    for stream_uri in [&main_rtsp_url, &sub_rtsp_url].into_iter().flatten() {
        record_endpoint_port(&mut ports, stream_uri);
    }
    let mut profiles = vec![MediaProfile {
        token: "mainStream".to_owned(),
        name: "mainStream".to_owned(),
        stream_uri: main_rtsp_url.clone(),
        snapshot_uri: None,
        video: None,
        audio: None,
    }];
    if main_rtsp_url.is_none() || sub_rtsp_url.is_some() {
        profiles.push(MediaProfile {
            token: "subStream".to_owned(),
            name: "subStream".to_owned(),
            stream_uri: sub_rtsp_url,
            snapshot_uri: None,
            video: None,
            audio: None,
        });
    }

    Camera {
        config: config.clone(),
        device: DeviceInfo {
            manufacturer: manufacturer.clone(),
            ..DeviceInfo::default()
        },
        reported_manufacturer: manufacturer,
        hostname: None,
        mac_address: None,
        ports,
        capabilities: CameraCapabilities::default(),
        event_service: None,
        profiles,
        is_reolink: config.backend == CameraBackend::ReoProto
            || config
                .manufacturer_override()
                .is_some_and(|manufacturer| manufacturer.eq_ignore_ascii_case("reolink")),
        ptz: None,
        imaging: None,
    }
}

/// Builds runtime camera descriptions from persisted configuration without network discovery.
pub fn configured_cameras(configs: &HashMap<String, Vec<CameraConfig>>) -> HashMap<IpAddr, Camera> {
    let mut result = HashMap::new();

    for config in configs.values().flatten() {
        if config.username.is_empty() {
            tracing::warn!(ip = %config.ip, "skipping configured camera without credentials");
            continue;
        }
        result.insert(config.ip, configured_camera(config));
    }

    result
}

fn apply_configured_rtsp_urls(camera: &mut Camera) {
    for (index, (name, stream_uri)) in [
        ("mainStream", camera.config.main_rtsp_url.as_deref()),
        ("subStream", camera.config.sub_rtsp_url.as_deref()),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(stream_uri) = configured_rtsp_url(stream_uri) else {
            continue;
        };
        while camera.profiles.len() <= index {
            let profile_name = if camera.profiles.is_empty() {
                "mainStream"
            } else {
                "subStream"
            };
            camera.profiles.push(MediaProfile {
                token: profile_name.to_owned(),
                name: profile_name.to_owned(),
                stream_uri: None,
                snapshot_uri: None,
                video: None,
                audio: None,
            });
        }
        let profile = &mut camera.profiles[index];
        profile.token = name.to_owned();
        profile.name = name.to_owned();
        profile.stream_uri = Some(stream_uri.clone());
        record_endpoint_port(&mut camera.ports, &stream_uri);
    }
}

fn retain_discovered_rtsp_urls(camera: &mut Camera) {
    let streams = probed_stream_urls(&camera.profiles);
    if camera.config.main_rtsp_url.is_none() {
        camera.config.main_rtsp_url = streams.main_rtsp_url;
    }
    if camera.config.sub_rtsp_url.is_none() {
        camera.config.sub_rtsp_url = streams.sub_rtsp_url;
    }
}

pub(crate) fn probe_onvif_camera(config: &CameraConfig) -> anyhow::Result<ProbedOnvifCamera> {
    probe_onvif_camera_with_deadline(config, None).map_err(anyhow::Error::new)
}

pub(crate) fn probe_onvif_camera_with_deadline(
    config: &CameraConfig,
    deadline: Option<Instant>,
) -> Result<ProbedOnvifCamera, OnvifProbeError> {
    probe_onvif_camera_with_options(config, OnvifProbeOptions::from_deadline(deadline))
}

pub(crate) fn probe_onvif_camera_with_snapshot_deadline(
    config: &CameraConfig,
    deadline: Instant,
) -> Result<ProbedOnvifCamera, OnvifProbeError> {
    probe_onvif_camera_with_options(
        config,
        OnvifProbeOptions {
            deadline: Some(deadline),
            include_snapshot_uri: true,
        },
    )
}

fn probe_onvif_camera_with_options(
    config: &CameraConfig,
    options: OnvifProbeOptions,
) -> Result<ProbedOnvifCamera, OnvifProbeError> {
    let deadline = options.deadline;
    let candidate_ports = candidate_stream_probe_ports(config.onvif_port);
    if let [port] = candidate_ports.as_slice() {
        return probe_onvif_streams_on_port(config, *port, options);
    }

    let worker_count = candidate_ports
        .len()
        .min(MAX_CONCURRENT_CANDIDATE_STREAM_PROBES);
    let ports = Mutex::new(VecDeque::from(candidate_ports));
    let result = Mutex::new(None);
    let best_error: Mutex<Option<OnvifProbeError>> = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let failed_ports = Mutex::new(Vec::new());

    thread::scope(|scope| {
        for _ in 0..worker_count {
            let ports = &ports;
            let result = &result;
            let best_error = &best_error;
            let stop = &stop;
            let failed_ports = &failed_ports;
            scope.spawn(|| {
                while !stop.load(Ordering::Acquire) {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        stop.store(true, Ordering::Release);
                        return;
                    }
                    let Some(port) = ports
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .pop_front()
                    else {
                        return;
                    };
                    match probe_onvif_streams_on_port(config, port, options) {
                        Ok(streams) => {
                            let mut guard = result
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if guard.is_none() {
                                *guard = Some(streams);
                            }
                            stop.store(true, Ordering::Release);
                            return;
                        }
                        Err(error) => {
                            record_best_probe_error(best_error, &error);
                            if matches!(
                                error.kind,
                                OnvifProbeFailureKind::LockoutOrRateLimited
                                    | OnvifProbeFailureKind::AuthFailed
                                    | OnvifProbeFailureKind::RejectedEndpoint
                                    | OnvifProbeFailureKind::Timeout
                            ) {
                                stop.store(true, Ordering::Release);
                            }
                            failed_ports
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(port);
                        }
                    }
                }
            });
        }
    });

    if let Some(streams) = result
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        return Ok(streams);
    }
    if let Some(err) = best_error
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        && err.kind != OnvifProbeFailureKind::Unreachable
    {
        return Err(err);
    }
    let failed_ports = failed_ports
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Err(OnvifProbeError::new(
        OnvifProbeFailureKind::Unreachable,
        None,
        format!(
            "ONVIF service did not respond on candidate ports {}",
            failed_ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ))
}

fn record_best_probe_error(slot: &Mutex<Option<OnvifProbeError>>, candidate: &OnvifProbeError) {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let replace = guard
        .as_ref()
        .is_none_or(|existing| candidate.kind.priority() > existing.kind.priority());
    if replace {
        *guard = Some(candidate.clone());
    }
}

fn candidate_stream_probe_ports(onvif_port: Option<u16>) -> Vec<u16> {
    onvif_port.map_or_else(|| common_onvif_probe_ports().to_vec(), |port| vec![port])
}

fn probe_onvif_streams_on_port(
    config: &CameraConfig,
    port: u16,
    options: OnvifProbeOptions,
) -> Result<ProbedOnvifCamera, OnvifProbeError> {
    let mut probe_config = config.clone();
    probe_config.onvif_port = Some(port);
    let address = SocketAddr::new(probe_config.ip, port);
    let url = Url::parse(&format!("http://{address}/onvif/device_service")).map_err(|error| {
        OnvifProbeError::new(
            OnvifProbeFailureKind::Unreachable,
            Some(port),
            error.to_string(),
        )
    })?;
    let (camera, scopes) = query_onvif_at_url(&probe_config, &url, port, options)?;
    let streams = probed_stream_urls(&camera.profiles);
    Ok(ProbedOnvifCamera {
        onvif_port: port,
        device: camera.device,
        hostname: camera.hostname,
        mac_address: camera.mac_address,
        ports: camera.ports,
        scopes,
        event_service: camera.event_service,
        profiles: camera.profiles,
        ptz: camera.ptz,
        main_rtsp_url: streams.main_rtsp_url,
        sub_rtsp_url: streams.sub_rtsp_url,
    })
}

pub(crate) fn probe_onvif_device_at_url(
    config: &CameraConfig,
    raw_url: &str,
    deadline: Option<Instant>,
) -> Result<ProbedOnvifCamera, OnvifProbeError> {
    let parsed = validate_pinned_onvif_endpoint(raw_url, config.ip).map_err(|error| {
        OnvifProbeError::new(
            OnvifProbeFailureKind::RejectedEndpoint,
            None,
            error.to_string(),
        )
    })?;
    let port = parsed.port_or_known_default().unwrap_or(80);
    let mut probe_config = config.clone();
    probe_config.onvif_port = Some(port);
    let (camera, scopes) = query_onvif_at_url(
        &probe_config,
        &parsed,
        port,
        OnvifProbeOptions::from_deadline(deadline),
    )?;
    let streams = probed_stream_urls(&camera.profiles);
    Ok(ProbedOnvifCamera {
        onvif_port: port,
        device: camera.device,
        hostname: camera.hostname,
        mac_address: camera.mac_address,
        ports: camera.ports,
        scopes,
        event_service: camera.event_service,
        profiles: camera.profiles,
        ptz: camera.ptz,
        main_rtsp_url: streams.main_rtsp_url,
        sub_rtsp_url: streams.sub_rtsp_url,
    })
}

fn probed_stream_urls(profiles: &[MediaProfile]) -> ProbedStreamUrls {
    let main_rtsp_url = profiles
        .iter()
        .find(|profile| profile_stream(profile) == Some(ProfileStream::Main))
        .or_else(|| profiles.first())
        .and_then(|profile| credential_free_rtsp_url(profile.stream_uri.as_deref()?));
    let sub_rtsp_url = profiles
        .iter()
        .find(|profile| profile_stream(profile) == Some(ProfileStream::Sub))
        .or_else(|| profiles.get(1))
        .and_then(|profile| credential_free_rtsp_url(profile.stream_uri.as_deref()?));
    ProbedStreamUrls {
        onvif_port: None,
        main_rtsp_url,
        sub_rtsp_url,
    }
}

/// Cameras that fail to connect are logged as warnings and skipped.
pub fn query_cameras(configs: &HashMap<String, Vec<CameraConfig>>) -> HashMap<IpAddr, Camera> {
    let mut result = HashMap::new();

    for (namespace, cameras) in configs {
        for config in cameras {
            tracing::debug!(
                "querying {} ({}) in namespace '{}'",
                config.name.as_deref().unwrap_or("?"),
                config.ip,
                namespace,
            );
            if config.username.is_empty() {
                tracing::warn!("skipping {} — no credentials", config.ip);
                continue;
            }
            let Some((mut camera, skip_vendor_enrich)) = resolve_initial_camera(config) else {
                continue;
            };
            tracing::info!(
                "ONVIF: {} — {} {}",
                config.ip,
                camera.device.manufacturer.as_deref().unwrap_or("?"),
                camera.device.model.as_deref().unwrap_or("?"),
            );
            apply_vendor_enrichment(&mut camera, config, skip_vendor_enrich);
            camera
                .reported_manufacturer
                .clone_from(&camera.device.manufacturer);
            if let Some(manufacturer) = config.manufacturer_override() {
                camera.device.manufacturer = Some(manufacturer.to_owned());
            }
            apply_configured_rtsp_urls(&mut camera);
            retain_discovered_rtsp_urls(&mut camera);
            result.insert(config.ip, camera);
        }
    }

    result
}

fn resolve_initial_camera(config: &CameraConfig) -> Option<(Camera, bool)> {
    match query_onvif(config) {
        Ok(cam) => Some((cam, false)),
        Err(error) if config.has_manual_rtsp_urls() => {
            tracing::warn!(
                ip = %config.ip,
                %error,
                "ONVIF query failed; using configured RTSP URLs",
            );
            Some((configured_camera(config), false))
        }
        Err(error) if dahua::is_explicit_dahua_config(config) => {
            let mut cam = configured_camera(config);
            if dahua::enrich_camera_checked(&mut cam)
                && cam
                    .profiles
                    .iter()
                    .any(|profile| profile.stream_uri.is_some())
            {
                Some((cam, true))
            } else {
                tracing::warn!(ip = %config.ip, %error, "ONVIF and Dahua CGI query failed");
                None
            }
        }
        Err(error) if tapo::is_explicit_tapo_config(config) => {
            let mut cam = configured_camera(config);
            let enriched = tapo::enrich_camera_checked(&mut cam);
            let tapo_media = config
                .tapo
                .as_ref()
                .is_some_and(|t| t.effective_media_backend() == tapo::TapoMediaBackend::Tapo8800);
            if enriched
                || tapo_media
                || cam
                    .profiles
                    .iter()
                    .any(|profile| profile.stream_uri.is_some())
            {
                Some((cam, true))
            } else {
                tracing::warn!(ip = %config.ip, %error, "ONVIF and Tapo query failed");
                None
            }
        }
        Err(e) => {
            tracing::warn!("ONVIF query failed for {}: {}", config.ip, e);
            None
        }
    }
}

fn apply_vendor_enrichment(camera: &mut Camera, config: &CameraConfig, skip_vendor_enrich: bool) {
    let manufacturer = camera
        .device
        .manufacturer
        .as_deref()
        .unwrap_or("")
        .to_lowercase();
    let model = camera.device.model.as_deref().unwrap_or("").to_lowercase();
    let mut is_reolink = config.backend == CameraBackend::ReoProto
        || manufacturer.contains("reolink")
        || model.contains("reolink")
        || model.starts_with("rlc-")
        || model.starts_with("rlc_")
        || model.starts_with("rln-")
        || model.starts_with("rln_");

    if !is_reolink
        && let Ok(ip4) = config.ip.to_string().parse::<Ipv4Addr>()
        && reolink::probe_reolink_http(ip4)
    {
        tracing::debug!(
            ip = %config.ip,
            onvif_manufacturer = manufacturer,
            "ONVIF reports non-Reolink manufacturer but HTTP API responds \u{2014} treating as Reolink",
        );
        is_reolink = true;
    }

    if is_reolink {
        enrich_reolink_camera(camera, config);
    } else if !skip_vendor_enrich && dahua::should_enrich(camera) {
        dahua::enrich_camera(camera);
    } else if !skip_vendor_enrich && tapo::should_enrich(camera) {
        tapo::enrich_camera(camera);
    }
}

fn enrich_reolink_camera(camera: &mut Camera, config: &CameraConfig) {
    camera.is_reolink = true;
    normalize_reolink_device(&mut camera.device);
    tracing::debug!("detected Reolink — querying HTTP API for extras");

    for (i, profile) in camera.profiles.iter().enumerate() {
        if let Some(ref uri) = profile.stream_uri {
            tracing::debug!(
                ip = %config.ip,
                profile_idx = i,
                name = %profile.name,
                onvif_stream_uri = %safe_url_display(uri),
                "ONVIF stream URI (before Reolink merge)",
            );
        }
    }

    match reolink::ReolinkClient::connect(config) {
        Ok((_client, reolink_cam)) => {
            merge_reolink_device(&mut camera.device, reolink_cam.device);
            camera.mac_address = reolink_cam.mac_address;
            camera.ports = reolink_cam.ports;
            camera.capabilities = reolink_cam.capabilities;
            camera.ptz = reolink_cam.ptz;
            camera.imaging = reolink_cam.imaging;
            merge_reolink_profiles(&mut camera.profiles, reolink_cam.profiles);
        }
        Err(e) => {
            tracing::warn!("Reolink HTTP API failed for {}: {}", config.ip, e);
        }
    }
}

fn record_endpoint_port(ports: &mut CameraPorts, endpoint: &str) {
    let Ok(url) = Url::parse(endpoint) else {
        return;
    };
    let (destination, default_port) = match url.scheme() {
        "http" => (&mut ports.http, 80),
        "https" => (&mut ports.https, 443),
        "rtsp" => (&mut ports.rtsp, 554),
        "rtsps" => (&mut ports.rtsp, 322),
        _ => return,
    };
    destination.get_or_insert(url.port().unwrap_or(default_port));
}

fn normalize_reolink_device(device: &mut DeviceInfo) {
    device.manufacturer = Some("Reolink".to_owned());
}

fn merge_reolink_device(device: &mut DeviceInfo, discovered: DeviceInfo) {
    normalize_reolink_device(device);
    device.model = discovered.model.or_else(|| device.model.take());
    device.firmware_version = discovered
        .firmware_version
        .or_else(|| device.firmware_version.take());
    device.serial_number = discovered
        .serial_number
        .or_else(|| device.serial_number.take());
    device.hardware_id = discovered.hardware_id.or_else(|| device.hardware_id.take());
    device.p2p_uid = discovered.p2p_uid.or_else(|| device.p2p_uid.take());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProfileStream {
    Main,
    Sub,
}

fn profile_stream(profile: &MediaProfile) -> Option<ProfileStream> {
    profile_stream_from_name(&profile.name, &profile.token)
}

fn profile_stream_from_name(name: &str, token: &str) -> Option<ProfileStream> {
    let name = name.to_ascii_lowercase();
    let token = token.to_ascii_lowercase();

    if name.contains("main") || token.ends_with("_main") {
        Some(ProfileStream::Main)
    } else if name.contains("sub") || token.ends_with("_sub") {
        Some(ProfileStream::Sub)
    } else {
        None
    }
}

fn credential_free_rtsp_url(value: &str) -> Option<String> {
    let mut url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "rtsp" | "rtsps") || url.host_str().is_none() {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    Some(url.into())
}

fn merge_reolink_profiles(
    onvif_profiles: &mut Vec<MediaProfile>,
    reolink_profiles: Vec<MediaProfile>,
) {
    for mut reolink_profile in reolink_profiles {
        let stream = profile_stream(&reolink_profile);
        let onvif_index = stream.and_then(|stream| {
            onvif_profiles
                .iter()
                .position(|profile| profile_stream(profile) == Some(stream))
        });

        if let Some(onvif_profile) = onvif_index.and_then(|index| onvif_profiles.get(index)) {
            reolink_profile
                .stream_uri
                .clone_from(&onvif_profile.stream_uri);
        }

        if stream == Some(ProfileStream::Main)
            && let Some(video) = &reolink_profile.video
            && let Some(stream_uri) = &reolink_profile.stream_uri
            && let Ok(mut url) = Url::parse(stream_uri)
        {
            match video.encoding {
                VideoEncoding::H264 => url.set_path("/h264Preview_01_main"),
                VideoEncoding::H265 => url.set_path("/h265Preview_01_main"),
                _ => {}
            }
            reolink_profile.stream_uri = Some(url.into());
        }

        if let Some(index) = onvif_index {
            onvif_profiles[index] = reolink_profile;
        } else {
            onvif_profiles.push(reolink_profile);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn onvif_audio_sample_rates_are_declared_in_kilohertz() {
        assert_eq!(super::onvif_audio_rate_hz(48), Some(48_000));
        assert_eq!(super::onvif_audio_rate_hz(16), Some(16_000));
        assert_eq!(super::onvif_audio_rate_hz(8), Some(8_000));
        assert_eq!(super::onvif_audio_rate_hz(16_000), Some(16_000));
        assert_eq!(super::onvif_audio_rate_hz(48_000), Some(48_000));
        for invalid in [-1, 0, 1_000_001, i32::MAX] {
            assert_eq!(super::onvif_audio_rate_hz(invalid), None);
        }
    }

    #[test]
    fn onvif_audio_and_video_bitrates_normalize_bps_and_reject_invalid_values() {
        assert_eq!(super::onvif_audio_bitrate_kbps(64), Some(64));
        assert_eq!(super::onvif_audio_bitrate_kbps(320), Some(320));
        assert_eq!(super::onvif_audio_bitrate_kbps(999), Some(999));
        assert_eq!(super::onvif_audio_bitrate_kbps(1_000), Some(1));
        assert_eq!(super::onvif_audio_bitrate_kbps(16_000), Some(16));
        assert_eq!(super::onvif_audio_bitrate_kbps(64_000), Some(64));
        assert_eq!(super::onvif_audio_bitrate_kbps(65_536), Some(66));
        assert_eq!(super::onvif_audio_bitrate_kbps(10_000_000), Some(10_000));
        for invalid in [-1, 0, 10_000_500, i32::MAX] {
            assert_eq!(super::onvif_audio_bitrate_kbps(invalid), None);
        }
        assert_eq!(super::onvif_video_bitrate_kbps(8_192), Some(8_192));
        assert_eq!(super::onvif_video_bitrate_kbps(0), None);
        assert_eq!(super::onvif_video_bitrate_kbps(-1), None);
    }

    use super::*;

    #[test]
    fn cancelled_discovery_skips_default_and_explicit_network_work() {
        let cancelled = AtomicBool::new(true);
        let duration = Some(Duration::from_secs(5));
        assert!(
            discover_with_progress(duration, &[1], &cancelled, |_| panic!(
                "cancelled discovery reported progress"
            ))
            .unwrap()
            .is_empty()
        );
        assert!(
            discover_on_networks_with_progress(
                duration,
                &["192.168.1.0/24".parse().unwrap()],
                &cancelled,
                |_| panic!("cancelled discovery reported progress")
            )
            .unwrap()
            .is_empty()
        );
    }

    fn advertised_service(namespace: &str, endpoint: &str) -> devicemgmt::Service {
        devicemgmt::Service {
            namespace: namespace.to_owned(),
            x_addr: endpoint.to_owned(),
            ..devicemgmt::Service::default()
        }
    }

    fn event_discovery_config(fake: &test_hikvision::onvif::FakeOnvif) -> CameraConfig {
        let mut config: CameraConfig =
            toml::from_str("ip='127.0.0.1'\nusername='test'\npassword='test'\n").unwrap();
        config.onvif_port = Some(fake.address().port());
        config
    }

    fn included_capability(request: &test_hikvision::onvif::CapturedRequest) -> bool {
        let mut reader = quick_xml::Reader::from_reader(request.body());
        loop {
            match reader.read_event().unwrap() {
                quick_xml::events::Event::Start(element)
                    if element.local_name().as_ref() == "IncludeCapability" =>
                {
                    return reader.read_text(element.name()).unwrap().parse().unwrap();
                }
                quick_xml::events::Event::Eof => panic!("missing IncludeCapability"),
                _ => {}
            }
        }
    }

    #[test]
    fn event_service_discovery_retains_read_only_evidence() {
        let fake = test_hikvision::onvif::FakeOnvif::builder().start().unwrap();
        let config = event_discovery_config(&fake);
        let services = [advertised_service(
            "http://www.onvif.org/ver10/events/wsdl",
            "http://0.0.0.0/onvif/events_service",
        )];

        let service = query_event_service(&config, &services).unwrap();

        assert_eq!(service.endpoint().as_str(), fake.events_endpoint());
        assert_eq!(service.max_pull_points(), Some(1));
        assert_eq!(service.max_producers(), Some(1));
        assert_eq!(service.persistent(), Some(false));
        assert!(service.pull_supported());
        assert_eq!(service.topics().len(), 5);
        assert_eq!(service.topic_dialects().len(), 2);
        assert!(!service.kinds().is_empty());
        assert_eq!(fake.active_subscriptions(), 0);
        let requests = fake.requests();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.authenticated())
                .count(),
            2
        );
        assert!(
            requests
                .iter()
                .all(|request| request.target() == "/onvif/events_service")
        );
    }

    #[test]
    fn event_service_discovery_authentication_failure_is_nonfatal() {
        let fake = test_hikvision::onvif::FakeOnvif::builder().start().unwrap();
        let config = event_discovery_config(&fake);
        fake.next_response(test_hikvision::Reply::http(401, "text/plain", "denied"))
            .unwrap();
        let services = [advertised_service(
            "http://www.onvif.org/ver10/events/wsdl",
            &fake.events_endpoint(),
        )];

        assert!(query_event_service(&config, &services).is_none());
        assert_eq!(fake.active_subscriptions(), 0);
        assert_eq!(
            fake.requests()
                .iter()
                .filter(|request| request.authenticated())
                .count(),
            1
        );
    }

    #[test]
    fn event_service_discovery_retries_legacy_services_only_once() {
        for failures in 0..=2 {
            let fake = test_hikvision::onvif::FakeOnvif::builder().start().unwrap();
            for _ in 0..failures {
                fake.next_response(test_hikvision::Reply::http(
                    500,
                    "text/plain",
                    "unsupported",
                ))
                .unwrap();
            }
            let url = Url::parse(&format!("{}/onvif/device_service", fake.origin())).unwrap();
            let creds = Some(Credentials {
                username: "test".to_owned(),
                password: "test".to_owned(),
            });
            let port = url.port_or_known_default().unwrap_or(80);
            let response = query_onvif_services(&url, creds, None, port);

            if failures < 2 {
                assert!(response.unwrap().service.iter().any(|service| {
                    service.namespace == "http://www.onvif.org/ver10/media/wsdl"
                }));
            } else {
                assert!(response.is_err());
            }
            let flags = fake
                .requests()
                .iter()
                .filter(|request| request.authenticated())
                .map(included_capability)
                .collect::<Vec<_>>();
            assert_eq!(
                flags,
                if failures == 0 {
                    vec![true]
                } else {
                    vec![true, false]
                }
            );
        }
    }

    #[test]
    fn event_service_discovery_validates_advertised_endpoints() {
        let device =
            onvif::event::Endpoint::new("http://192.0.2.10:8000/onvif/device_service").unwrap();
        for advertised in [
            "/onvif/events_service",
            "http://0.0.0.0/onvif/events_service",
            "http://192.0.2.10:8000/onvif/events_service",
        ] {
            let services = [advertised_service(
                "http://www.onvif.org/ver10/events/wsdl",
                advertised,
            )];
            let endpoint = event_service_from_services(&device, &services)
                .unwrap()
                .unwrap();
            assert_eq!(
                endpoint.as_str(),
                "http://192.0.2.10:8000/onvif/events_service"
            );
        }
        for advertised in [
            "http://192.0.2.11/onvif/events_service",
            "http://camera.example/onvif/events_service",
            "http://user:secret@192.0.2.10/onvif/events_service",
            "file:///onvif/events_service",
        ] {
            let services = [advertised_service(
                "http://www.onvif.org/ver10/events/wsdl",
                advertised,
            )];
            assert!(event_service_from_services(&device, &services).is_err());
        }
    }

    #[test]
    fn event_service_discovery_requires_one_exact_event_namespace() {
        let device =
            onvif::event::Endpoint::new("http://192.0.2.10:8000/onvif/device_service").unwrap();
        let mut services = vec![advertised_service(
            "http://www.onvif.org/ver10/events/wsdl/foreign",
            "http://192.0.2.11/onvif/events_service",
        )];
        assert!(
            event_service_from_services(&device, &services)
                .unwrap()
                .is_none()
        );
        for _ in 0..2 {
            services.push(advertised_service(
                "http://www.onvif.org/ver10/events/wsdl",
                "/onvif/events_service",
            ));
        }
        assert!(event_service_from_services(&device, &services).is_err());
    }

    #[test]
    fn candidate_stream_probe_ports_prioritize_common_http_and_preserve_overrides() {
        let automatic = candidate_stream_probe_ports(None);
        assert_eq!(automatic.first(), Some(&80));
        assert!(automatic.contains(&8000));
        assert_eq!(candidate_stream_probe_ports(Some(8899)), vec![8899]);
    }

    #[test]
    fn session_timestamps_start_at_zero_and_join_reconnects() {
        let mut timestamps = SessionTimestampNormalizer::new();

        assert_eq!(
            timestamps.normalize(Duration::from_secs(10)),
            Duration::ZERO
        );
        assert_eq!(
            timestamps.normalize(Duration::from_secs(11)),
            Duration::from_secs(1)
        );

        timestamps.begin_session();

        assert_eq!(
            timestamps.normalize(Duration::from_secs(42)),
            Duration::from_secs(2)
        );
        assert_eq!(
            timestamps.normalize(Duration::from_secs(43)),
            Duration::from_secs(3)
        );
    }

    fn profile(name: &str, encoding: VideoEncoding, stream_uri: &str) -> MediaProfile {
        MediaProfile {
            token: name.to_string(),
            name: name.to_string(),
            stream_uri: Some(stream_uri.to_string()),
            snapshot_uri: None,
            video: Some(VideoConfig {
                encoding,
                width: 0,
                height: 0,
                framerate: 0.0,
                bitrate_kbps: None,
                quality: None,
                gov_length: None,
                h264_profile: None,
            }),
            audio: None,
        }
    }

    #[test]
    fn reolink_profiles_enrich_onvif_with_extra_profile() {
        let mut onvif_profiles = vec![
            profile(
                "Profile000_MainStream",
                VideoEncoding::H264,
                "rtsp://camera/",
            ),
            profile(
                "Profile001_SubStream",
                VideoEncoding::H264,
                "rtsp://camera/h264Preview_01_sub",
            ),
            profile(
                "Profile002_Extra",
                VideoEncoding::H264,
                "rtsp://camera/extra",
            ),
        ];
        let reolink_profiles = vec![
            profile("mainStream", VideoEncoding::H265, ""),
            profile("subStream", VideoEncoding::H264, ""),
        ];

        merge_reolink_profiles(&mut onvif_profiles, reolink_profiles);

        assert_eq!(onvif_profiles.len(), 3);
        assert_eq!(
            onvif_profiles[0].video.as_ref().unwrap().encoding,
            VideoEncoding::H265
        );
        assert_eq!(
            onvif_profiles[0].stream_uri.as_deref(),
            Some("rtsp://camera/h265Preview_01_main")
        );
        assert_eq!(
            onvif_profiles[1].stream_uri.as_deref(),
            Some("rtsp://camera/h264Preview_01_sub")
        );
        assert_eq!(onvif_profiles[2].name, "Profile002_Extra");
    }

    #[test]
    fn configured_rtsp_urls_create_direct_main_and_sub_profiles() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.77".parse().unwrap(),
            name: Some("manual".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: Some(8000),
            http_port: None,
            main_rtsp_url: Some("rtsp://192.0.2.77:8554/live/main".to_owned()),
            sub_rtsp_url: Some("rtsp://192.0.2.77:8554/live/sub".to_owned()),
            uid: None,
            backend: CameraBackend::Auto,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Sub,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };

        let camera = configured_camera(&config);

        assert!(camera.config.has_manual_rtsp_urls());
        assert_eq!(camera.ports.rtsp, Some(8554));
        assert_eq!(camera.profiles[0].name, "mainStream");
        assert_eq!(
            camera.profiles[0].stream_uri.as_deref(),
            Some("rtsp://192.0.2.77:8554/live/main")
        );
        assert_eq!(camera.profiles[1].name, "subStream");
        assert_eq!(
            camera.profiles[1].stream_uri.as_deref(),
            Some("rtsp://192.0.2.77:8554/live/sub")
        );
    }

    #[test]
    fn configured_main_only_rtsp_url_omits_phantom_sub_profile() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.79".parse().unwrap(),
            name: Some("public-demo".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "guest".to_owned(),
            password: "guest".to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: Some("rtsp://192.0.2.79:554/axis-media/media.amp".to_owned()),
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Retina,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::EventOnly,
            event_recording_duration_secs: 30,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };

        let camera = configured_camera(&config);

        assert!(camera.config.has_manual_rtsp_urls());
        assert_eq!(camera.profiles.len(), 1);
        assert_eq!(camera.profiles[0].name, "mainStream");
        assert_eq!(
            camera.profiles[0].stream_uri.as_deref(),
            Some("rtsp://192.0.2.79:554/axis-media/media.amp")
        );
    }

    #[test]
    fn configured_reo_proto_camera_needs_no_discovered_endpoints() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.78".parse().unwrap(),
            name: Some("reolink".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: Some("test-uid".to_owned()),
            backend: CameraBackend::ReoProto,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Sub,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let configs = HashMap::from([("cameras".to_owned(), vec![config])]);

        let cameras = configured_cameras(&configs);
        let camera = cameras.get(&"192.0.2.78".parse().unwrap()).unwrap();

        assert!(camera.is_reolink);
        assert_eq!(camera.config.backend, CameraBackend::ReoProto);
        assert_eq!(camera.profiles.len(), 2);
        assert!(
            camera
                .profiles
                .iter()
                .all(|profile| profile.stream_uri.is_none())
        );
    }

    #[test]
    fn configured_retina_camera_uses_persisted_stream_endpoints() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.80".parse().unwrap(),
            name: Some("retina".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: Some("rtsp://192.0.2.80/main".to_owned()),
            sub_rtsp_url: Some("rtsp://192.0.2.80/sub".to_owned()),
            uid: None,
            backend: CameraBackend::Retina,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Sub,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let configs = HashMap::from([("cameras".to_owned(), vec![config])]);

        let cameras = configured_cameras(&configs);
        let camera = cameras.get(&"192.0.2.80".parse().unwrap()).unwrap();

        assert!(!camera.is_reolink);
        assert_eq!(camera.config.backend, CameraBackend::Retina);
        assert_eq!(
            camera.profiles[0].stream_uri.as_deref(),
            Some("rtsp://192.0.2.80/main")
        );
        assert_eq!(
            camera.profiles[1].stream_uri.as_deref(),
            Some("rtsp://192.0.2.80/sub")
        );
    }

    #[test]
    fn discovered_rtsp_urls_are_retained_without_credentials() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.79".parse().unwrap(),
            name: Some("retina".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: Some(80),
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Retina,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Sub,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let mut camera = Camera {
            config,
            device: DeviceInfo::default(),
            reported_manufacturer: None,
            hostname: None,
            mac_address: None,
            ports: CameraPorts::default(),
            capabilities: CameraCapabilities::default(),
            event_service: None,
            profiles: vec![
                profile(
                    "mainStream",
                    VideoEncoding::H265,
                    "rtsp://embedded:credential@192.0.2.79/main",
                ),
                profile(
                    "subStream",
                    VideoEncoding::H264,
                    "rtsp://embedded:credential@192.0.2.79/sub",
                ),
            ],
            is_reolink: false,
            ptz: None,
            imaging: None,
        };

        let streams = probed_stream_urls(&camera.profiles);
        assert_eq!(
            streams.main_rtsp_url.as_deref(),
            Some("rtsp://192.0.2.79/main")
        );
        assert_eq!(
            streams.sub_rtsp_url.as_deref(),
            Some("rtsp://192.0.2.79/sub")
        );

        retain_discovered_rtsp_urls(&mut camera);

        assert_eq!(
            camera.config.main_rtsp_url.as_deref(),
            Some("rtsp://192.0.2.79/main")
        );
        assert_eq!(
            camera.config.sub_rtsp_url.as_deref(),
            Some("rtsp://192.0.2.79/sub")
        );
    }

    #[test]
    fn configured_rtsp_url_overrides_only_its_matching_onvif_profile() {
        let config = CameraConfig {
            events: Default::default(),
            ip: "192.0.2.77".parse().unwrap(),
            name: Some("manual".to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: Some(8000),
            http_port: None,
            main_rtsp_url: Some("rtsp://192.0.2.77:8554/manual-main".to_owned()),
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Auto,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Sub,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let mut camera = Camera {
            config,
            device: DeviceInfo::default(),
            reported_manufacturer: None,
            hostname: None,
            mac_address: None,
            ports: CameraPorts::default(),
            capabilities: CameraCapabilities::default(),
            event_service: None,
            profiles: vec![
                profile(
                    "mainStream",
                    VideoEncoding::H264,
                    "rtsp://192.0.2.77/onvif-main",
                ),
                profile(
                    "subStream",
                    VideoEncoding::H264,
                    "rtsp://192.0.2.77/onvif-sub",
                ),
            ],
            is_reolink: false,
            ptz: None,
            imaging: None,
        };

        apply_configured_rtsp_urls(&mut camera);

        assert_eq!(
            camera.profiles[0].stream_uri.as_deref(),
            Some("rtsp://192.0.2.77:8554/manual-main")
        );
        assert_eq!(
            camera.profiles[1].stream_uri.as_deref(),
            Some("rtsp://192.0.2.77/onvif-sub")
        );
        assert_eq!(camera.ports.rtsp, Some(8554));
    }

    #[test]
    fn reolink_device_metadata_replaces_generic_onvif_manufacturer() {
        let mut onvif_device = DeviceInfo {
            manufacturer: Some("Manufacturer".to_owned()),
            model: Some("RLC-820A".to_owned()),
            firmware_version: Some("onvif-firmware".to_owned()),
            serial_number: Some("onvif-serial".to_owned()),
            hardware_id: None,
            p2p_uid: None,
        };
        let reolink_device = DeviceInfo {
            manufacturer: Some("Reolink".to_owned()),
            model: None,
            firmware_version: Some("reolink-firmware".to_owned()),
            serial_number: None,
            hardware_id: Some("reolink-hardware".to_owned()),
            p2p_uid: None,
        };

        merge_reolink_device(&mut onvif_device, reolink_device);

        assert_eq!(onvif_device.manufacturer.as_deref(), Some("Reolink"));
        assert_eq!(onvif_device.model.as_deref(), Some("RLC-820A"));
        assert_eq!(
            onvif_device.firmware_version.as_deref(),
            Some("reolink-firmware")
        );
        assert_eq!(onvif_device.serial_number.as_deref(), Some("onvif-serial"));
        assert_eq!(
            onvif_device.hardware_id.as_deref(),
            Some("reolink-hardware")
        );
    }

    #[test]
    fn onvif_endpoints_produce_known_service_ports() {
        let mut ports = CameraPorts {
            onvif: Some(8000),
            ..CameraPorts::default()
        };

        record_endpoint_port(&mut ports, "http://camera.example/onvif/device_service");
        record_endpoint_port(
            &mut ports,
            "https://camera.example:8443/onvif/media_service",
        );
        record_endpoint_port(&mut ports, "rtsp://camera.example/live");
        record_endpoint_port(&mut ports, "not a valid endpoint");

        assert_eq!(ports.http, Some(80));
        assert_eq!(ports.https, Some(8443));
        assert_eq!(ports.rtsp, Some(554));
        assert_eq!(ports.onvif, Some(8000));
    }

    #[test]
    fn session_timestamp_normalizer_logs_only_at_debug_and_trace() {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::fmt::MakeWriter;

        #[derive(Clone, Default)]
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> MakeWriter<'a> for SharedBuf {
            type Writer = BufWriter;
            fn make_writer(&'a self) -> Self::Writer {
                BufWriter(Arc::clone(&self.0))
            }
        }

        let run_at = |level: tracing::Level| -> String {
            let buf = SharedBuf::default();
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(level)
                .with_ansi(false)
                .with_writer(buf.clone())
                .finish();
            tracing::subscriber::with_default(subscriber, || {
                let mut norm = SessionTimestampNormalizer::new();
                norm.begin_session();
                assert_eq!(norm.normalize(Duration::from_secs(10)), Duration::ZERO);
                assert_eq!(
                    norm.normalize(Duration::from_secs(11)),
                    Duration::from_secs(1)
                );
                assert_eq!(
                    norm.normalize(Duration::from_secs(5)),
                    Duration::from_secs(0)
                );
            });
            String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
        };

        assert!(run_at(tracing::Level::INFO).is_empty());
        let debug_logs = run_at(tracing::Level::DEBUG);
        assert!(debug_logs.contains("re-anchored camera session timestamp origin"));
        assert!(debug_logs.contains("clamped backward camera session timestamp jump"));
        assert!(!debug_logs.contains("normalized session timestamp"));
        let trace_logs = run_at(tracing::Level::TRACE);
        assert!(trace_logs.contains("normalized session timestamp"));

        let scrubbed_url = safe_url_display("rtsp://admin:hunter2@192.0.2.9:554/stream1?token=xyz");
        assert_eq!(scrubbed_url, "rtsp://192.0.2.9:554/stream1?<query>");
        assert!(!scrubbed_url.contains("hunter2"));
        assert!(!scrubbed_url.contains("xyz"));
    }

    fn read_mock_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read as _;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 1024];
        let mut expected_total = None;
        for _ in 0..64 {
            let Ok(n) = stream.read(&mut chunk) else {
                break;
            };
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if expected_total.is_none()
                && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let headers = String::from_utf8_lossy(&buf[..hdr_end]);
                let content_len = headers
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0)
                    .min(64 * 1024);
                expected_total = Some(hdr_end + 4 + content_len);
            }
            if let Some(total) = expected_total
                && buf.len() >= total
            {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn onvif_probe_captures_tapo_ptz_tokens_and_16000hz_audio() {
        use std::io::Write as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for _ in 0..7 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let req = read_mock_http_request(&mut stream);
                let body = tapo_mock_onvif_soap_body(&req, port);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let config: CameraConfig = toml::from_str(&format!(
            "ip = '127.0.0.1'\nusername = 'Admin1'\npassword = 'secret'\nonvif_port = {port}\n"
        ))
        .unwrap();
        let camera = query_onvif(&config).unwrap();
        drop(handle);

        assert_eq!(camera.device.manufacturer.as_deref(), Some("tp-link"));
        assert_eq!(camera.device.model.as_deref(), Some("Tapo C225"));
        assert_eq!(
            camera.profiles[0].audio.as_ref().unwrap().sample_rate,
            Some(16_000)
        );
        assert_eq!(
            camera.profiles[0].audio.as_ref().unwrap().bitrate_kbps,
            Some(66)
        );
        assert!(camera.capabilities.ptz);
        let ptz = camera.ptz.as_ref().unwrap();
        assert!(ptz.continuous_move);
        let onvif_ptz = ptz.onvif.as_ref().unwrap();
        assert_eq!(
            onvif_ptz.service_url,
            format!("http://127.0.0.1:{port}/onvif/ptz_service")
        );
        assert_eq!(onvif_ptz.profile_token, "profile_1");
        assert_eq!(onvif_ptz.node_token.as_deref(), Some("PTZNODETOKEN"));
    }

    fn tapo_mock_onvif_soap_body(req: &str, port: u16) -> String {
        let inner = if req.contains("GetServices") {
            format!(
                "<tds:GetServicesResponse>\
                 <tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{port}/onvif/media_service</tds:XAddr><tds:Version><tt:Major>1</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>\
                 <tds:Service><tds:Namespace>http://www.onvif.org/ver20/ptz/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{port}/onvif/ptz_service</tds:XAddr><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>\
                 </tds:GetServicesResponse>"
            )
        } else if req.contains("GetDeviceInformation") {
            "<tds:GetDeviceInformationResponse><tds:Manufacturer>tp-link</tds:Manufacturer><tds:Model>Tapo C225</tds:Model><tds:FirmwareVersion>1.3.2</tds:FirmwareVersion><tds:SerialNumber>74613310</tds:SerialNumber><tds:HardwareId>2.0</tds:HardwareId></tds:GetDeviceInformationResponse>".to_owned()
        } else if req.contains("GetProfiles") {
            "<trt:GetProfilesResponse><trt:Profiles token=\"profile_1\"><tt:Name>mainStream</tt:Name>\
             <tt:AudioEncoderConfiguration token=\"audio_1\"><tt:Name>G711</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>G711</tt:Encoding><tt:Bitrate>65536</tt:Bitrate><tt:SampleRate>16000</tt:SampleRate><tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>0</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT60S</tt:SessionTimeout></tt:AudioEncoderConfiguration>\
             <tt:PTZConfiguration token=\"PTZTOKEN\"><tt:Name>PTZ</tt:Name><tt:UseCount>1</tt:UseCount><tt:NodeToken>PTZNODETOKEN</tt:NodeToken><tt:DefaultContinuousPanTiltVelocitySpace>http://www.onvif.org/ver10/tptz/PanTiltSpaces/VelocityGenericSpace</tt:DefaultContinuousPanTiltVelocitySpace></tt:PTZConfiguration>\
             </trt:Profiles></trt:GetProfilesResponse>".to_owned()
        } else if req.contains("GetStreamUri") {
            "<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://127.0.0.1:554/stream1</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetStreamUriResponse>".to_owned()
        } else if req.contains("GetNetworkInterfaces") {
            "<tds:GetNetworkInterfacesResponse/>".to_owned()
        } else if req.contains("GetHostname") {
            "<tds:GetHostnameResponse><tds:HostnameInformation><tt:FromDHCP>false</tt:FromDHCP><tt:Name>tapo-c225</tt:Name></tds:HostnameInformation></tds:GetHostnameResponse>".to_owned()
        } else {
            "<tds:GetScopesResponse/>".to_owned()
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\" xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\" xmlns:trt=\"http://www.onvif.org/ver10/media/wsdl\" xmlns:tt=\"http://www.onvif.org/ver10/schema\"><s:Body>{inner}</s:Body></s:Envelope>"
        )
    }
}
