use crate::crypto::{LegacyHashAlg, MediaDigestAlg};
use crate::ts::{AudioCodecFixture, VideoCodecFixture};

/// Maximum number of child devices modeled on an H200-class hub.
pub const HUB_CHILDREN_MAX: usize = 64;

/// Control transport mode emulated by [`crate::FakeTapo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ControlTransport {
    /// Legacy Tapo HTTPS control server (port 443 equivalent).
    #[default]
    LegacyHttps,
    /// KLAP v1 HTTP control server (port 80 equivalent).
    KlapV1,
    /// KLAP v2 HTTP control server (port 80 equivalent).
    KlapV2,
    /// Rejects KLAP v1 handshake so client falls back to KLAP v2.
    KlapV1RejectToV2,
    /// Returns misleading HTTP text containing `"klap"` without valid handshake.
    KlapFalsePositiveText,
}

/// Login flow supported by the legacy HTTPS control server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyLoginMode {
    /// Older hashed login (`{"method":"login","params":{"hashed":true,...}}`) without `securePassthrough`.
    OldHashed,
    /// Modern `encrypt_type=3` login with `device_confirm` and `securePassthrough`.
    SecureEncryptType3 {
        /// Password digest algorithm (`Md5` or `Sha256`).
        hash: LegacyHashAlg,
    },
}

impl Default for LegacyLoginMode {
    fn default() -> Self {
        Self::SecureEncryptType3 {
            hash: LegacyHashAlg::Sha256,
        }
    }
}

/// `multipleRequest` anomaly mode for testing defensive batch handling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BatchAnomaly {
    /// Normal in-order responses matching the submitted requests.
    #[default]
    Normal,
    /// Reverses response order relative to requests.
    OutOfOrder,
    /// Drops the last subresponse from the batch.
    MissingResponse,
    /// Duplicates the first subresponse in the batch.
    DuplicateResponse,
    /// Emulates encrypted-hub malformed JSON for batched `getAudioConfig` requests.
    EncryptedHubMalformedAudioConfig,
}

/// Multipart boundary mode emitted on TCP 8800 responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MultipartBoundaryMode {
    /// Uses standard `boundary=--client-stream-boundary--` header and parts.
    #[default]
    Advertised,
    /// Uses legacy `--data-boundary--` parts even if header omits or differs.
    LegacyUnadvertised,
}

/// Device family represented by a [`DeviceProfile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    /// Wired fixed camera (e.g. C110/C120).
    DirectFixed,
    /// Wired PTZ camera (e.g. C220/C520WS).
    Ptz,
    /// Dual-lens camera exposing `stream1`/`2`/`6`/`7`.
    DualLens,
    /// H200-class hub managing multiple child cameras/doorbells.
    H200Hub,
    /// Battery/solar camera with H.265 encrypted media and sleep/wake state.
    Battery,
    /// Standalone doorbell (D235-class) with Opus audio and UDP 20005 ring pulse.
    Doorbell,
    /// KLAP-only chime (D100C-class) with no camera media streams.
    KlapChime,
}

/// Child device entry attached to an H200-class hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildDevice {
    /// Stable Tapo child `device_id`.
    pub device_id: String,
    /// Display alias / nickname.
    pub alias: String,
    /// Hardware model string.
    pub model: String,
    /// Device category (e.g. `"camera"`, `"doorbell"`).
    pub category: String,
    /// Firmware version.
    pub firmware: String,
    /// Video codec fixture served when streaming this child on port 8800.
    pub video_codec: VideoCodecFixture,
    /// Audio codec fixture served when streaming this child on port 8800.
    pub audio_codec: AudioCodecFixture,
    /// Whether this child starts asleep.
    pub sleeping: bool,
    /// Battery charge percentage (`0..=100`) if battery-powered.
    pub battery_percent: Option<u8>,
    /// Preserved child digital motion sensitivity.
    pub digital_sensitivity: String,
    /// Motion detection enabled state.
    pub motion_enabled: bool,
    /// Privacy / lens mask enabled state.
    pub privacy_enabled: bool,
}

/// Preset entry returned by `getPresetConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtzPreset {
    /// Preset numeric identifier.
    pub id: String,
    /// Human-readable preset label.
    pub name: String,
    /// Pan normalized coordinate.
    pub position_pan: String,
    /// Tilt normalized coordinate.
    pub position_tilt: String,
}

/// Synthetic SD/VOD recording entry served by `searchDateWithVideo` / `searchVideoOfDay`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdRecording {
    /// Recording start epoch seconds (device local time).
    pub start_time: i64,
    /// Recording end epoch seconds (device local time).
    pub end_time: i64,
    /// Recording event type (`1` = motion, `2` = continuous).
    pub alarm_type: u32,
}

/// Synthetic detection event record returned by `searchDetectionList`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectionRecord {
    /// Start UTC/local timestamp in epoch seconds.
    pub start_time: i64,
    /// End timestamp in epoch seconds.
    pub end_time: i64,
    /// Detection type (`"motion"`, `"person"`, `"vehicle"`, `"pet"`, `"ring"`, etc.).
    pub alarm_type: String,
    /// Optional child `device_id` for hub attribution.
    pub device_id: Option<String>,
}

/// Complete capability and protocol profile for [`crate::FakeTapo`].
#[derive(Clone, Debug)]
pub struct DeviceProfile {
    pub(crate) kind: DeviceKind,
    pub(crate) manufacturer: String,
    pub(crate) model: String,
    pub(crate) hardware_version: String,
    pub(crate) firmware: String,
    pub(crate) device_id: String,
    pub(crate) mac: String,
    pub(crate) alias: String,
    pub(crate) control_transport: ControlTransport,
    pub(crate) legacy_login: LegacyLoginMode,
    pub(crate) media_digest: MediaDigestAlg,
    pub(crate) media_opaque: Option<String>,
    pub(crate) boundary_mode: MultipartBoundaryMode,
    pub(crate) kex_omit_encrypt_type: bool,
    pub(crate) auth_401_keep_alive_cookie_body: bool,
    pub(crate) encrypt_video: bool,
    pub(crate) video_codec: VideoCodecFixture,
    pub(crate) audio_codec: AudioCodecFixture,
    pub(crate) rtsp_paths: Vec<String>,
    pub(crate) ptz: bool,
    pub(crate) continuous_ptz: bool,
    pub(crate) spotlight: bool,
    pub(crate) alarm: bool,
    pub(crate) speaker: bool,
    pub(crate) microphone: bool,
    pub(crate) battery_percent: Option<u8>,
    pub(crate) sleeping: bool,
    pub(crate) timezone_offset_secs: i32,
    pub(crate) presets: Vec<PtzPreset>,
    pub(crate) children: Vec<ChildDevice>,
    pub(crate) detections: Vec<DetectionRecord>,
    pub(crate) recordings: Vec<SdRecording>,
}

impl DeviceProfile {
    /// Direct wired fixed camera profile (C110/C120 class) with RTSP `stream1`/`stream2`.
    pub fn direct_fixed() -> Self {
        Self::base(
            DeviceKind::DirectFixed,
            "Tapo C120",
            "1.2.4 Build 250101",
            "80AF00000001",
        )
    }

    /// Wired PTZ camera profile (C220/C520WS class) with presets, spotlight, and alarm.
    pub fn ptz() -> Self {
        let mut profile = Self::base(
            DeviceKind::Ptz,
            "Tapo C520WS",
            "1.2.8 Build 250215",
            "80AF00000002",
        );
        profile.ptz = true;
        profile.spotlight = true;
        profile.alarm = true;
        profile.presets = vec![
            PtzPreset {
                id: "1".to_owned(),
                name: "Front Gate".to_owned(),
                position_pan: "0.0".to_owned(),
                position_tilt: "0.0".to_owned(),
            },
            PtzPreset {
                id: "2".to_owned(),
                name: "Driveway".to_owned(),
                position_pan: "0.5".to_owned(),
                position_tilt: "-0.2".to_owned(),
            },
        ];
        profile
    }

    /// Dual-lens camera profile exposing RTSP `stream1`/`2`/`6`/`7`.
    pub fn dual_lens() -> Self {
        let mut profile = Self::base(
            DeviceKind::DualLens,
            "Tapo C246D",
            "1.0.6 Build 250301",
            "80AF00000003",
        );
        profile.ptz = true;
        profile.rtsp_paths = vec![
            "stream1".to_owned(),
            "stream2".to_owned(),
            "stream6".to_owned(),
            "stream7".to_owned(),
        ];
        profile
    }

    /// H200-class hub managing multiple child cameras/doorbells.
    pub fn h200_hub() -> Self {
        let mut profile = Self::base(
            DeviceKind::H200Hub,
            "Tapo H200",
            "1.3.2 Build 250210",
            "80AF00000004",
        );
        profile.rtsp_paths.clear();
        profile.speaker = false;
        profile.microphone = false;
        profile.children = vec![
            ChildDevice {
                device_id: "CHILD_D230_0001".to_owned(),
                alias: "Front Doorbell".to_owned(),
                model: "Tapo D230".to_owned(),
                category: "doorbell".to_owned(),
                firmware: "1.1.9".to_owned(),
                video_codec: VideoCodecFixture::H264,
                audio_codec: AudioCodecFixture::Pcma8k,
                sleeping: false,
                battery_percent: Some(88),
                digital_sensitivity: "50".to_owned(),
                motion_enabled: true,
                privacy_enabled: false,
            },
            ChildDevice {
                device_id: "CHILD_C420_0002".to_owned(),
                alias: "Backyard Battery".to_owned(),
                model: "Tapo C420".to_owned(),
                category: "camera".to_owned(),
                firmware: "1.2.1".to_owned(),
                video_codec: VideoCodecFixture::H265,
                audio_codec: AudioCodecFixture::Pcmu16k,
                sleeping: false,
                battery_percent: Some(74),
                digital_sensitivity: "65".to_owned(),
                motion_enabled: true,
                privacy_enabled: false,
            },
        ];
        profile
    }

    /// Battery/solar camera (C410/C420 class) with encrypted H.265 port-8800 stream and no RTSP.
    pub fn battery() -> Self {
        let mut profile = Self::base(
            DeviceKind::Battery,
            "Tapo C420",
            "1.2.1 Build 250120",
            "80AF00000005",
        );
        profile.rtsp_paths.clear();
        profile.video_codec = VideoCodecFixture::H265;
        profile.encrypt_video = true;
        profile.battery_percent = Some(82);
        profile
    }

    /// Standalone doorbell (D235 class) with Opus audio and UDP 20005 ring broadcast support.
    pub fn doorbell() -> Self {
        let mut profile = Self::base(
            DeviceKind::Doorbell,
            "Tapo D235",
            "1.1.5 Build 250201",
            "80AF00000006",
        );
        profile.audio_codec = AudioCodecFixture::Opus;
        profile.battery_percent = Some(95);
        profile
    }

    /// KLAP-only chime (D100C class) with no camera media streams.
    pub fn klap_chime() -> Self {
        let mut profile = Self::base(
            DeviceKind::KlapChime,
            "Tapo D100C",
            "1.0.4 Build 250110",
            "80AF00000007",
        );
        profile.control_transport = ControlTransport::KlapV2;
        profile.rtsp_paths.clear();
        profile.video_codec = VideoCodecFixture::None;
        profile.audio_codec = AudioCodecFixture::None;
        profile.microphone = false;
        profile
    }

    fn base(kind: DeviceKind, model: &str, firmware: &str, device_id: &str) -> Self {
        Self {
            kind,
            manufacturer: "TP-Link".to_owned(),
            model: model.to_owned(),
            hardware_version: "1.0".to_owned(),
            firmware: firmware.to_owned(),
            device_id: device_id.to_owned(),
            mac: "AA-BB-CC-DD-EE-01".to_owned(),
            alias: model.to_owned(),
            control_transport: ControlTransport::LegacyHttps,
            legacy_login: LegacyLoginMode::default(),
            media_digest: MediaDigestAlg::Md5,
            media_opaque: Some("tapo-opaque-01".to_owned()),
            boundary_mode: MultipartBoundaryMode::Advertised,
            kex_omit_encrypt_type: false,
            auth_401_keep_alive_cookie_body: false,
            encrypt_video: false,
            video_codec: VideoCodecFixture::H264,
            audio_codec: AudioCodecFixture::Pcma8k,
            rtsp_paths: vec!["stream1".to_owned(), "stream2".to_owned()],
            ptz: false,
            continuous_ptz: false,
            spotlight: false,
            alarm: true,
            speaker: true,
            microphone: true,
            battery_percent: None,
            sleeping: false,
            timezone_offset_secs: -28_800,
            presets: Vec::new(),
            children: Vec::new(),
            detections: vec![DetectionRecord {
                start_time: 1_700_000_000,
                end_time: 1_700_000_015,
                alarm_type: "motion".to_owned(),
                device_id: None,
            }],
            recordings: vec![SdRecording {
                start_time: 1_700_000_000,
                end_time: 1_700_000_060,
                alarm_type: 1,
            }],
        }
    }

    /// Selects the control transport (`LegacyHttps`, `KlapV1`, `KlapV2`, etc.).
    pub const fn with_control_transport(mut self, transport: ControlTransport) -> Self {
        self.control_transport = transport;
        self
    }

    /// Selects the legacy HTTPS login flow (`OldHashed` or `SecureEncryptType3`).
    pub const fn with_legacy_login(mut self, mode: LegacyLoginMode) -> Self {
        self.legacy_login = mode;
        self
    }

    /// Selects the HTTP Digest algorithm used by port 8800.
    pub const fn with_media_digest(mut self, alg: MediaDigestAlg) -> Self {
        self.media_digest = alg;
        self
    }

    /// Sets or clears the `opaque` attribute in the port 8800 Digest challenge.
    pub fn with_media_opaque(mut self, opaque: Option<String>) -> Self {
        self.media_opaque = opaque;
        self
    }

    /// Sets the multipart boundary mode emitted by port 8800.
    pub const fn with_boundary_mode(mut self, mode: MultipartBoundaryMode) -> Self {
        self.boundary_mode = mode;
        self
    }

    /// Omits `encrypt_type` from the `200 Key-Exchange` header (reproducing go2rtc #2765/#1918).
    pub const fn with_kex_omit_encrypt_type(mut self, omit: bool) -> Self {
        self.kex_omit_encrypt_type = omit;
        self
    }

    /// Emits `Connection: keep-alive`, `Content-Length: 14`, and `Set-Cookie` on 401 challenges (reproducing #1174).
    pub const fn with_auth_401_keep_alive_cookie_body(mut self, enabled: bool) -> Self {
        self.auth_401_keep_alive_cookie_body = enabled;
        self
    }

    /// Configures whether port 8800 emits `X-If-Encrypt: 1` encrypted media parts.
    pub const fn with_encrypt_video(mut self, encrypt: bool) -> Self {
        self.encrypt_video = encrypt;
        self
    }

    /// Configures the synthetic video codec fixture emitted by port 8800.
    pub const fn with_video_codec(mut self, codec: VideoCodecFixture) -> Self {
        self.video_codec = codec;
        self
    }

    /// Configures the synthetic audio codec fixture emitted by port 8800.
    pub const fn with_audio_codec(mut self, codec: AudioCodecFixture) -> Self {
        self.audio_codec = codec;
        self
    }

    /// Configures whether the device starts in a sleeping state.
    pub const fn with_sleeping(mut self, sleeping: bool) -> Self {
        self.sleeping = sleeping;
        self
    }

    /// Sets the device timezone offset in seconds from UTC for `sdvod` / detection timestamps.
    pub const fn with_timezone_offset_secs(mut self, offset_secs: i32) -> Self {
        self.timezone_offset_secs = offset_secs;
        self
    }

    /// Returns the configured device kind.
    pub const fn kind(&self) -> DeviceKind {
        self.kind
    }

    /// Returns the configured model string.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the configured manufacturer string.
    pub fn manufacturer(&self) -> &str {
        &self.manufacturer
    }

    /// Returns the configured firmware string.
    pub fn firmware(&self) -> &str {
        &self.firmware
    }

    /// Returns the configured device ID / serial string.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Returns the configured RTSP stream paths (`stream1`, `stream2`, `stream6`, `stream7`).
    pub fn rtsp_paths(&self) -> &[String] {
        &self.rtsp_paths
    }

    /// Returns the configured H200 child devices.
    pub fn children(&self) -> &[ChildDevice] {
        &self.children
    }
}
