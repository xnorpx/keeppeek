//! Standalone HAP IP camera accessory database and characteristic JSON models.
//!
//! This module builds a deterministic-IID HAP accessory database for one
//! standalone IP camera at `aid = 1` with two concurrent
//! `CameraRTPStreamManagement` slots, optional `Microphone` and `MotionSensor`
//! services, and `CameraOperatingMode`. It also provides characteristic read
//! and write JSON models and a SHA-256 database fingerprint for `c#` tracking.

use crate::{http::Status, tlv8::Tlv8Writer};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::{error::Error as StdError, fmt};

const HAP_BASE_UUID_SUFFIX: &str = "-0000-1000-8000-0026BB765291";

/// Standard HAP service and characteristic short type identifiers.
pub mod hap_types {
    /// `AccessoryInformation` service (`3E`).
    pub const SERVICE_ACCESSORY_INFORMATION: u32 = 0x003E;
    /// `MotionSensor` service (`85`).
    pub const SERVICE_MOTION_SENSOR: u32 = 0x0085;
    /// `CameraRTPStreamManagement` service (`110`).
    pub const SERVICE_CAMERA_RTP_STREAM_MANAGEMENT: u32 = 0x0110;
    /// `Microphone` service (`112`).
    pub const SERVICE_MICROPHONE: u32 = 0x0112;
    /// `CameraOperatingMode` service (`21A`).
    pub const SERVICE_CAMERA_OPERATING_MODE: u32 = 0x021A;

    /// `Identify` characteristic (`14`).
    pub const CHAR_IDENTIFY: u32 = 0x0014;
    /// `Manufacturer` characteristic (`20`).
    pub const CHAR_MANUFACTURER: u32 = 0x0020;
    /// `Model` characteristic (`21`).
    pub const CHAR_MODEL: u32 = 0x0021;
    /// `MotionDetected` characteristic (`22`).
    pub const CHAR_MOTION_DETECTED: u32 = 0x0022;
    /// `Name` characteristic (`23`).
    pub const CHAR_NAME: u32 = 0x0023;
    /// `SerialNumber` characteristic (`30`).
    pub const CHAR_SERIAL_NUMBER: u32 = 0x0030;
    /// `FirmwareRevision` characteristic (`52`).
    pub const CHAR_FIRMWARE_REVISION: u32 = 0x0052;
    /// `Active` characteristic (`B0`).
    pub const CHAR_ACTIVE: u32 = 0x00B0;
    /// `SupportedVideoStreamConfiguration` characteristic (`114`).
    pub const CHAR_SUPPORTED_VIDEO_STREAM_CONFIGURATION: u32 = 0x0114;
    /// `SupportedAudioStreamConfiguration` characteristic (`115`).
    pub const CHAR_SUPPORTED_AUDIO_STREAM_CONFIGURATION: u32 = 0x0115;
    /// `SupportedRTPConfiguration` characteristic (`116`).
    pub const CHAR_SUPPORTED_RTP_CONFIGURATION: u32 = 0x0116;
    /// `SelectedRTPStreamConfiguration` characteristic (`117`).
    pub const CHAR_SELECTED_RTP_STREAM_CONFIGURATION: u32 = 0x0117;
    /// `SetupEndpoints` characteristic (`118`).
    pub const CHAR_SETUP_ENDPOINTS: u32 = 0x0118;
    /// `Mute` characteristic (`11A`).
    pub const CHAR_MUTE: u32 = 0x011A;
    /// `StreamingStatus` characteristic (`120`).
    pub const CHAR_STREAMING_STATUS: u32 = 0x0120;
    /// `HomeKitCameraActive` characteristic (`21B`).
    pub const CHAR_HOMEKIT_CAMERA_ACTIVE: u32 = 0x021B;
    /// `EventSnapshotsActive` characteristic (`223`).
    pub const CHAR_EVENT_SNAPSHOTS_ACTIVE: u32 = 0x0223;
    /// `PeriodicSnapshotsActive` characteristic (`225`).
    pub const CHAR_PERIODIC_SNAPSHOTS_ACTIVE: u32 = 0x0225;
}

/// Deterministic instance IDs (IIDs) for standalone IP camera accessories.
pub mod iids {
    /// Standalone camera accessory ID (`aid`).
    pub const CAMERA_AID: u64 = 1;

    /// `AccessoryInformation` service IID.
    pub const ACCESSORY_INFORMATION_SERVICE: u64 = 1;
    /// `Identify` characteristic IID.
    pub const IDENTIFY: u64 = 2;
    /// `Manufacturer` characteristic IID.
    pub const MANUFACTURER: u64 = 3;
    /// `Model` characteristic IID.
    pub const MODEL: u64 = 4;
    /// `Name` characteristic IID.
    pub const NAME: u64 = 5;
    /// `SerialNumber` characteristic IID.
    pub const SERIAL_NUMBER: u64 = 6;
    /// `FirmwareRevision` characteristic IID.
    pub const FIRMWARE_REVISION: u64 = 7;

    /// Stream slot 0 `CameraRTPStreamManagement` service IID.
    pub const SLOT0_SERVICE: u64 = 10;
    /// Stream slot 0 `SupportedVideoStreamConfiguration` IID.
    pub const SLOT0_SUPPORTED_VIDEO: u64 = 11;
    /// Stream slot 0 `SupportedAudioStreamConfiguration` IID.
    pub const SLOT0_SUPPORTED_AUDIO: u64 = 12;
    /// Stream slot 0 `SupportedRTPConfiguration` IID.
    pub const SLOT0_SUPPORTED_RTP: u64 = 13;
    /// Stream slot 0 `StreamingStatus` IID.
    pub const SLOT0_STREAMING_STATUS: u64 = 14;
    /// Stream slot 0 `SetupEndpoints` IID.
    pub const SLOT0_SETUP_ENDPOINTS: u64 = 15;
    /// Stream slot 0 `SelectedRTPStreamConfiguration` IID.
    pub const SLOT0_SELECTED_RTP: u64 = 16;
    /// Stream slot 0 `Active` IID.
    pub const SLOT0_ACTIVE: u64 = 17;

    /// Stream slot 1 `CameraRTPStreamManagement` service IID.
    pub const SLOT1_SERVICE: u64 = 20;
    /// Stream slot 1 `SupportedVideoStreamConfiguration` IID.
    pub const SLOT1_SUPPORTED_VIDEO: u64 = 21;
    /// Stream slot 1 `SupportedAudioStreamConfiguration` IID.
    pub const SLOT1_SUPPORTED_AUDIO: u64 = 22;
    /// Stream slot 1 `SupportedRTPConfiguration` IID.
    pub const SLOT1_SUPPORTED_RTP: u64 = 23;
    /// Stream slot 1 `StreamingStatus` IID.
    pub const SLOT1_STREAMING_STATUS: u64 = 24;
    /// Stream slot 1 `SetupEndpoints` IID.
    pub const SLOT1_SETUP_ENDPOINTS: u64 = 25;
    /// Stream slot 1 `SelectedRTPStreamConfiguration` IID.
    pub const SLOT1_SELECTED_RTP: u64 = 26;
    /// Stream slot 1 `Active` IID.
    pub const SLOT1_ACTIVE: u64 = 27;

    /// `Microphone` service IID.
    pub const MICROPHONE_SERVICE: u64 = 30;
    /// `Microphone` `Mute` characteristic IID.
    pub const MICROPHONE_MUTE: u64 = 31;

    /// `MotionSensor` service IID.
    pub const MOTION_SENSOR_SERVICE: u64 = 40;
    /// `MotionSensor` `MotionDetected` characteristic IID.
    pub const MOTION_DETECTED: u64 = 41;

    /// `CameraOperatingMode` service IID.
    pub const CAMERA_OPERATING_MODE_SERVICE: u64 = 50;
    /// `EventSnapshotsActive` characteristic IID.
    pub const EVENT_SNAPSHOTS_ACTIVE: u64 = 51;
    /// `HomeKitCameraActive` characteristic IID.
    pub const HOMEKIT_CAMERA_ACTIVE: u64 = 52;
    /// `PeriodicSnapshotsActive` characteristic IID.
    pub const PERIODIC_SNAPSHOTS_ACTIVE: u64 = 53;
}

/// HAP characteristic status codes defined by HAP R2 Table 6-12.
pub mod hap_status {
    /// Request succeeded.
    pub const SUCCESS: i32 = 0;
    /// Request denied due to insufficient privileges.
    pub const INSUFFICIENT_PRIVILEGES: i32 = -70401;
    /// Unable to communicate with requested service.
    pub const UNABLE_TO_COMMUNICATE: i32 = -70402;
    /// Resource is busy; retry later.
    pub const RESOURCE_BUSY: i32 = -70403;
    /// Cannot write to a read-only characteristic.
    pub const READ_ONLY: i32 = -70404;
    /// Cannot read from a write-only characteristic.
    pub const WRITE_ONLY: i32 = -70405;
    /// Notification is not supported for this characteristic.
    pub const NOTIFICATION_NOT_SUPPORTED: i32 = -70406;
    /// Out of resources to process request.
    pub const OUT_OF_RESOURCE: i32 = -70407;
    /// Operation timed out.
    pub const OPERATION_TIMED_OUT: i32 = -70408;
    /// Resource does not exist.
    pub const RESOURCE_DOES_NOT_EXIST: i32 = -70409;
    /// Accessory received an invalid value in a write request.
    pub const INVALID_VALUE: i32 = -70410;
    /// Insufficient authorization.
    pub const INSUFFICIENT_AUTHORIZATION: i32 = -70411;
}

/// Formats a short HAP service or characteristic type (including 4-hex-digit
/// values like `0x8033` or `0x8043`) as a canonical uppercase Apple HAP UUID.
pub fn format_hap_uuid(short_type: u32) -> String {
    format!("{short_type:08X}{HAP_BASE_UUID_SUFFIX}")
}

/// Formats a short HAP type in minimal uppercase hexadecimal form without
/// leading zeros (for example, `0x003E` -> `"3E"`, `0x8033` -> `"8033"`).
pub fn format_short_hap_type(short_type: u32) -> String {
    format!("{short_type:X}")
}

/// Parses either a short HAP hex string (`"3E"`, `"8033"`) or a full Apple HAP
/// base UUID (`"00008033-0000-1000-8000-0026BB765291"`) into its `u32` type ID.
pub fn parse_hap_type(uuid: &str) -> Option<u32> {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(prefix) = trimmed
        .strip_suffix(HAP_BASE_UUID_SUFFIX)
        .or_else(|| trimmed.strip_suffix("-0000-1000-8000-0026bb765291"))
    {
        if prefix.len() != 8 {
            return None;
        }
        return u32::from_str_radix(prefix, 16).ok();
    }
    if trimmed.len() <= 8 {
        return u32::from_str_radix(trimmed, 16).ok();
    }
    None
}

/// Common identity characteristics for a HAP accessory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessoryInformation {
    /// Human-readable accessory name.
    pub name: String,
    /// Manufacturer string.
    pub manufacturer: String,
    /// Model string.
    pub model: String,
    /// Stable serial number string.
    pub serial_number: String,
    /// Firmware revision string (`x.y.z`).
    pub firmware_revision: String,
}

/// One advertised H.264 resolution and frame rate entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoResolution {
    /// Frame width in pixels.
    pub width: u16,
    /// Frame height in pixels.
    pub height: u16,
    /// Maximum frame rate in frames per second.
    pub frame_rate: u8,
}

/// Default HomeKit camera video resolutions including 320x240@15 for Apple Watch.
pub const DEFAULT_VIDEO_RESOLUTIONS: [VideoResolution; 4] = [
    VideoResolution {
        width: 1920,
        height: 1080,
        frame_rate: 30,
    },
    VideoResolution {
        width: 1280,
        height: 720,
        frame_rate: 30,
    },
    VideoResolution {
        width: 640,
        height: 360,
        frame_rate: 30,
    },
    VideoResolution {
        width: 320,
        height: 240,
        frame_rate: 15,
    },
];

/// Configuration for one standalone KeepPeek HAP IP camera accessory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraAccessoryConfig {
    /// Identity characteristics for `AccessoryInformation`.
    pub information: AccessoryInformation,
    /// Advertised H.264 resolutions (uses [`DEFAULT_VIDEO_RESOLUTIONS`] if empty).
    pub resolutions: Vec<VideoResolution>,
    /// Whether Opus audio and the `Microphone` service are enabled.
    pub audio_enabled: bool,
    /// Whether the `MotionSensor` service is enabled.
    pub motion_enabled: bool,
}

/// Streaming status value advertised by `StreamingStatus` (`120`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamingStatus {
    /// Stream slot is available for a controller.
    Available = 0,
    /// Stream slot is currently active.
    InUse = 1,
    /// Stream slot is unavailable.
    Unavailable = 2,
}

/// Encodes a `StreamingStatus` characteristic TLV8 value.
pub fn encode_streaming_status(status: StreamingStatus) -> Vec<u8> {
    let mut out = Vec::with_capacity(3);
    Tlv8Writer::new(&mut out).push_u8(1, status as u8);
    out
}

/// Encodes a `StreamingStatus` characteristic as base64 for HAP JSON.
pub fn encode_streaming_status_base64(status: StreamingStatus) -> String {
    STANDARD.encode(encode_streaming_status(status))
}

/// Serialized standalone HAP IP camera accessory database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccessoryDatabase {
    accessories: Vec<Accessory>,
}

impl AccessoryDatabase {
    /// Builds one standalone IP camera accessory database at HAP `aid = 1`.
    ///
    /// Includes `AccessoryInformation`, two concurrent
    /// `CameraRTPStreamManagement` slots (IIDs `10..=17` and `20..=27`),
    /// optional `Microphone` (`30..=31`), optional `MotionSensor` (`40..=41`),
    /// and `CameraOperatingMode` (`50..=53`).
    ///
    /// # Errors
    ///
    /// Returns [`ModelError`] if any configured resolution has zero width,
    /// height, or frame rate, or if identity fields are empty.
    pub fn standalone_camera(config: &CameraAccessoryConfig) -> Result<Self, ModelError> {
        validate_camera_config(config)?;
        let resolutions = if config.resolutions.is_empty() {
            DEFAULT_VIDEO_RESOLUTIONS.as_slice()
        } else {
            config.resolutions.as_slice()
        };

        let mut services = vec![
            information_service(&config.information),
            camera_rtp_stream_service(iids::SLOT0_SERVICE, resolutions, config.audio_enabled),
            camera_rtp_stream_service(iids::SLOT1_SERVICE, resolutions, config.audio_enabled),
        ];
        if config.audio_enabled {
            services.push(microphone_service());
        }
        if config.motion_enabled {
            services.push(motion_sensor_service());
        }
        services.push(camera_operating_mode_service());

        Ok(Self {
            accessories: vec![Accessory {
                aid: iids::CAMERA_AID,
                services,
            }],
        })
    }

    /// Returns the number of accessories in the database.
    pub const fn len(&self) -> usize {
        self.accessories.len()
    }

    /// Returns whether the database contains no accessories.
    pub const fn is_empty(&self) -> bool {
        self.accessories.is_empty()
    }

    /// Encodes the `GET /accessories` JSON response body.
    ///
    /// # Errors
    ///
    /// Returns [`ModelError::Serialize`] if JSON serialization fails.
    pub fn to_json(&self) -> Result<Vec<u8>, ModelError> {
        serde_json::to_vec(self).map_err(|_| ModelError::Serialize)
    }

    /// Computes a deterministic lowercase hex SHA-256 fingerprint of the database.
    ///
    /// Callers compare this fingerprint across restarts to decide whether to
    /// increment the Bonjour `c#` configuration number.
    ///
    /// # Errors
    ///
    /// Returns [`ModelError::Serialize`] if canonical JSON serialization fails.
    pub fn fingerprint(&self) -> Result<String, ModelError> {
        let json = self.to_json()?;
        let digest = Sha256::digest(&json);
        let mut hex = String::with_capacity(64);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(hex)
    }
}

/// Parsed `GET /characteristics` query parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharacteristicsQuery {
    /// Requested `(aid, iid)` pairs.
    pub ids: Vec<(u64, u64)>,
    /// Include characteristic metadata (`meta=1`).
    pub meta: bool,
    /// Include characteristic permissions (`perms=1`).
    pub perms: bool,
    /// Include characteristic UUID type (`type=1`).
    pub include_type: bool,
    /// Include event notification status (`ev=1`).
    pub ev: bool,
}

/// Parses a HAP `GET /characteristics?id=1.11,1.14&...` request target.
///
/// # Errors
///
/// Returns [`ModelError::InvalidQuery`] if `id` is missing, empty, exceeds 64
/// entries, or contains malformed `aid.iid` pairs.
pub fn parse_characteristics_query(target: &str) -> Result<CharacteristicsQuery, ModelError> {
    const MAX_QUERY_IDS: usize = 64;
    let query = target.split_once('?').map_or("", |(_, q)| q);
    let mut ids = Vec::new();
    let mut meta = false;
    let mut perms = false;
    let mut include_type = false;
    let mut ev = false;

    for pair in query.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or(ModelError::InvalidQuery)?;
        match key {
            "id" => {
                for item in value.split(',').filter(|part| !part.is_empty()) {
                    if ids.len() >= MAX_QUERY_IDS {
                        return Err(ModelError::InvalidQuery);
                    }
                    let (aid_str, iid_str) =
                        item.split_once('.').ok_or(ModelError::InvalidQuery)?;
                    let aid = aid_str
                        .parse::<u64>()
                        .map_err(|_| ModelError::InvalidQuery)?;
                    let iid = iid_str
                        .parse::<u64>()
                        .map_err(|_| ModelError::InvalidQuery)?;
                    ids.push((aid, iid));
                }
            }
            "meta" => meta = value == "1",
            "perms" => perms = value == "1",
            "type" => include_type = value == "1",
            "ev" => ev = value == "1",
            _ => {}
        }
    }
    if ids.is_empty() {
        return Err(ModelError::InvalidQuery);
    }
    Ok(CharacteristicsQuery {
        ids,
        meta,
        perms,
        include_type,
        ev,
    })
}

/// Incoming `PUT /characteristics` JSON payload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CharacteristicWriteRequest {
    /// Characteristic updates requested by the controller.
    pub characteristics: Vec<CharacteristicWriteItem>,
}

/// One characteristic update inside `PUT /characteristics`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CharacteristicWriteItem {
    /// Target accessory ID.
    pub aid: u64,
    /// Target characteristic instance ID.
    pub iid: u64,
    /// Optional new value to write.
    pub value: Option<serde_json::Value>,
    /// Optional event notification subscription toggle.
    pub ev: Option<bool>,
    /// Optional write-response request flag (`r: true`).
    pub r: Option<bool>,
}

/// Outcome of processing one characteristic item in `PUT /characteristics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CharacteristicWriteResult {
    /// Target accessory ID.
    pub aid: u64,
    /// Target characteristic instance ID.
    pub iid: u64,
    /// HAP status code (`0` on success).
    pub status: i32,
    /// Optional write-response value when controller set `r: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
}

/// One characteristic item returned by `GET /characteristics` or `EVENT/1.0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CharacteristicReadItem {
    /// Target accessory ID.
    pub aid: u64,
    /// Target characteristic instance ID.
    pub iid: u64,
    /// Characteristic value when readable and successful.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    /// Optional HAP status code (included in `207 Multi-Status` responses).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
    /// Optional event subscription status (`ev=1` query).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ev: Option<bool>,
}

#[derive(Serialize)]
struct CharacteristicList<'a, T: Serialize> {
    characteristics: &'a [T],
}

/// Encodes a `PUT /characteristics` response, choosing `204 No Content` or
/// `207 Multi-Status` per HAP R2 sections 6.7.2.3 and 6.7.2.4.
///
/// Returns `(Status::NoContent, None)` when every write succeeded with
/// `status == 0` and no write-response value is present. Otherwise returns
/// `(Status::MultiStatus, Some(json_body))`.
///
/// # Errors
///
/// Returns [`ModelError::Serialize`] if JSON serialization fails.
pub fn encode_write_response(
    results: &[CharacteristicWriteResult],
) -> Result<(Status, Option<Vec<u8>>), ModelError> {
    let needs_body = results
        .iter()
        .any(|item| item.status != hap_status::SUCCESS || item.value.is_some());
    if !needs_body {
        return Ok((Status::NoContent, None));
    }
    let body = serde_json::to_vec(&CharacteristicList {
        characteristics: results,
    })
    .map_err(|_| ModelError::Serialize)?;
    Ok((Status::MultiStatus, Some(body)))
}

/// Encodes a `GET /characteristics` response, choosing `200 OK` or
/// `207 Multi-Status` when any item carries a non-zero HAP status.
///
/// # Errors
///
/// Returns [`ModelError::Serialize`] if JSON serialization fails.
pub fn encode_read_response(
    items: &[CharacteristicReadItem],
) -> Result<(Status, Vec<u8>), ModelError> {
    let has_error = items
        .iter()
        .any(|item| item.status.is_some_and(|code| code != hap_status::SUCCESS));
    let status = if has_error {
        Status::MultiStatus
    } else {
        Status::Ok
    };
    let body = serde_json::to_vec(&CharacteristicList {
        characteristics: items,
    })
    .map_err(|_| ModelError::Serialize)?;
    Ok((status, body))
}

/// Encodes one HAP characteristic change notification JSON body for `EVENT/1.0`.
///
/// # Errors
///
/// Returns [`ModelError::Serialize`] if JSON serialization fails.
pub fn encode_event_body(
    aid: u64,
    iid: u64,
    value: serde_json::Value,
) -> Result<Vec<u8>, ModelError> {
    let item = CharacteristicReadItem {
        aid,
        iid,
        value: Some(value),
        status: None,
        ev: None,
    };
    serde_json::to_vec(&CharacteristicList {
        characteristics: &[item],
    })
    .map_err(|_| ModelError::Serialize)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Accessory {
    aid: u64,
    services: Vec<Service>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Service {
    iid: u64,
    #[serde(rename = "type")]
    service_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    primary: Option<bool>,
    characteristics: Vec<Characteristic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Characteristic {
    iid: u64,
    #[serde(rename = "type")]
    characteristic_type: String,
    perms: Vec<Permission>,
    format: Format,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<CharacteristicValue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum Permission {
    #[serde(rename = "pr")]
    Read,
    #[serde(rename = "pw")]
    Write,
    #[serde(rename = "ev")]
    Events,
    #[serde(rename = "wr")]
    WriteResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Bool,
    Uint8,
    String,
    Tlv8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CharacteristicValue {
    Bool(bool),
    Uint8(u8),
    String(String),
    Bytes(Vec<u8>),
}

impl Serialize for CharacteristicValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Uint8(value) => serializer.serialize_u8(*value),
            Self::String(value) => serializer.serialize_str(value),
            Self::Bytes(value) => serializer.serialize_str(&STANDARD.encode(value)),
        }
    }
}

/// Accessory database validation, query parsing, or serialization failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelError {
    /// An identity string in `AccessoryInformation` was empty.
    EmptyIdentityField(&'static str),
    /// A configured video resolution had zero width, height, or frame rate.
    InvalidResolution,
    /// A `GET /characteristics` query string was malformed.
    InvalidQuery,
    /// JSON serialization failed.
    Serialize,
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyIdentityField(field) => write!(f, "accessory {field} must not be empty"),
            Self::InvalidResolution => {
                f.write_str("video resolution width, height, and frame rate must be non-zero")
            }
            Self::InvalidQuery => f.write_str("invalid HAP characteristics query string"),
            Self::Serialize => f.write_str("unable to serialize HAP JSON payload"),
        }
    }
}

impl StdError for ModelError {}

fn validate_camera_config(config: &CameraAccessoryConfig) -> Result<(), ModelError> {
    let info = &config.information;
    if info.name.trim().is_empty() {
        return Err(ModelError::EmptyIdentityField("name"));
    }
    if info.manufacturer.trim().is_empty() {
        return Err(ModelError::EmptyIdentityField("manufacturer"));
    }
    if info.model.trim().is_empty() {
        return Err(ModelError::EmptyIdentityField("model"));
    }
    if info.serial_number.trim().is_empty() {
        return Err(ModelError::EmptyIdentityField("serial_number"));
    }
    if info.firmware_revision.trim().is_empty() {
        return Err(ModelError::EmptyIdentityField("firmware_revision"));
    }
    for res in &config.resolutions {
        if res.width == 0 || res.height == 0 || res.frame_rate == 0 {
            return Err(ModelError::InvalidResolution);
        }
    }
    Ok(())
}

fn information_service(info: &AccessoryInformation) -> Service {
    Service {
        iid: iids::ACCESSORY_INFORMATION_SERVICE,
        service_type: format_short_hap_type(hap_types::SERVICE_ACCESSORY_INFORMATION),
        primary: None,
        characteristics: vec![
            characteristic(
                iids::IDENTIFY,
                hap_types::CHAR_IDENTIFY,
                vec![Permission::Write],
                Format::Bool,
                CharacteristicValue::Bool(false),
            ),
            readable_string(
                iids::MANUFACTURER,
                hap_types::CHAR_MANUFACTURER,
                &info.manufacturer,
            ),
            readable_string(iids::MODEL, hap_types::CHAR_MODEL, &info.model),
            readable_string(iids::NAME, hap_types::CHAR_NAME, &info.name),
            readable_string(
                iids::SERIAL_NUMBER,
                hap_types::CHAR_SERIAL_NUMBER,
                &info.serial_number,
            ),
            readable_string(
                iids::FIRMWARE_REVISION,
                hap_types::CHAR_FIRMWARE_REVISION,
                &info.firmware_revision,
            ),
        ],
    }
}

fn camera_rtp_stream_service(
    base_iid: u64,
    resolutions: &[VideoResolution],
    audio_enabled: bool,
) -> Service {
    let audio_config = if audio_enabled {
        encode_supported_audio_configuration()
    } else {
        Vec::new()
    };
    Service {
        iid: base_iid,
        service_type: format_short_hap_type(hap_types::SERVICE_CAMERA_RTP_STREAM_MANAGEMENT),
        primary: None,
        characteristics: vec![
            characteristic(
                base_iid + 1,
                hap_types::CHAR_SUPPORTED_VIDEO_STREAM_CONFIGURATION,
                vec![Permission::Read],
                Format::Tlv8,
                CharacteristicValue::Bytes(encode_supported_video_configuration(resolutions)),
            ),
            characteristic(
                base_iid + 2,
                hap_types::CHAR_SUPPORTED_AUDIO_STREAM_CONFIGURATION,
                vec![Permission::Read],
                Format::Tlv8,
                CharacteristicValue::Bytes(audio_config),
            ),
            characteristic(
                base_iid + 3,
                hap_types::CHAR_SUPPORTED_RTP_CONFIGURATION,
                vec![Permission::Read],
                Format::Tlv8,
                CharacteristicValue::Bytes(encode_supported_rtp_configuration()),
            ),
            characteristic(
                base_iid + 4,
                hap_types::CHAR_STREAMING_STATUS,
                vec![Permission::Read, Permission::Events],
                Format::Tlv8,
                CharacteristicValue::Bytes(encode_streaming_status(StreamingStatus::Available)),
            ),
            characteristic(
                base_iid + 5,
                hap_types::CHAR_SETUP_ENDPOINTS,
                vec![
                    Permission::Read,
                    Permission::Write,
                    Permission::WriteResponse,
                ],
                Format::Tlv8,
                CharacteristicValue::Bytes(Vec::new()),
            ),
            characteristic(
                base_iid + 6,
                hap_types::CHAR_SELECTED_RTP_STREAM_CONFIGURATION,
                vec![Permission::Read, Permission::Write],
                Format::Tlv8,
                CharacteristicValue::Bytes(Vec::new()),
            ),
            characteristic(
                base_iid + 7,
                hap_types::CHAR_ACTIVE,
                vec![Permission::Read, Permission::Write, Permission::Events],
                Format::Uint8,
                CharacteristicValue::Uint8(1),
            ),
        ],
    }
}

fn microphone_service() -> Service {
    Service {
        iid: iids::MICROPHONE_SERVICE,
        service_type: format_short_hap_type(hap_types::SERVICE_MICROPHONE),
        primary: None,
        characteristics: vec![characteristic(
            iids::MICROPHONE_MUTE,
            hap_types::CHAR_MUTE,
            vec![Permission::Read, Permission::Write, Permission::Events],
            Format::Bool,
            CharacteristicValue::Bool(false),
        )],
    }
}

fn motion_sensor_service() -> Service {
    Service {
        iid: iids::MOTION_SENSOR_SERVICE,
        service_type: format_short_hap_type(hap_types::SERVICE_MOTION_SENSOR),
        primary: None,
        characteristics: vec![characteristic(
            iids::MOTION_DETECTED,
            hap_types::CHAR_MOTION_DETECTED,
            vec![Permission::Read, Permission::Events],
            Format::Bool,
            CharacteristicValue::Bool(false),
        )],
    }
}

fn camera_operating_mode_service() -> Service {
    let perms = vec![Permission::Read, Permission::Write, Permission::Events];
    Service {
        iid: iids::CAMERA_OPERATING_MODE_SERVICE,
        service_type: format_short_hap_type(hap_types::SERVICE_CAMERA_OPERATING_MODE),
        primary: None,
        characteristics: vec![
            characteristic(
                iids::EVENT_SNAPSHOTS_ACTIVE,
                hap_types::CHAR_EVENT_SNAPSHOTS_ACTIVE,
                perms.clone(),
                Format::Bool,
                CharacteristicValue::Bool(true),
            ),
            characteristic(
                iids::HOMEKIT_CAMERA_ACTIVE,
                hap_types::CHAR_HOMEKIT_CAMERA_ACTIVE,
                perms.clone(),
                Format::Bool,
                CharacteristicValue::Bool(true),
            ),
            characteristic(
                iids::PERIODIC_SNAPSHOTS_ACTIVE,
                hap_types::CHAR_PERIODIC_SNAPSHOTS_ACTIVE,
                perms,
                Format::Bool,
                CharacteristicValue::Bool(true),
            ),
        ],
    }
}

fn encode_supported_video_configuration(resolutions: &[VideoResolution]) -> Vec<u8> {
    let mut parameters = Vec::new();
    let mut pw = Tlv8Writer::new(&mut parameters);
    for (index, profile) in [0_u8, 1, 2].into_iter().enumerate() {
        if index > 0 {
            pw.push_list_separator();
        }
        pw.push_u8(1, profile);
    }
    for (index, level) in [0_u8, 1, 2].into_iter().enumerate() {
        if index > 0 {
            pw.push_list_separator();
        }
        pw.push_u8(2, level);
    }
    pw.push_u8(3, 0); // Non-interleaved packetization mode.

    let mut codec = Vec::new();
    let mut cw = Tlv8Writer::new(&mut codec);
    cw.push_u8(1, 0); // H.264
    cw.push(2, &parameters);
    for (index, res) in resolutions.iter().enumerate() {
        if index > 0 {
            cw.push_list_separator();
        }
        let mut attrs = Vec::new();
        let mut aw = Tlv8Writer::new(&mut attrs);
        aw.push_u16(1, res.width);
        aw.push_u16(2, res.height);
        aw.push_u8(3, res.frame_rate);
        cw.push(3, &attrs);
    }

    let mut value = Vec::new();
    Tlv8Writer::new(&mut value).push(1, &codec);
    value
}

fn encode_supported_audio_configuration() -> Vec<u8> {
    let mut parameters = Vec::new();
    let mut pw = Tlv8Writer::new(&mut parameters);
    pw.push_u8(1, 1); // Mono
    pw.push_u8(2, 0); // Variable bitrate
    pw.push_list_separator();
    pw.push_u8(2, 1); // Constant bitrate
    pw.push_u8(3, 1); // 16 kHz
    pw.push_list_separator();
    pw.push_u8(3, 2); // 24 kHz

    let mut codec = Vec::new();
    let mut cw = Tlv8Writer::new(&mut codec);
    cw.push_u8(1, 3); // Opus only
    cw.push(2, &parameters);

    let mut value = Vec::new();
    let mut writer = Tlv8Writer::new(&mut value);
    writer.push(1, &codec);
    writer.push_bool(2, false); // Comfort noise disabled.
    value
}

fn encode_supported_rtp_configuration() -> Vec<u8> {
    let mut value = Vec::with_capacity(3);
    Tlv8Writer::new(&mut value).push_u8(2, 0); // AES_CM_128_HMAC_SHA1_80
    value
}

fn characteristic(
    iid: u64,
    characteristic_type: u32,
    perms: Vec<Permission>,
    format: Format,
    value: CharacteristicValue,
) -> Characteristic {
    let value = if perms.contains(&Permission::Read) {
        Some(value)
    } else {
        None
    };
    Characteristic {
        iid,
        characteristic_type: format_short_hap_type(characteristic_type),
        perms,
        format,
        value,
    }
}

fn readable_string(iid: u64, characteristic_type: u32, value: &str) -> Characteristic {
    characteristic(
        iid,
        characteristic_type,
        vec![Permission::Read],
        Format::String,
        CharacteristicValue::String(value.to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tlv8::Tlv8Map;

    fn sample_config(audio_enabled: bool, motion_enabled: bool) -> CameraAccessoryConfig {
        CameraAccessoryConfig {
            information: AccessoryInformation {
                name: "Front Door".to_owned(),
                manufacturer: "KeepPeek".to_owned(),
                model: "IP Camera".to_owned(),
                serial_number: "KP-0001".to_owned(),
                firmware_revision: "1.0.0".to_owned(),
            },
            resolutions: Vec::new(),
            audio_enabled,
            motion_enabled,
        }
    }

    #[test]
    fn builds_deterministic_iids_two_rtp_slots_and_no_timed_write() {
        let db = AccessoryDatabase::standalone_camera(&sample_config(true, true)).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&db.to_json().unwrap()).unwrap();
        let services = json["accessories"][0]["services"].as_array().unwrap();
        assert_eq!(services.len(), 6);

        let service_iids: Vec<u64> = services
            .iter()
            .map(|service| service["iid"].as_u64().unwrap())
            .collect();
        assert_eq!(service_iids, [1, 10, 20, 30, 40, 50]);

        // Verify no characteristic advertises "tw" and readable values match "pr".
        for service in services {
            assert!(service.get("primary").is_none());
            for ch in service["characteristics"].as_array().unwrap() {
                let perms = ch["perms"].as_array().unwrap();
                assert!(perms.iter().all(|perm| perm != "tw"));
                let readable = perms.iter().any(|perm| perm == "pr");
                assert_eq!(ch.get("value").is_some(), readable);
            }
        }

        // Verify SupportedVideoStreamConfiguration carries H.264 + 4 resolutions.
        let slot0_video_b64 = services[1]["characteristics"][0]["value"].as_str().unwrap();
        let video_tlv =
            Tlv8Map::parse_bounded(&STANDARD.decode(slot0_video_b64).unwrap(), 1024, 64).unwrap();
        let codec_tlv =
            Tlv8Map::parse_bounded(video_tlv.get_unique(1).unwrap().unwrap(), 1024, 64).unwrap();
        assert_eq!(codec_tlv.get_u8(1).unwrap(), Some(0));
        let attr_count = codec_tlv
            .items()
            .iter()
            .filter(|(tag, _)| *tag == 3)
            .count();
        assert_eq!(attr_count, 4);

        // Verify SupportedAudioStreamConfiguration advertises Opus (3) only.
        let slot0_audio_b64 = services[1]["characteristics"][1]["value"].as_str().unwrap();
        let audio_tlv =
            Tlv8Map::parse_bounded(&STANDARD.decode(slot0_audio_b64).unwrap(), 1024, 64).unwrap();
        let audio_codec =
            Tlv8Map::parse_bounded(audio_tlv.get_unique(1).unwrap().unwrap(), 1024, 64).unwrap();
        assert_eq!(audio_codec.get_u8(1).unwrap(), Some(3));
    }

    #[test]
    fn omits_optional_services_and_changes_fingerprint() {
        let full = AccessoryDatabase::standalone_camera(&sample_config(true, true)).unwrap();
        let minimal = AccessoryDatabase::standalone_camera(&sample_config(false, false)).unwrap();

        let full_fp = full.fingerprint().unwrap();
        let min_fp = minimal.fingerprint().unwrap();
        assert_eq!(full_fp.len(), 64);
        assert_ne!(full_fp, min_fp);

        let json: serde_json::Value = serde_json::from_slice(&minimal.to_json().unwrap()).unwrap();
        let services = json["accessories"][0]["services"].as_array().unwrap();
        assert_eq!(services.len(), 4);
        assert_eq!(services[1]["characteristics"][1]["value"], "");
    }

    #[test]
    fn handles_four_hex_digit_hap_types_without_collision() {
        assert_eq!(
            format_hap_uuid(0x8033),
            "00008033-0000-1000-8000-0026BB765291"
        );
        assert_eq!(format_short_hap_type(0x8043), "8043");
        assert_eq!(parse_hap_type("8033"), Some(0x8033));
        assert_eq!(
            parse_hap_type("00008043-0000-1000-8000-0026BB765291"),
            Some(0x8043)
        );
        assert_ne!(parse_hap_type("8033"), parse_hap_type("0033"));
        assert_eq!(parse_hap_type("not-hex"), None);
    }

    #[test]
    fn encodes_write_response_204_vs_207_and_parses_read_query() {
        let ok_only = [CharacteristicWriteResult {
            aid: 1,
            iid: 52,
            status: hap_status::SUCCESS,
            value: None,
        }];
        assert_eq!(
            encode_write_response(&ok_only).unwrap(),
            (Status::NoContent, None)
        );

        let with_wr = [CharacteristicWriteResult {
            aid: 1,
            iid: iids::SLOT0_SETUP_ENDPOINTS,
            status: hap_status::SUCCESS,
            value: Some(serde_json::json!("AQID")),
        }];
        let (status, body) = encode_write_response(&with_wr).unwrap();
        assert_eq!(status, Status::MultiStatus);
        assert!(body.is_some());

        let parsed =
            parse_characteristics_query("/characteristics?id=1.11,1.14&meta=1&ev=1").unwrap();
        assert_eq!(parsed.ids, vec![(1, 11), (1, 14)]);
        assert!(parsed.meta);
        assert!(parsed.ev);
        assert!(!parsed.perms);
    }
}
