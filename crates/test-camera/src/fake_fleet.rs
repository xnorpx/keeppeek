//! Long-running fake camera fleet with looping video and precomputed native events.
//!
//! Supports Dahua CGI, Hikvision ISAPI, Reolink Baichuan (`reo-proto`), Generic RTSP/ONVIF,
//! and TP-Link Tapo cameras synchronized to precomputed person and vehicle timelines.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use chrono::{SecondsFormat, Utc};
use retina::server::{Mp4Playback, RtspServer};
use serde::Deserialize;
use test_dahua::{DeviceProfile as DahuaProfile, EventPart as DahuaEventPart, FakeDahua};
use test_hikvision::{
    EventPart as HikvisionEventPart, FakeHikvision,
    onvif::{FakeOnvif, OnvifDeviceMedia, OnvifMediaProfile, notification as onvif_notification},
};
use test_tapo::{
    ControlTransport as TapoControlTransport, DetectionRecord as TapoDetectionRecord,
    DeviceProfile as TapoProfile, FakeTapo,
};

use crate::media::VideoSource;
use crate::reo::{ReoAlarmHub, ReoServer};
use crate::reolink_http::ReolinkHttpServer;
use crate::rtsp::relay::{LiveMetadataHub, Relay};
use crate::web_ui::CameraWebUiServer;

const EVENT_FILE_BYTES_MAX: u64 = 4 * 1024 * 1024;
const EVENT_INTERVALS_MAX: usize = 4096;
const EVENT_SAMPLES_MAX: usize = 16_384;
const EVENT_DETECTIONS_PER_SAMPLE_MAX: usize = 32;
const SCHEDULER_TICK: Duration = Duration::from_millis(100);
const REO_ACTIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const ONVIF_SOURCE_TOKEN: &str = "source-1";

/// Camera protocol emulated by [`RunningFakeCamera`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraProtocol {
    /// Dahua RTSP + HTTP CGI (`eventManager.cgi`, snapshots, PTZ) + ONVIF.
    Dahua,
    /// Hikvision RTSP + ISAPI (`alertStream`, snapshots, two-way audio) + ONVIF.
    Hikvision,
    /// Reolink native Baichuan TCP/UDP (`reo-proto` + alarm push) + HTTP API + ONVIF.
    ReoProto,
    /// Generic RTSP with live `vnd.onvif.metadata` XML + ONVIF PullPoint + camera Web UI.
    Rtsp,
    /// TP-Link Tapo RTSP (`stream1`/`stream2`) + KLAP/Legacy/8800 control + ONVIF PullPoint.
    Tapo,
}

impl CameraProtocol {
    /// Returns the canonical lowercase protocol name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dahua => "dahua",
            Self::Hikvision => "hikvision",
            Self::ReoProto => "reo-proto",
            Self::Rtsp => "rtsp",
            Self::Tapo => "tapo",
        }
    }

    /// Returns the default Intel CC-BY-4.0 surveillance clip filename for this protocol.
    pub const fn default_clip(self) -> &'static str {
        match self {
            Self::Dahua => "person-bicycle-car-detection.mp4",
            Self::Hikvision => "car-detection.mp4",
            Self::ReoProto => "people-detection.mp4",
            Self::Rtsp => "face-demographics-walking.mp4",
            Self::Tapo => "face-demographics-walking-and-pause.mp4",
        }
    }

    /// Returns the default display name for this protocol.
    pub const fn default_name(self) -> &'static str {
        match self {
            Self::Dahua => "Dahua Street",
            Self::Hikvision => "Hikvision Lot",
            Self::ReoProto => "Reolink Walkway",
            Self::Rtsp => "RTSP Corridor",
            Self::Tapo => "Tapo Entryway",
        }
    }

    /// Returns the default TOML table key for this protocol.
    pub const fn default_id(self) -> &'static str {
        match self {
            Self::Dahua => "dahua_street",
            Self::Hikvision => "hikvision_lot",
            Self::ReoProto => "reolink_walkway",
            Self::Rtsp => "rtsp_corridor",
            Self::Tapo => "tapo_entryway",
        }
    }

    /// Returns all five supported protocols in fleet order.
    pub const fn all() -> [Self; 5] {
        [
            Self::Dahua,
            Self::Hikvision,
            Self::ReoProto,
            Self::Rtsp,
            Self::Tapo,
        ]
    }
}

/// Normalized object class present in a precomputed event timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    /// Human / person detection.
    Person,
    /// Car, truck, bus, motorcycle, or bicycle detection.
    Vehicle,
}

impl EventKind {
    const fn onvif_class(self) -> &'static str {
        match self {
            Self::Person => "Human",
            Self::Vehicle => "Vehicle",
        }
    }

    const fn onvif_object_id(self) -> &'static str {
        match self {
            Self::Person => "1",
            Self::Vehicle => "2",
        }
    }

    const fn hikvision_target(self) -> &'static str {
        match self {
            Self::Person => "human",
            Self::Vehicle => "vehicle",
        }
    }

    const fn reolink_ai_type(self) -> &'static str {
        match self {
            Self::Person => "people",
            Self::Vehicle => "vehicle",
        }
    }

    const fn tapo_alarm_type(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Vehicle => "vehicle",
        }
    }
}

/// Coalesced presence interval for one object class in a looping clip.
#[derive(Debug, Clone, Deserialize)]
pub struct EventInterval {
    /// Object class (`person` or `vehicle`).
    pub kind: EventKind,
    /// Inclusive interval start offset in milliseconds from clip start.
    pub start_ms: u64,
    /// Exclusive interval end offset in milliseconds from clip start.
    pub end_ms: u64,
    /// Peak detection confidence in `0.0..=1.0`.
    pub confidence: f32,
    /// Normalized `[x, y, width, height]` bounding box in `0.0..=1.0`.
    pub bbox: [f32; 4],
}

/// Single frame detection used for RTSP `vnd.onvif.metadata` XML analytics frames.
#[derive(Debug, Clone, Deserialize)]
pub struct SampleDetection {
    /// Object class (`person` or `vehicle`).
    pub kind: EventKind,
    /// Detection confidence in `0.0..=1.0`.
    pub confidence: f32,
    /// Normalized `[x, y, width, height]` bounding box in `0.0..=1.0`.
    pub bbox: [f32; 4],
}

/// Timestamped set of frame detections inside a looping clip.
#[derive(Debug, Clone, Deserialize)]
pub struct EventSample {
    /// Offset in milliseconds from clip start.
    pub time_ms: u64,
    /// Detections visible at `time_ms`.
    pub detections: Vec<SampleDetection>,
}

/// Precomputed car and person event timeline synchronized to a looping MP4 clip.
#[derive(Debug, Clone, Deserialize)]
pub struct EventTimeline {
    /// Schema version (must equal `1`).
    pub schema_version: u32,
    /// Clip filename.
    pub clip: String,
    /// Total loop duration in milliseconds.
    pub duration_ms: u64,
    /// Presence intervals emitted over vendor and ONVIF PullPoint transports.
    pub intervals: Vec<EventInterval>,
    /// Periodic bounding-box samples emitted over RTSP `vnd.onvif.metadata`.
    #[serde(default)]
    pub samples: Vec<EventSample>,
}

impl EventTimeline {
    /// Loads and validates a precomputed JSON event timeline from disk.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read, exceeds size bounds, or fails validation.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let meta = std::fs::metadata(path)
            .with_context(|| format!("unable to stat event timeline {}", path.display()))?;
        ensure!(
            meta.len() <= EVENT_FILE_BYTES_MAX,
            "event timeline {} exceeds {EVENT_FILE_BYTES_MAX} bytes",
            path.display()
        );
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("unable to read event timeline {}", path.display()))?;
        let timeline: Self = serde_json::from_str(&raw)
            .with_context(|| format!("unable to parse event timeline {}", path.display()))?;
        timeline.validate()?;
        Ok(timeline)
    }

    /// Creates an empty timeline for a clip duration when no event metadata is attached.
    pub fn empty(clip: impl Into<String>, duration_ms: u64) -> Self {
        Self {
            schema_version: 1,
            clip: clip.into(),
            duration_ms: duration_ms.max(1_000),
            intervals: Vec::new(),
            samples: Vec::new(),
        }
    }

    /// Validates timeline bounds, timestamps, confidences, and normalized bounding boxes.
    ///
    /// # Errors
    /// Returns an error if any field violates schema or safety bounds.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.schema_version == 1,
            "unsupported event timeline schema_version {}",
            self.schema_version
        );
        ensure!(self.duration_ms > 0, "event timeline duration must be > 0");
        ensure!(
            self.intervals.len() <= EVENT_INTERVALS_MAX,
            "event timeline exceeds {EVENT_INTERVALS_MAX} intervals"
        );
        ensure!(
            self.samples.len() <= EVENT_SAMPLES_MAX,
            "event timeline exceeds {EVENT_SAMPLES_MAX} samples"
        );
        for interval in &self.intervals {
            ensure!(
                interval.start_ms < interval.end_ms,
                "invalid event interval {}..{}",
                interval.start_ms,
                interval.end_ms,
            );
            ensure!(
                interval.end_ms <= self.duration_ms,
                "event interval end {} exceeds duration {}",
                interval.end_ms,
                self.duration_ms,
            );
            validate_confidence_and_box(interval.confidence, interval.bbox)?;
        }
        for sample in &self.samples {
            ensure!(
                sample.time_ms <= self.duration_ms,
                "sample timestamp {} exceeds duration {}",
                sample.time_ms,
                self.duration_ms
            );
            ensure!(
                sample.detections.len() <= EVENT_DETECTIONS_PER_SAMPLE_MAX,
                "sample exceeds {EVENT_DETECTIONS_PER_SAMPLE_MAX} detections"
            );
            for detection in &sample.detections {
                validate_confidence_and_box(detection.confidence, detection.bbox)?;
            }
        }
        Ok(())
    }

    fn active_kinds_at(&self, position_ms: u64) -> BTreeMap<EventKind, &EventInterval> {
        let mut active = BTreeMap::new();
        for interval in &self.intervals {
            if interval.start_ms <= position_ms && position_ms < interval.end_ms {
                active.entry(interval.kind).or_insert(interval);
            }
        }
        active
    }

    fn nearest_sample_index(&self, position_ms: u64) -> Option<usize> {
        let mut best = None;
        for (idx, sample) in self.samples.iter().enumerate() {
            if sample.time_ms <= position_ms {
                best = Some(idx);
            } else {
                break;
            }
        }
        best
    }
}

fn validate_confidence_and_box(confidence: f32, bbox: [f32; 4]) -> anyhow::Result<()> {
    ensure!(
        confidence.is_finite() && (0.0..=1.0).contains(&confidence),
        "invalid detection confidence {confidence}"
    );
    for coord in bbox {
        ensure!(
            coord.is_finite() && (0.0..=1.0).contains(&coord),
            "invalid normalized bbox coordinate {coord}"
        );
    }
    Ok(())
}

/// Port bindings for a fake camera (`0` requests an OS-assigned ephemeral port).
#[derive(Debug, Clone, Copy)]
pub struct CameraPorts {
    /// RTSP server port (used by Dahua, Hikvision, Generic RTSP, and Tapo).
    pub rtsp: u16,
    /// HTTP CGI / ISAPI / Reolink HTTP / Tapo KLAP / Web UI port.
    pub http: u16,
    /// ONVIF Device + Media + Events PullPoint port.
    pub onvif: u16,
    /// Reolink Baichuan TCP port (`9000` by default in Docker).
    pub baichuan: u16,
    /// Tapo legacy HTTPS control port.
    pub tapo_https: u16,
    /// Tapo port-8800 media server port.
    pub tapo_media: u16,
}

impl CameraPorts {
    /// Non-privileged fixed ports suitable for non-root Docker containers.
    pub const fn container_defaults() -> Self {
        Self {
            rtsp: 8554,
            http: 8080,
            onvif: 8000,
            baichuan: 9000,
            tapo_https: 8443,
            tapo_media: 8800,
        }
    }

    /// Ephemeral OS-assigned ports suitable for parallel integration tests.
    pub const fn ephemeral() -> Self {
        Self {
            rtsp: 0,
            http: 0,
            onvif: 0,
            baichuan: 0,
            tapo_https: 0,
            tapo_media: 0,
        }
    }
}

/// Configuration for starting one [`RunningFakeCamera`].
#[derive(Debug, Clone)]
pub struct FakeCameraSpec {
    /// Emulated camera protocol.
    pub protocol: CameraProtocol,
    /// Camera identifier used in generated KeepPeek TOML.
    pub id: String,
    /// Human-readable camera display name.
    pub name: String,
    /// Local IPv4 interface to bind (`0.0.0.0` in Docker or `127.0.0.x` on loopback).
    pub bind_ip: Ipv4Addr,
    /// IPv4 address advertised in ONVIF and generated KeepPeek configuration.
    pub advertise_ip: Ipv4Addr,
    /// Permits binding non-loopback addresses for containerized deployments.
    pub allow_non_loopback: bool,
    /// MP4 clip served on the main profile.
    pub main_media: PathBuf,
    /// MP4 clip served on the sub profile.
    pub sub_media: PathBuf,
    /// Precomputed person/vehicle timeline looped with video playback.
    pub timeline: EventTimeline,
    /// Username accepted by camera authentication.
    pub username: String,
    /// Password accepted by camera authentication.
    pub password: String,
    /// Reolink UID advertised for Baichuan UDP.
    pub uid: String,
    /// TCP port bindings.
    pub ports: CameraPorts,
    /// Speed multiplier applied to the event timeline (`1.0` for real-time sync).
    pub event_speed_scale: f64,
}

/// Active endpoints reported by a running fake camera.
#[derive(Debug, Clone)]
pub struct FakeCameraEndpoints {
    /// Emulated protocol.
    pub protocol: CameraProtocol,
    /// Camera identifier key.
    pub id: String,
    /// Camera display name.
    pub name: String,
    /// Advertised camera IPv4 address.
    pub advertise_ip: Ipv4Addr,
    /// Username accepted by the camera.
    pub username: String,
    /// Password accepted by the camera.
    pub password: String,
    /// Reolink UID (when `protocol == CameraProtocol::ReoProto`).
    pub uid: String,
    /// ONVIF port.
    pub onvif_port: u16,
    /// HTTP CGI / ISAPI / Reolink HTTP / Tapo KLAP / Web UI port.
    pub http_port: u16,
    /// Main RTSP URL (or synthetic Baichuan URL for `ReoProto`).
    pub main_rtsp_url: String,
    /// Sub RTSP URL (or synthetic Baichuan URL for `ReoProto`).
    pub sub_rtsp_url: String,
    /// Bound Baichuan TCP port for `ReoProto`.
    pub baichuan_port: Option<u16>,
    /// Bound Baichuan UDP primary port for `ReoProto`.
    pub bcudp_port: Option<u16>,
    /// Bound Tapo legacy HTTPS control port.
    pub tapo_https_port: Option<u16>,
    /// Bound Tapo port-8800 media port.
    pub tapo_media_port: Option<u16>,
}

impl FakeCameraEndpoints {
    fn from_spec(
        spec: &FakeCameraSpec,
        onvif_port: u16,
        http_port: u16,
        main_rtsp_url: String,
        sub_rtsp_url: String,
    ) -> Self {
        Self {
            protocol: spec.protocol,
            id: spec.id.clone(),
            name: spec.name.clone(),
            advertise_ip: spec.advertise_ip,
            username: spec.username.clone(),
            password: spec.password.clone(),
            uid: spec.uid.clone(),
            onvif_port,
            http_port,
            main_rtsp_url,
            sub_rtsp_url,
            baichuan_port: None,
            bcudp_port: None,
            tapo_https_port: None,
            tapo_media_port: None,
        }
    }

    /// Renders a ready-to-use KeepPeek `[cameras.<id>]` configuration entry.
    pub fn keeppeek_toml(&self) -> String {
        let mut out = String::with_capacity(512);
        let _ = writeln!(out, "[cameras.{}]", self.id);
        let _ = writeln!(out, "display_name = {:?}", self.name);
        let _ = writeln!(out, "ip = \"{}\"", self.advertise_ip);
        let _ = writeln!(out, "username = {:?}", self.username);
        let _ = writeln!(out, "password = {:?}", self.password);
        let _ = writeln!(out, "onvif_port = {}", self.onvif_port);
        self.write_protocol_toml(&mut out);
        out
    }

    fn write_protocol_toml(&self, out: &mut String) {
        match self.protocol {
            CameraProtocol::Dahua => {
                self.write_vendor_rtsp_toml(out, "Dahua");
            }
            CameraProtocol::Hikvision => {
                self.write_vendor_rtsp_toml(out, "Hikvision");
            }
            CameraProtocol::ReoProto => {
                let _ = writeln!(out, "manufacturer = \"Reolink\"");
                let _ = writeln!(out, "http_port = {}", self.http_port);
                let _ = writeln!(out, "uid = {:?}", self.uid);
                let _ = writeln!(out, "backend = \"reo-proto\"");
                let _ = writeln!(out, "transport = \"tcp\"");
                let _ = writeln!(out, "\n[cameras.{}.events]", self.id);
                let _ = writeln!(out, "mode = \"vendor\"");
            }
            CameraProtocol::Rtsp => {
                let _ = writeln!(out, "http_port = {}", self.http_port);
                let _ = writeln!(out, "main_rtsp_url = {:?}", self.main_rtsp_url);
                let _ = writeln!(out, "sub_rtsp_url = {:?}", self.sub_rtsp_url);
                let _ = writeln!(out, "backend = \"retina\"");
                let _ = writeln!(out, "transport = \"tcp\"");
                let _ = writeln!(out, "\n[cameras.{}.events]", self.id);
                let _ = writeln!(out, "mode = \"onvif-pullpoint\"");
                let _ = writeln!(out, "metadata_stream = \"enabled\"");
                let _ = writeln!(
                    out,
                    "event_service_url = \"http://{}:{}/onvif/events_service\"",
                    self.advertise_ip, self.onvif_port
                );
                let _ = writeln!(out, "source_tokens = [\"{ONVIF_SOURCE_TOKEN}\"]");
            }
            CameraProtocol::Tapo => self.write_tapo_toml(out),
        }
    }

    fn write_vendor_rtsp_toml(&self, out: &mut String, manufacturer: &str) {
        let _ = writeln!(out, "manufacturer = \"{manufacturer}\"");
        let _ = writeln!(out, "http_port = {}", self.http_port);
        let _ = writeln!(out, "main_rtsp_url = {:?}", self.main_rtsp_url);
        let _ = writeln!(out, "sub_rtsp_url = {:?}", self.sub_rtsp_url);
        let _ = writeln!(out, "backend = \"retina\"");
        let _ = writeln!(out, "transport = \"tcp\"");
        let _ = writeln!(out, "\n[cameras.{}.events]", self.id);
        let _ = writeln!(out, "mode = \"vendor\"");
    }

    fn write_tapo_toml(&self, out: &mut String) {
        let _ = writeln!(out, "manufacturer = \"TP-Link\"");
        let _ = writeln!(out, "main_rtsp_url = {:?}", self.main_rtsp_url);
        let _ = writeln!(out, "sub_rtsp_url = {:?}", self.sub_rtsp_url);
        let _ = writeln!(out, "backend = \"retina\"");
        let _ = writeln!(out, "transport = \"tcp\"");
        let _ = writeln!(out, "\n[cameras.{}.events]", self.id);
        let _ = writeln!(out, "mode = \"onvif-pullpoint\"");
        let _ = writeln!(
            out,
            "event_service_url = \"http://{}:{}/onvif/events_service\"",
            self.advertise_ip, self.onvif_port
        );
        let _ = writeln!(out, "source_tokens = [\"{ONVIF_SOURCE_TOKEN}\"]");
        let _ = writeln!(out, "\n[cameras.{}.tapo]", self.id);
        let _ = writeln!(out, "protocol = \"klap_auto\"");
        let _ = writeln!(out, "control_port = {}", self.http_port);
        if let Some(port) = self.tapo_media_port {
            let _ = writeln!(out, "media_port = {port}");
        }
        let _ = writeln!(out, "cloud_email = {:?}", self.username);
        let _ = writeln!(out, "cloud_password = {:?}", self.password);
        let _ = writeln!(out, "event_poll_interval_secs = 15");
    }
}

enum ProtocolServers {
    Dahua {
        _rtsp: RtspServer,
        _dahua: Arc<FakeDahua>,
        _onvif: FakeOnvif,
    },
    Hikvision {
        _rtsp: RtspServer,
        _hikvision: Arc<FakeHikvision>,
        _onvif: FakeOnvif,
    },
    ReoProto {
        _reo: ReoServer,
        _http: ReolinkHttpServer,
        _onvif: FakeOnvif,
    },
    Rtsp {
        _upstream: RtspServer,
        _relay: Relay,
        _web_ui: CameraWebUiServer,
        _onvif: Arc<FakeOnvif>,
    },
    Tapo {
        _rtsp: RtspServer,
        _tapo: Arc<FakeTapo>,
        _onvif: Arc<FakeOnvif>,
    },
}

/// Running fake camera with RAII shutdown of all network listeners and event scheduler.
pub struct RunningFakeCamera {
    endpoints: FakeCameraEndpoints,
    stop: Arc<AtomicBool>,
    scheduler: Option<JoinHandle<()>>,
    _servers: ProtocolServers,
}

impl RunningFakeCamera {
    /// Starts the fake camera and its synchronized event emitter thread.
    ///
    /// # Errors
    /// Returns an error if media clips are invalid, timeline validation fails, or any port cannot bind.
    pub fn start(spec: FakeCameraSpec) -> anyhow::Result<Self> {
        ensure!(
            spec.event_speed_scale.is_finite() && spec.event_speed_scale > 0.0,
            "event_speed_scale must be finite and positive"
        );
        spec.timeline.validate()?;
        let main = VideoSource::from_mp4(&spec.main_media)
            .with_context(|| format!("unable to load main clip {}", spec.main_media.display()))?;
        let sub = VideoSource::from_mp4(&spec.sub_media)
            .with_context(|| format!("unable to load sub clip {}", spec.sub_media.display()))?;

        let stop = Arc::new(AtomicBool::new(false));
        let playback = Mp4Playback::realtime_looping(Duration::ZERO);
        let (endpoints, servers, sink) = match spec.protocol {
            CameraProtocol::Dahua => start_dahua(&spec, &main, &sub, playback)?,
            CameraProtocol::Hikvision => start_hikvision(&spec, &main, &sub, playback)?,
            CameraProtocol::ReoProto => start_reolink(&spec, main, sub)?,
            CameraProtocol::Rtsp => start_rtsp(&spec, &main, &sub, playback)?,
            CameraProtocol::Tapo => start_tapo(&spec, &main, &sub, playback)?,
        };

        let worker_stop = Arc::clone(&stop);
        let timeline = spec.timeline;
        let speed = spec.event_speed_scale;
        let thread_name = format!("fake-events-{}", spec.protocol.as_str());
        let scheduler = thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_event_scheduler(&timeline, speed, sink, &worker_stop))?;

        Ok(Self {
            endpoints,
            stop,
            scheduler: Some(scheduler),
            _servers: servers,
        })
    }

    /// Returns the bound endpoints and KeepPeek connection metadata.
    pub const fn endpoints(&self) -> &FakeCameraEndpoints {
        &self.endpoints
    }
}

impl Drop for RunningFakeCamera {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.scheduler.take() {
            let _ = handle.join();
        }
    }
}

fn start_dahua(
    spec: &FakeCameraSpec,
    main: &VideoSource,
    sub: &VideoSource,
    playback: Mp4Playback,
) -> anyhow::Result<(FakeCameraEndpoints, ProtocolServers, EventSink)> {
    let rtsp = RtspServer::from_named_mp4_streams_with_playback(
        SocketAddr::from((spec.bind_ip, spec.ports.rtsp)),
        [
            ("main", spec.main_media.as_path()),
            ("sub", spec.sub_media.as_path()),
        ],
        playback,
        false,
    )?;
    let rtsp_port = rtsp.address().port();
    let main_rtsp_url = format!("rtsp://{}:{rtsp_port}/main", spec.advertise_ip);
    let sub_rtsp_url = format!("rtsp://{}:{rtsp_port}/sub", spec.advertise_ip);

    let dahua = Arc::new(
        FakeDahua::builder()
            .profile(DahuaProfile::ipc_t54ir_ze_s3())
            .bind_ip(spec.bind_ip)
            .bind_port(spec.ports.http)
            .allow_non_loopback(spec.allow_non_loopback)
            .continuous(true)
            .credentials(&spec.username, &spec.password)
            .start()?,
    );
    let http_port = dahua.address().port();
    let onvif = start_onvif_server(
        spec,
        "Dahua",
        "IPC-T54IR-ZE-S3",
        "3.142.15OG001.0.R",
        "DAHUA-FAKE-0001",
        main,
        sub,
        &main_rtsp_url,
        &sub_rtsp_url,
        false,
    )?;
    let onvif_port = onvif.address().port();
    let endpoints =
        FakeCameraEndpoints::from_spec(spec, onvif_port, http_port, main_rtsp_url, sub_rtsp_url);
    let sink = EventSink::Dahua(Arc::clone(&dahua));
    Ok((
        endpoints,
        ProtocolServers::Dahua {
            _rtsp: rtsp,
            _dahua: dahua,
            _onvif: onvif,
        },
        sink,
    ))
}

fn start_hikvision(
    spec: &FakeCameraSpec,
    main: &VideoSource,
    sub: &VideoSource,
    playback: Mp4Playback,
) -> anyhow::Result<(FakeCameraEndpoints, ProtocolServers, EventSink)> {
    let rtsp = RtspServer::from_named_mp4_streams_with_playback(
        SocketAddr::from((spec.bind_ip, spec.ports.rtsp)),
        [
            ("Streaming/Channels/101", spec.main_media.as_path()),
            ("Streaming/Channels/102", spec.sub_media.as_path()),
        ],
        playback,
        false,
    )?;
    let rtsp_port = rtsp.address().port();
    let main_rtsp_url = format!(
        "rtsp://{}:{rtsp_port}/Streaming/Channels/101",
        spec.advertise_ip
    );
    let sub_rtsp_url = format!(
        "rtsp://{}:{rtsp_port}/Streaming/Channels/102",
        spec.advertise_ip
    );

    let hikvision = Arc::new(
        FakeHikvision::builder()
            .bind_ip(spec.bind_ip)
            .bind_port(spec.ports.http)
            .allow_non_loopback(spec.allow_non_loopback)
            .continuous(true)
            .credentials(&spec.username, &spec.password)
            .start()?,
    );
    let http_port = hikvision.address().port();
    let onvif = start_onvif_server(
        spec,
        "Hikvision",
        "DS-2CD2387G2-LU",
        "V5.7.15",
        "HIK-FAKE-0001",
        main,
        sub,
        &main_rtsp_url,
        &sub_rtsp_url,
        false,
    )?;
    let onvif_port = onvif.address().port();
    let endpoints =
        FakeCameraEndpoints::from_spec(spec, onvif_port, http_port, main_rtsp_url, sub_rtsp_url);
    let sink = EventSink::Hikvision(Arc::clone(&hikvision));
    Ok((
        endpoints,
        ProtocolServers::Hikvision {
            _rtsp: rtsp,
            _hikvision: hikvision,
            _onvif: onvif,
        },
        sink,
    ))
}

fn start_reolink(
    spec: &FakeCameraSpec,
    main: VideoSource,
    sub: VideoSource,
) -> anyhow::Result<(FakeCameraEndpoints, ProtocolServers, EventSink)> {
    let alarm_hub = Arc::new(ReoAlarmHub::new());
    let reo = ReoServer::start_with_alarms(
        SocketAddr::new(IpAddr::V4(spec.bind_ip), spec.ports.baichuan),
        spec.username.clone(),
        spec.password.clone(),
        main.clone(),
        sub.clone(),
        None,
        spec.uid.clone(),
        1,
        Some(Arc::clone(&alarm_hub)),
    )?;
    let baichuan_port = reo.tcp_port().unwrap_or(spec.ports.baichuan);
    let bcudp_port = reo.primary_udp_port();
    let main_rtsp_url = format!("rtsp://{}:{baichuan_port}/main", spec.advertise_ip);
    let sub_rtsp_url = format!("rtsp://{}:{baichuan_port}/sub", spec.advertise_ip);

    let onvif = start_onvif_server(
        spec,
        "Reolink",
        "RLC-810A",
        "v3.1.0.2948",
        &spec.uid,
        &main,
        &sub,
        &main_rtsp_url,
        &sub_rtsp_url,
        false,
    )?;
    let onvif_port = onvif.address().port();
    let http = ReolinkHttpServer::start(
        SocketAddr::new(IpAddr::V4(spec.bind_ip), spec.ports.http),
        spec.username.clone(),
        spec.password.clone(),
        main,
        sub,
        onvif_port,
        1,
    )?;
    let http_port = http.address().port();
    let mut endpoints =
        FakeCameraEndpoints::from_spec(spec, onvif_port, http_port, main_rtsp_url, sub_rtsp_url);
    endpoints.baichuan_port = Some(baichuan_port);
    endpoints.bcudp_port = Some(bcudp_port);
    let sink = EventSink::ReoProto {
        hub: alarm_hub,
        last_refresh: Instant::now(),
    };
    Ok((
        endpoints,
        ProtocolServers::ReoProto {
            _reo: reo,
            _http: http,
            _onvif: onvif,
        },
        sink,
    ))
}

fn start_rtsp(
    spec: &FakeCameraSpec,
    main: &VideoSource,
    sub: &VideoSource,
    playback: Mp4Playback,
) -> anyhow::Result<(FakeCameraEndpoints, ProtocolServers, EventSink)> {
    let upstream = RtspServer::from_named_mp4_streams_with_playback(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        [
            ("main", spec.main_media.as_path()),
            ("sub", spec.sub_media.as_path()),
        ],
        playback,
        false,
    )?;
    let metadata_hub = Arc::new(LiveMetadataHub::new());
    let relay = Relay::start_live(
        SocketAddr::from((spec.bind_ip, spec.ports.rtsp)),
        upstream.address(),
        "vnd.onvif.metadata".to_owned(),
        Arc::clone(&metadata_hub),
    )?;
    let rtsp_port = relay.address().port();
    let main_rtsp_url = format!("rtsp://{}:{rtsp_port}/main", spec.advertise_ip);
    let sub_rtsp_url = format!("rtsp://{}:{rtsp_port}/sub", spec.advertise_ip);

    let onvif = Arc::new(start_onvif_server(
        spec,
        "KeepPeek",
        "Generic-RTSP-ONVIF",
        "1.0.0",
        "RTSP-FAKE-0001",
        main,
        sub,
        &main_rtsp_url,
        &sub_rtsp_url,
        false,
    )?);
    let onvif_port = onvif.address().port();
    let web_ui = CameraWebUiServer::start(
        SocketAddr::from((spec.bind_ip, spec.ports.http)),
        spec.name.clone(),
    )?;
    let http_port = web_ui.address().port();
    let endpoints =
        FakeCameraEndpoints::from_spec(spec, onvif_port, http_port, main_rtsp_url, sub_rtsp_url);
    let sink = EventSink::Rtsp {
        onvif: Arc::clone(&onvif),
        metadata: metadata_hub,
    };
    Ok((
        endpoints,
        ProtocolServers::Rtsp {
            _upstream: upstream,
            _relay: relay,
            _web_ui: web_ui,
            _onvif: onvif,
        },
        sink,
    ))
}

fn start_tapo(
    spec: &FakeCameraSpec,
    main: &VideoSource,
    sub: &VideoSource,
    playback: Mp4Playback,
) -> anyhow::Result<(FakeCameraEndpoints, ProtocolServers, EventSink)> {
    let rtsp = RtspServer::from_named_mp4_streams_with_playback(
        SocketAddr::from((spec.bind_ip, spec.ports.rtsp)),
        [
            ("stream1", spec.main_media.as_path()),
            ("stream2", spec.sub_media.as_path()),
        ],
        playback,
        true,
    )?;
    let rtsp_port = rtsp.address().port();
    let main_rtsp_url = format!("rtsp://{}:{rtsp_port}/stream1", spec.advertise_ip);
    let sub_rtsp_url = format!("rtsp://{}:{rtsp_port}/stream2", spec.advertise_ip);

    let profile = TapoProfile::ptz().with_control_transport(TapoControlTransport::KlapV2);
    let tapo = Arc::new(
        FakeTapo::builder()
            .profile(profile.clone())
            .bind_ip(spec.bind_ip)
            .legacy_port(spec.ports.tapo_https)
            .klap_port(spec.ports.http)
            .media_port(spec.ports.tapo_media)
            .allow_non_loopback(spec.allow_non_loopback)
            .continuous(true)
            .credentials(&spec.username, &spec.password)
            .start()?,
    );
    let http_port = tapo.klap_address().port();
    let tapo_https_port = tapo.legacy_address().port();
    let tapo_media_port = tapo.media_address().port();
    let onvif = Arc::new(start_onvif_server(
        spec,
        profile.manufacturer(),
        profile.model(),
        profile.firmware(),
        profile.device_id(),
        main,
        sub,
        &main_rtsp_url,
        &sub_rtsp_url,
        true,
    )?);
    let onvif_port = onvif.address().port();
    let mut endpoints =
        FakeCameraEndpoints::from_spec(spec, onvif_port, http_port, main_rtsp_url, sub_rtsp_url);
    endpoints.tapo_https_port = Some(tapo_https_port);
    endpoints.tapo_media_port = Some(tapo_media_port);
    let sink = EventSink::Tapo {
        onvif: Arc::clone(&onvif),
        tapo: Arc::clone(&tapo),
        started_epoch: BTreeMap::new(),
    };
    Ok((
        endpoints,
        ProtocolServers::Tapo {
            _rtsp: rtsp,
            _tapo: tapo,
            _onvif: onvif,
        },
        sink,
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "ONVIF device metadata groups standard GetDeviceInformation and Media profiles"
)]
fn start_onvif_server(
    spec: &FakeCameraSpec,
    manufacturer: &str,
    model: &str,
    firmware: &str,
    serial: &str,
    main: &VideoSource,
    sub: &VideoSource,
    main_rtsp_url: &str,
    sub_rtsp_url: &str,
    tapo_smart_events: bool,
) -> anyhow::Result<FakeOnvif> {
    let mut builder = FakeOnvif::builder()
        .bind_ip(spec.bind_ip)
        .bind_port(spec.ports.onvif)
        .allow_non_loopback(spec.allow_non_loopback)
        .continuous(true)
        .tapo_smart_events(tapo_smart_events)
        .credentials(&spec.username, &spec.password)
        .device_media(OnvifDeviceMedia {
            manufacturer: manufacturer.to_owned(),
            model: model.to_owned(),
            firmware: firmware.to_owned(),
            serial: serial.to_owned(),
            main: OnvifMediaProfile {
                token: "main".to_owned(),
                name: "Main".to_owned(),
                encoding: main.codec.onvif_name().to_owned(),
                width: main.width,
                height: main.height,
                fps: main.fps,
                stream_url: main_rtsp_url.to_owned(),
            },
            sub: OnvifMediaProfile {
                token: "sub".to_owned(),
                name: "Sub".to_owned(),
                encoding: sub.codec.onvif_name().to_owned(),
                width: sub.width,
                height: sub.height,
                fps: sub.fps,
                stream_url: sub_rtsp_url.to_owned(),
            },
        });
    if spec.ports.onvif != 0 {
        builder =
            builder.advertise_origin(format!("http://{}:{}", spec.advertise_ip, spec.ports.onvif));
    }
    builder.start()
}

enum EventSink {
    Dahua(Arc<FakeDahua>),
    Hikvision(Arc<FakeHikvision>),
    ReoProto {
        hub: Arc<ReoAlarmHub>,
        last_refresh: Instant,
    },
    Rtsp {
        onvif: Arc<FakeOnvif>,
        metadata: Arc<LiveMetadataHub>,
    },
    Tapo {
        onvif: Arc<FakeOnvif>,
        tapo: Arc<FakeTapo>,
        started_epoch: BTreeMap<EventKind, i64>,
    },
}

fn run_event_scheduler(
    timeline: &EventTimeline,
    speed_scale: f64,
    mut sink: EventSink,
    stop: &AtomicBool,
) {
    let origin = Instant::now();
    let mut active_kinds: BTreeSet<EventKind> = BTreeSet::new();
    let mut rtsp_state = RtspSampleState::default();

    // Intentionally loops until `RunningFakeCamera::drop` sets `stop`.
    while !stop.load(Ordering::Acquire) {
        let elapsed_ms = (origin.elapsed().as_secs_f64() * 1000.0 * speed_scale) as u64;
        let loop_index = elapsed_ms / timeline.duration_ms;
        let position_ms = elapsed_ms % timeline.duration_ms;
        let now_kinds: BTreeSet<EventKind> = timeline
            .active_kinds_at(position_ms)
            .keys()
            .copied()
            .collect();
        let started: Vec<EventKind> = now_kinds.difference(&active_kinds).copied().collect();
        let stopped: Vec<EventKind> = active_kinds.difference(&now_kinds).copied().collect();
        let utc_now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);

        emit_tick(
            &mut sink,
            timeline,
            &now_kinds,
            &started,
            &stopped,
            &utc_now,
            loop_index,
            position_ms,
            &mut rtsp_state,
        );
        active_kinds = now_kinds;
        thread::sleep(SCHEDULER_TICK);
    }
}

#[derive(Default)]
struct RtspSampleState {
    last_sample_key: Option<(u64, usize)>,
    last_metadata_kinds: BTreeSet<EventKind>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "tick dispatch passes precomputed interval diff and loop cursor into one protocol sink"
)]
fn emit_tick(
    sink: &mut EventSink,
    timeline: &EventTimeline,
    now_kinds: &BTreeSet<EventKind>,
    started: &[EventKind],
    stopped: &[EventKind],
    utc_now: &str,
    loop_index: u64,
    position_ms: u64,
    rtsp_state: &mut RtspSampleState,
) {
    match sink {
        EventSink::Dahua(dahua) => emit_dahua(dahua, started, stopped),
        EventSink::Hikvision(hikvision) => emit_hikvision(hikvision, started, stopped),
        EventSink::ReoProto { hub, last_refresh } => {
            emit_reolink(hub, last_refresh, now_kinds, started, stopped);
        }
        EventSink::Rtsp { onvif, metadata } => emit_rtsp(
            onvif,
            metadata,
            timeline,
            started,
            stopped,
            utc_now,
            loop_index,
            position_ms,
            rtsp_state,
        ),
        EventSink::Tapo {
            onvif,
            tapo,
            started_epoch,
        } => emit_tapo(onvif, tapo, started_epoch, started, stopped, utc_now),
    }
}

fn emit_dahua(dahua: &FakeDahua, started: &[EventKind], stopped: &[EventKind]) {
    for kind in started {
        dahua.publish_event(&dahua_part(*kind, true));
    }
    for kind in stopped {
        dahua.publish_event(&dahua_part(*kind, false));
    }
}

fn emit_hikvision(hikvision: &FakeHikvision, started: &[EventKind], stopped: &[EventKind]) {
    for kind in started {
        hikvision.publish_alert(HikvisionEventPart::classified(
            true,
            kind.hikvision_target(),
        ));
    }
    for kind in stopped {
        hikvision.publish_alert(HikvisionEventPart::classified(
            false,
            kind.hikvision_target(),
        ));
    }
}

fn emit_reolink(
    hub: &ReoAlarmHub,
    last_refresh: &mut Instant,
    now_kinds: &BTreeSet<EventKind>,
    started: &[EventKind],
    stopped: &[EventKind],
) {
    let changed = !started.is_empty() || !stopped.is_empty();
    let should_refresh =
        !now_kinds.is_empty() && last_refresh.elapsed() >= REO_ACTIVE_REFRESH_INTERVAL;
    if changed || should_refresh {
        hub.publish_xml(reolink_alarm_xml(now_kinds));
        *last_refresh = Instant::now();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "RTSP sink emits synchronized ONVIF PullPoint transitions and analytics XML samples"
)]
fn emit_rtsp(
    onvif: &FakeOnvif,
    metadata: &LiveMetadataHub,
    timeline: &EventTimeline,
    started: &[EventKind],
    stopped: &[EventKind],
    utc_now: &str,
    loop_index: u64,
    position_ms: u64,
    state: &mut RtspSampleState,
) {
    for kind in started {
        let _ = onvif.push(onvif_notification(
            onvif_object_topic(*kind),
            true,
            "Changed",
            utc_now,
            ONVIF_SOURCE_TOKEN,
        ));
    }
    for kind in stopped {
        let _ = onvif.push(onvif_notification(
            onvif_object_topic(*kind),
            false,
            "Changed",
            utc_now,
            ONVIF_SOURCE_TOKEN,
        ));
    }
    if let Some(sample_idx) = timeline.nearest_sample_index(position_ms) {
        let key = (loop_index, sample_idx);
        if state.last_sample_key != Some(key) {
            state.last_sample_key = Some(key);
            let sample = &timeline.samples[sample_idx];
            let doc =
                rtsp_analytics_xml(utc_now, &sample.detections, &mut state.last_metadata_kinds);
            metadata.publish(doc);
        }
    } else if !state.last_metadata_kinds.is_empty() {
        let doc = rtsp_analytics_xml(utc_now, &[], &mut state.last_metadata_kinds);
        metadata.publish(doc);
    }
}

fn emit_tapo(
    onvif: &FakeOnvif,
    tapo: &FakeTapo,
    started_epoch: &mut BTreeMap<EventKind, i64>,
    started: &[EventKind],
    stopped: &[EventKind],
    utc_now: &str,
) {
    let now_epoch = Utc::now().timestamp();
    for kind in started {
        started_epoch.insert(*kind, now_epoch);
        let _ = onvif.push(onvif_notification(
            tapo_onvif_topic(*kind),
            true,
            "Initialized",
            utc_now,
            ONVIF_SOURCE_TOKEN,
        ));
    }
    for kind in stopped {
        let _ = onvif.push(onvif_notification(
            tapo_onvif_topic(*kind),
            false,
            "Initialized",
            utc_now,
            ONVIF_SOURCE_TOKEN,
        ));
        let start_time = started_epoch.remove(kind).unwrap_or(now_epoch);
        tapo.record_detection(TapoDetectionRecord {
            start_time,
            end_time: now_epoch.max(start_time + 1),
            alarm_type: kind.tapo_alarm_type().to_owned(),
            device_id: None,
        });
    }
}

fn dahua_part(kind: EventKind, start: bool) -> DahuaEventPart {
    match kind {
        EventKind::Person => DahuaEventPart::smart_motion_human(0, start),
        EventKind::Vehicle => DahuaEventPart::smart_motion_vehicle(0, start),
    }
}

const fn onvif_object_topic(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Person => "RuleEngine/ObjectDetector/Person",
        EventKind::Vehicle => "RuleEngine/ObjectDetector/Vehicle",
    }
}

const fn tapo_onvif_topic(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Person => "RuleEngine/PeopleDetector/People",
        EventKind::Vehicle => "RuleEngine/ObjectDetector/Vehicle",
    }
}

fn reolink_alarm_xml(active: &BTreeSet<EventKind>) -> String {
    if active.is_empty() {
        "<body><AlarmEventList><AlarmEvent><channelId>0</channelId><status>none</status><AItype>none</AItype></AlarmEvent></AlarmEventList></body>".to_owned()
    } else {
        let ai_types = active
            .iter()
            .map(|kind| kind.reolink_ai_type())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "<body><AlarmEventList><AlarmEvent><channelId>0</channelId><status>MD</status><AItype>{ai_types}</AItype></AlarmEvent></AlarmEventList></body>"
        )
    }
}

fn rtsp_analytics_xml(
    utc_time: &str,
    detections: &[SampleDetection],
    previous_kinds: &mut BTreeSet<EventKind>,
) -> Vec<u8> {
    let current_kinds: BTreeSet<EventKind> = detections.iter().map(|det| det.kind).collect();
    let mut inner = String::with_capacity(512);
    for det in detections {
        let [x, y, w, h] = det.bbox;
        let left = x.mul_add(2.0, -1.0).clamp(-1.0, 1.0);
        let right = (x + w).mul_add(2.0, -1.0).clamp(left, 1.0);
        let top = y.mul_add(-2.0, 1.0).clamp(-1.0, 1.0);
        let bottom = (y + h).mul_add(-2.0, 1.0).clamp(-1.0, top);
        let _ = write!(
            inner,
            "<tt:Object ObjectId=\"{}\"><tt:Appearance><tt:Class><tt:Type Likelihood=\"{:.3}\">{}</tt:Type></tt:Class><tt:Shape><tt:BoundingBox left=\"{left:.4}\" right=\"{right:.4}\" top=\"{top:.4}\" bottom=\"{bottom:.4}\"/></tt:Shape></tt:Appearance></tt:Object>",
            det.kind.onvif_object_id(),
            det.confidence,
            det.kind.onvif_class(),
        );
    }
    let deleted: Vec<EventKind> = previous_kinds.difference(&current_kinds).copied().collect();
    if !deleted.is_empty() {
        inner.push_str("<tt:ObjectTree>");
        for kind in deleted {
            let _ = write!(
                inner,
                "<tt:Delete ObjectId=\"{}\"/>",
                kind.onvif_object_id()
            );
        }
        inner.push_str("</tt:ObjectTree>");
    }
    *previous_kinds = current_kinds;
    format!(
        "<tt:MetadataStream xmlns:tt=\"http://www.onvif.org/ver10/schema\"><tt:VideoAnalytics><tt:Frame UtcTime=\"{utc_time}\" Source=\"{ONVIF_SOURCE_TOKEN}\">{inner}</tt:Frame></tt:VideoAnalytics></tt:MetadataStream>"
    )
    .into_bytes()
}

/// Resolves the default event timeline path for `clip_path` inside `events_dir`.
pub fn default_events_path(events_dir: &Path, clip_path: &Path) -> Option<PathBuf> {
    let stem = clip_path.file_stem()?.to_str()?;
    let candidate = events_dir.join(format!("{stem}.events.json"));
    candidate.is_file().then_some(candidate)
}

/// Parses a protocol name string into [`CameraProtocol`].
///
/// # Errors
/// Returns an error if the protocol name is unrecognized.
pub fn parse_protocol(raw: &str) -> anyhow::Result<CameraProtocol> {
    match raw.to_ascii_lowercase().as_str() {
        "dahua" => Ok(CameraProtocol::Dahua),
        "hikvision" => Ok(CameraProtocol::Hikvision),
        "reo-proto" | "reolink" => Ok(CameraProtocol::ReoProto),
        "rtsp" | "generic-rtsp" | "onvif" => Ok(CameraProtocol::Rtsp),
        "tapo" => Ok(CameraProtocol::Tapo),
        _ => bail!(
            "unknown fake camera protocol '{raw}'; expected dahua, hikvision, reo-proto, rtsp, or tapo"
        ),
    }
}
