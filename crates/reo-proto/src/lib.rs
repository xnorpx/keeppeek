pub mod alarm;
pub mod auth;
pub mod device;
pub mod encryption;
pub mod error;
pub mod framing;
pub mod header;
pub mod magic;
pub mod media;
pub mod network_cfg;
pub mod notification;
pub mod ptz;
pub mod recording;
pub mod session;
pub mod stream;
pub mod talk;
pub mod udp;
pub mod video_cfg;
pub mod xml;

pub use alarm::{AlarmCommand, AlertEvent};
pub use auth::{CameraIdentity, EncryptionMode, LoginParams, LoginResult, NonceInfo};
pub use device::{DeviceCommand, DeviceEvent};
pub use error::BcError;
pub use framing::{RawMessage, ReadBuffer};
pub use header::PacketHeader;
pub use media::{
    AudioCodec, AudioFrameRef, BcTimestamp, MediaFrame, MediaFrameIter, MediaMagic, StreamMetadata,
    VideoCodec, VideoFrameRef,
};
pub use network_cfg::{NetworkCommand, NetworkEvent};
pub use notification::{NotificationCommand, NotificationEvent};
pub use ptz::{PtzCommand, PtzEvent};
pub use recording::{RecordingCommand, RecordingEvent};
pub use session::{
    BcSession, BcSessionConfig, Command, Event, Input, Output, Role, SessionState, SessionStats,
};
pub use stream::{SnapshotRequest, StreamRequest, StreamStop, StreamSubscription, StreamType};
pub use talk::{
    ImaAdpcmEncoder, TalkAbility, TalkAudioProfile, TalkCommand, TalkConfig, TalkEvent,
};
pub use udp::{
    BcUdpConfig, BcUdpConnection, BcUdpDiscovery, BcUdpDiscoveryConfig, BcUdpDiscoveryOutput,
    BcUdpOutput, BcUdpPacket, BcUdpTransport, UdpAck, UdpData, UdpDiscovery,
};
pub use video_cfg::{CompressionSettings, VideoCommand, VideoEvent};

pub const TCP_RECV_BUF_SIZE: usize = 512 * 1024;

pub const TCP_SEND_BUF_SIZE: usize = 64 * 1024;

pub const MAX_XML_BODY: usize = 8 * 1024;

/// Initial caller-owned output buffer size in bytes for media events (256 KiB).
///
/// `BcSession::poll_output` returns `BufferTooSmall` without consuming an event,
/// so callers can grow this buffer when a larger frame arrives.
pub const DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE: usize = 256 * 1024;

/// Maximum encoded video frame size from a camera, in bytes (4 MiB).
///
/// Physical-camera recordings contain encoded frames up to 2,292,974 bytes.
/// This bound uses the next binary size step and prevents unbounded allocation
/// from a camera-declared frame length.
pub const MAX_MEDIA_FRAME: usize = 4 * 1024 * 1024;

/// Maximum JPEG snapshot size from a camera, in bytes (16 MiB).
///
/// High-resolution battery cameras can produce JPEG snapshots above 12 MiB.
/// This bound accepts those images and prevents a malformed reply from retaining
/// unbounded memory.
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

pub const USERNAME_CAP: usize = 32;

pub const PASSWORD_CAP: usize = 64;

pub const NONCE_CAP: usize = 64;

pub const MODEL_CAP: usize = 64;

pub const SERIAL_CAP: usize = 64;

pub const FIRMWARE_CAP: usize = 64;

/// Legacy and modern login share this ID and differ by class flags.
pub const COMMAND_LOGIN: u32 = 1;

pub const COMMAND_LOGOUT: u32 = 2;

/// Requests a video stream and carries binary video and audio data.
pub const COMMAND_STREAM: u32 = 3;

/// Shares `COMMAND_STREAM` ID for binary media frames.
pub const COMMAND_MEDIA_DATA: u32 = 3;

pub const COMMAND_PREVIEW_STOP: u32 = 4;

/// Opens a recording file for playback.
pub const COMMAND_FILE_OPEN: u32 = 5;

/// Reads recording file data and returns a binary payload.
pub const COMMAND_FILE_READ: u32 = 6;

/// Closes a recording playback file.
pub const COMMAND_FILE_CLOSE: u32 = 7;

pub const COMMAND_TALK_CAPABILITIES: u32 = 10;

pub const COMMAND_TALK_RESET: u32 = 11;

pub const COMMAND_PTZ: u32 = 18;

pub const COMMAND_PTZ_PRESET: u32 = 19;

pub const COMMAND_REBOOT: u32 = 23;

/// Writes video input settings such as brightness and contrast.
pub const COMMAND_VIDEO_INPUT_WRITE: u32 = 25;

pub const COMMAND_VIDEO_INPUT_READ: u32 = 26;

pub const COMMAND_START_MOTION_ALARM: u32 = 31;

pub const COMMAND_ALARM_EVENT_LIST: u32 = 33;

pub const COMMAND_EMAIL_READ: u32 = 42;

pub const COMMAND_EMAIL_WRITE: u32 = 43;

pub const COMMAND_OSD_READ: u32 = 44;

pub const COMMAND_OSD_WRITE: u32 = 45;

pub const COMMAND_MOTION_DETECT_READ: u32 = 46;

pub const COMMAND_MOTION_DETECT_WRITE: u32 = 47;

/// Reads privacy mask (shelter) settings.
pub const COMMAND_SHELTER_READ: u32 = 52;

/// Writes privacy mask (shelter) settings.
pub const COMMAND_SHELTER_WRITE: u32 = 53;

pub const COMMAND_RECORD_CFG_READ: u32 = 54;

pub const COMMAND_RECORD_CFG_WRITE: u32 = 55;

pub const COMMAND_COMPRESSION_READ: u32 = 56;

pub const COMMAND_COMPRESSION_WRITE: u32 = 57;

pub const COMMAND_ABILITY_SUPPORT: u32 = 58;

pub const COMMAND_ACCOUNT_DIRECTORY: u32 = 59;

/// Queries firmware upgrade file metadata.
pub const COMMAND_CONFIG_FILE_INFO: u32 = 67;

pub const COMMAND_IP_READ: u32 = 76;

pub const COMMAND_IP_WRITE: u32 = 77;

/// Advanced ISP video input settings.
pub const COMMAND_VIDEO_INPUT_ADVANCED: u32 = 78;

pub const COMMAND_FIRMWARE_DETAILS: u32 = 80;

pub const COMMAND_RECORD_SCHEDULE_READ: u32 = 81;

pub const COMMAND_RECORD_SCHEDULE_WRITE: u32 = 82;

/// Queries network link type (Ethernet or Wi-Fi).
pub const COMMAND_LINK_TYPE: u32 = 93;

/// TCP keepalive uses the link type command with an empty payload.
pub const COMMAND_PING: u32 = COMMAND_LINK_TYPE;

/// Queries general system settings (time, timezone, language).
pub const COMMAND_SYSTEM_SETTINGS: u32 = 104;

pub const COMMAND_HDD_INFO_LIST: u32 = 102;

/// Requests a JPEG snapshot.
pub const COMMAND_SNAP: u32 = 109;

pub const COMMAND_WIFI_SIGNAL: u32 = 115;

pub const COMMAND_WIFI_LIST: u32 = 116;

/// Registers a push notification token.
pub const COMMAND_PUSH_INFO: u32 = 124;

pub const COMMAND_VIDEO_INPUT_EXTRA: u32 = 132;

pub const COMMAND_RF_ALARM: u32 = 133;

pub const COMMAND_RECORD_COVER: u32 = 138;

pub const COMMAND_EMAIL_TEST: u32 = 141;

pub const COMMAND_STREAM_CATALOG: u32 = 146;

pub const COMMAND_CAPABILITY_DETAILS: u32 = 151;

pub const COMMAND_PTZ_PRESET_LIST: u32 = 190;

pub const COMMAND_SUPPORT: u32 = 199;

pub const COMMAND_TALK_CONFIG: u32 = 201;

pub const COMMAND_TALK: u32 = 202;

pub const COMMAND_RF_ALARM_CFG_WRITE: u32 = 204;

pub const COMMAND_LED_READ: u32 = 208;

pub const COMMAND_LED_WRITE: u32 = 209;

pub const COMMAND_PIR_READ: u32 = 212;

pub const COMMAND_PIR_WRITE: u32 = 213;

pub const COMMAND_EMAIL_TASK_WRITE: u32 = 216;

pub const COMMAND_EMAIL_TASK_READ: u32 = 217;

pub const COMMAND_PUSH_TASK_READ: u32 = 219;

pub const COMMAND_AUDIO_TASK_READ: u32 = 232;

/// Camera-initiated Baichuan UDP keepalive.
pub const COMMAND_UDP_KEEP_ALIVE: u32 = 234;

pub const COMMAND_BATTERY_LIST: u32 = 252;

pub const COMMAND_BATTERY_INFO: u32 = 253;

pub const COMMAND_CELLULAR_INFO: u32 = 255;

pub const COMMAND_AUDIO_PLAY_INFO: u32 = 264;

pub const COMMAND_CLOUD_BIND_INFO: u32 = 268;

pub const COMMAND_RECORDING_SEARCH: u32 = 272;

pub const COMMAND_RECORDING_SEARCH_MONTH: u32 = 273;

/// Queries the recording calendar day bitmask.
pub const COMMAND_RECORDING_CALENDAR: u32 = 274;

pub const COMMAND_CLOUD_LOGIN_KEY: u32 = 282;

pub const COMMAND_TIME_CFG: u32 = 287;

pub const COMMAND_FLOODLIGHT: u32 = 288;

pub const COMMAND_FLOODLIGHT_TASK_READ: u32 = 290;

pub const COMMAND_FLOODLIGHT_STATUS_LIST: u32 = 291;

pub const COMMAND_PTZ_ZOOM_FOCUS: u32 = 294;

pub const COMMAND_START_ZOOM_FOCUS: u32 = 295;

pub const COMMAND_AI_CFG_READ: u32 = 299;

pub const COMMAND_RECORD_THUMBNAIL: u32 = 298;

pub const COMMAND_AI_ALARM_READ: u32 = 342;

pub const COMMAND_AI_ALARM_WRITE: u32 = 343;

pub const COMMAND_PTZ_GUARD: u32 = 433;

pub const COMMAND_FLOODLIGHT_TASK_WRITE: u32 = 438;

pub const COMMAND_COVER_FILE_OPEN: u32 = 458;

pub const COMMAND_COVER_FILE_READ: u32 = 459;

pub const COMMAND_COVER_FILE_CLOSE: u32 = 460;

pub const COMMAND_COVER_THUMBNAIL: u32 = 461;

pub const COMMAND_COVER_THUMBNAIL_V2: u32 = 462;

pub const COMMAND_SIREN_CONTROL: u32 = 547;

/// Auto-tracking coordinate push event.
pub const COMMAND_COORDINATE_INFO: u32 = 723;

/// Reads Baichuan local webhook config (`<HaCfg>`).
pub const COMMAND_HA_CFG_READ: u32 = 806;

/// Writes Baichuan local webhook config (`<HaCfg>`).
pub const COMMAND_HA_CFG_WRITE: u32 = 807;
