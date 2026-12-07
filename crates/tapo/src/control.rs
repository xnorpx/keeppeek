//! Typed read-only probe requests and safe, bounded camera control mutations.

use serde_json::{Map, Value, json};

use crate::error::{Error, ErrorKind};
use crate::legacy::{BatchSubRequest, format_on_off};
use crate::model::{AlarmConfig, DetectorConfig, MotionConfig, NightVisionMode, WhiteLampConfig};

/// Builds a `getDeviceInfo` request for legacy HTTPS cameras.
#[must_use]
pub fn probe_device_info() -> BatchSubRequest {
    BatchSubRequest::new(
        "getDeviceInfo",
        Some(json!({ "device_info": { "name": ["basic_info"] } })),
    )
}

/// Builds a KLAP `get_device_info` request.
#[must_use]
pub fn probe_klap_device_info() -> Value {
    json!({ "method": "get_device_info" })
}

/// Builds a `getModuleSpec` probe request.
#[must_use]
pub fn probe_module_spec() -> Value {
    json!({ "method": "get", "function": { "name": ["module_spec"] } })
}

/// Builds a `getChildDeviceList` request starting at `start_index`.
#[must_use]
pub fn probe_child_devices(start_index: u32) -> BatchSubRequest {
    BatchSubRequest::new(
        "getChildDeviceList",
        Some(json!({ "childControl": { "start_index": start_index } })),
    )
}

/// Builds a `getChildDeviceComponentList` request starting at `start_index`.
#[must_use]
pub fn probe_child_components(start_index: u32) -> BatchSubRequest {
    BatchSubRequest::new(
        "getChildDeviceComponentList",
        Some(json!({ "childControl": { "start_index": start_index } })),
    )
}

/// Builds a `getAllChnInfo` request for dual-lens or multi-channel cameras.
#[must_use]
pub fn probe_channels() -> BatchSubRequest {
    BatchSubRequest::new(
        "getAllChnInfo",
        Some(json!({ "system": { "table": "chn_info" } })),
    )
}

/// Builds a `getDualCamCapability` request.
#[must_use]
pub fn probe_dual_cam_capability() -> BatchSubRequest {
    BatchSubRequest::new(
        "getDualCamCapability",
        Some(json!({ "image_capability": { "name": ["dualCam"] } })),
    )
}

/// Builds a `getVideoQualities` request.
#[must_use]
pub fn probe_video_qualities() -> BatchSubRequest {
    BatchSubRequest::new(
        "getVideoQualities",
        Some(json!({ "video": { "name": ["main"] } })),
    )
}

/// Builds a `getVideoCapability` request.
#[must_use]
pub fn probe_video_capability() -> BatchSubRequest {
    BatchSubRequest::new(
        "getVideoCapability",
        Some(json!({ "video_capability": { "name": ["main", "minor"] } })),
    )
}

/// Builds a `getAudioSpec` probe request.
#[must_use]
pub fn probe_audio_spec() -> Value {
    json!({
        "method": "get",
        "audio_capability": { "name": ["device_speaker", "device_microphone"] }
    })
}

/// Builds a `getAudioConfig` subrequest.
#[must_use]
pub fn probe_audio_config() -> BatchSubRequest {
    BatchSubRequest::new(
        "getAudioConfig",
        Some(json!({ "audio_config": { "name": ["speaker", "microphone", "record_audio"] } })),
    )
}

/// Builds a `getMotorCapability` probe request.
#[must_use]
pub fn probe_motor_capability() -> Value {
    json!({ "method": "get", "motor": { "name": ["capability"] } })
}

/// Builds a `getPresetConfig` subrequest.
#[must_use]
pub fn probe_presets() -> BatchSubRequest {
    BatchSubRequest::new(
        "getPresetConfig",
        Some(json!({ "preset": { "name": ["preset"] } })),
    )
}

/// Builds a `getLensMaskConfig` subrequest.
#[must_use]
pub fn probe_lens_mask() -> BatchSubRequest {
    BatchSubRequest::new(
        "getLensMaskConfig",
        Some(json!({ "lens_mask": { "name": ["lens_mask_info"] } })),
    )
}

/// Builds a `getNightVisionModeConfig` subrequest.
#[must_use]
pub fn probe_night_vision(chn_id: Option<u32>) -> BatchSubRequest {
    let mut image = Map::new();
    image.insert("name".to_owned(), json!(["switch"]));
    if let Some(id) = chn_id {
        image.insert("chn_id".to_owned(), json!([id]));
    }
    BatchSubRequest::new("getNightVisionModeConfig", Some(json!({ "image": image })))
}

/// Builds a `getWhitelampConfig` subrequest.
#[must_use]
pub fn probe_white_lamp(chn_id: Option<u32>) -> BatchSubRequest {
    let mut image = Map::new();
    image.insert("name".to_owned(), json!(["switch"]));
    if let Some(id) = chn_id {
        image.insert("chn_id".to_owned(), json!([id]));
    }
    BatchSubRequest::new("getWhitelampConfig", Some(json!({ "image": image })))
}

/// Builds a `getDetectionConfig` motion detection probe.
#[must_use]
pub fn probe_motion_detection(chn_id: Option<u32>) -> BatchSubRequest {
    let mut det = Map::new();
    det.insert("name".to_owned(), json!(["motion_det"]));
    if let Some(id) = chn_id {
        det.insert("chn_id".to_owned(), json!([id]));
    }
    BatchSubRequest::new(
        "getDetectionConfig",
        Some(json!({ "motion_detection": det })),
    )
}

/// Builds a `getLastAlarmInfo` subrequest.
#[must_use]
pub fn probe_alarm() -> BatchSubRequest {
    BatchSubRequest::new(
        "getLastAlarmInfo",
        Some(json!({ "msg_alarm": { "name": ["chn1_msg_alarm_info"] } })),
    )
}

/// Builds a `getBatteryStatus` subrequest.
#[must_use]
pub fn probe_battery_status() -> BatchSubRequest {
    BatchSubRequest::new(
        "getBatteryStatus",
        Some(json!({ "battery": { "name": "status" } })),
    )
}

/// Builds a `getSdCardStatus` subrequest.
#[must_use]
pub fn probe_sd_card_status() -> BatchSubRequest {
    BatchSubRequest::new(
        "getSdCardStatus",
        Some(json!({ "harddisk_manage": { "table": ["hd_info"] } })),
    )
}

/// Builds a `getClockStatus` subrequest.
#[must_use]
pub fn probe_clock_status() -> BatchSubRequest {
    BatchSubRequest::new(
        "getClockStatus",
        Some(json!({ "system": { "name": "clock_status" } })),
    )
}

/// Builds a `motor.movestep` request for an angle in `0..360` degrees.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `angle_deg >= 360`.
pub fn motor_move_step(angle_deg: u16) -> Result<Value, Error> {
    if angle_deg >= 360 {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(json!({
        "method": "do",
        "motor": { "movestep": { "direction": angle_deg.to_string() } }
    }))
}

/// Builds a `motor.stop` request to halt active motor movement.
#[must_use]
pub fn motor_stop() -> Value {
    json!({ "method": "do", "motor": { "stop": "null" } })
}

/// Builds a `cruiseStop` request inside a `multipleRequest`-compatible subrequest.
#[must_use]
pub fn cruise_stop() -> BatchSubRequest {
    BatchSubRequest::new(
        "cruiseStop",
        Some(json!({ "motor": { "cruise_stop": {} } })),
    )
}

/// Builds a `motorMoveToPreset` request for a non-empty preset ID.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `preset_id` is empty or exceeds 64 bytes.
pub fn goto_preset(preset_id: &str) -> Result<BatchSubRequest, Error> {
    if preset_id.is_empty() || preset_id.len() > 64 {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "motorMoveToPreset",
        Some(json!({ "preset": { "goto_preset": { "id": preset_id } } })),
    ))
}

/// Builds a read-modify-write `setDetectionConfig` request preserving unknown fields.
///
/// Preserves `digital_sensitivity` and other existing fields from `current` so hub children
/// do not reject partial motion updates.
#[must_use]
pub fn set_motion_detection(
    current: &MotionConfig,
    enabled: bool,
    chn_id: Option<u32>,
) -> BatchSubRequest {
    let mut fields = current.raw_fields.clone();
    fields.insert(
        "enabled".to_owned(),
        Value::String(format_on_off(enabled).to_owned()),
    );
    if let Some(id) = chn_id {
        let key = id.to_string();
        let params = json!({
            "motion_detection": {
                "chn_id": [id],
                "motion_det_chn": { key: fields }
            }
        });
        return BatchSubRequest::new("setDetectionConfig", Some(params));
    }
    BatchSubRequest::new(
        "setDetectionConfig",
        Some(json!({ "motion_detection": { "motion_det": fields } })),
    )
}

/// Builds a `setLensMaskConfig` request to enable or disable privacy mode.
#[must_use]
pub fn set_privacy_mode(enabled: bool) -> BatchSubRequest {
    BatchSubRequest::new(
        "setLensMaskConfig",
        Some(json!({ "lens_mask": { "lens_mask_info": { "enabled": format_on_off(enabled) } } })),
    )
}

/// Builds a read-modify-write `setWhitelampConfig` / force-state update preserving unknown fields.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `intensity_level` is outside `1..=100`.
pub fn set_white_lamp(
    current: &WhiteLampConfig,
    force_enabled: bool,
    intensity_level: Option<u8>,
    chn_id: Option<u32>,
) -> Result<BatchSubRequest, Error> {
    if let Some(level) = intensity_level
        && (level == 0 || level > 100)
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let mut fields = current.raw_fields.clone();
    fields.insert(
        "force_wtl_state".to_owned(),
        Value::String(format_on_off(force_enabled).to_owned()),
    );
    if let Some(level) = intensity_level {
        fields.insert(
            "wtl_intensity_level".to_owned(),
            Value::String(level.to_string()),
        );
    }
    if let Some(id) = chn_id {
        let key = id.to_string();
        return Ok(BatchSubRequest::new(
            "setWhitelampConfig",
            Some(json!({ "image": { "chn_id": [id], "switch_chn": { key: fields } } })),
        ));
    }
    Ok(BatchSubRequest::new(
        "setWhitelampConfig",
        Some(json!({ "image": { "switch": fields } })),
    ))
}

/// Builds a `setNightVisionModeConfig` request.
#[must_use]
pub fn set_night_vision_mode(mode: NightVisionMode, chn_id: Option<u32>) -> BatchSubRequest {
    let payload = json!({ "night_vision_mode": mode.as_wire() });
    if let Some(id) = chn_id {
        let key = id.to_string();
        return BatchSubRequest::new(
            "setNightVisionModeConfig",
            Some(json!({ "image": { "chn_id": [id], "switch_chn": { key: payload } } })),
        );
    }
    BatchSubRequest::new(
        "setNightVisionModeConfig",
        Some(json!({ "image": { "switch": payload } })),
    )
}

/// Builds a read-modify-write alarm toggle preserving `alarm_mode` and sibling fields.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `current.alarm_mode` is empty.
pub fn set_alarm_enabled(
    current: &AlarmConfig,
    enabled: bool,
    is_child: bool,
) -> Result<Value, Error> {
    if current.alarm_mode.is_empty() {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let mut fields = current.raw_fields.clone();
    fields.insert(
        "enabled".to_owned(),
        Value::String(format_on_off(enabled).to_owned()),
    );
    fields.insert("alarm_mode".to_owned(), json!(current.alarm_mode));
    if is_child {
        return Ok(json!({
            "method": "setAlarmConfig",
            "params": { "msg_alarm": fields }
        }));
    }
    Ok(json!({
        "method": "set",
        "msg_alarm": { "chn1_msg_alarm_info": fields }
    }))
}

/// Builds a `setSpeakerVolume` request bounded to `0..=100`.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `volume > 100`.
pub fn set_speaker_volume(volume: u8) -> Result<BatchSubRequest, Error> {
    if volume > 100 {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "setSpeakerVolume",
        Some(json!({ "audio_config": { "speaker": { "volume": volume } } })),
    ))
}

/// Supported Tapo AI / smart detector modules for uniform read-modify-write control.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum AiDetectorKind {
    /// Person / human detection (`getPersonDetectionConfig`).
    People,
    /// Vehicle detection (`getVehicleDetectionConfig`).
    Vehicle,
    /// Pet / animal detection (`getPetDetectionConfig`).
    Pet,
    /// Package detection (`getPackageDetectionConfig`).
    Package,
    /// Line-crossing detection (`getLinecrossingDetectionConfig`).
    LineCrossing,
    /// Camera tamper / occlusion detection (`getTamperDetectionConfig`).
    Tamper,
    /// Baby-cry / audio detection (`getBCDConfig`).
    BabyCry,
}

impl AiDetectorKind {
    /// All supported AI / smart detector kinds in stable display order.
    pub const ALL: [Self; 7] = [
        Self::People,
        Self::Vehicle,
        Self::Pet,
        Self::Package,
        Self::LineCrossing,
        Self::Tamper,
        Self::BabyCry,
    ];

    /// Stable KeepPeek JSON key for this detector.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Vehicle => "vehicle",
            Self::Pet => "pet",
            Self::Package => "package",
            Self::LineCrossing => "line_crossing",
            Self::Tamper => "tamper",
            Self::BabyCry => "baby_cry",
        }
    }

    const fn wire_spec(
        self,
    ) -> (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    ) {
        match self {
            Self::People => (
                "getPersonDetectionConfig",
                "setPersonDetectionConfig",
                "people_detection",
                "detection",
                "detection_chn",
            ),
            Self::Vehicle => (
                "getVehicleDetectionConfig",
                "setVehicleDetectionConfig",
                "vehicle_detection",
                "detection",
                "detection_chn",
            ),
            Self::Pet => (
                "getPetDetectionConfig",
                "setPetDetectionConfig",
                "pet_detection",
                "detection",
                "detection_chn",
            ),
            Self::Package => (
                "getPackageDetectionConfig",
                "setPackageDetectionConfig",
                "package_detection",
                "detection",
                "detection_chn",
            ),
            Self::LineCrossing => (
                "getLinecrossingDetectionConfig",
                "setLinecrossingDetectionConfig",
                "linecrossing_detection",
                "detection",
                "detection_chn",
            ),
            Self::Tamper => (
                "getTamperDetectionConfig",
                "setTamperDetectionConfig",
                "tamper_detection",
                "tamper_det",
                "tamper_det_chn",
            ),
            Self::BabyCry => (
                "getBCDConfig",
                "setBCDConfig",
                "sound_detection",
                "bcd",
                "bcd_chn",
            ),
        }
    }

    /// Parses a `DetectorConfig` from a Tapo response JSON for this detector kind.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the detector block is invalid.
    pub fn parse_response(
        self,
        value: &Value,
        chn_id: Option<u32>,
    ) -> Result<DetectorConfig, Error> {
        let (_, _, section, item_key, chn_key) = self.wire_spec();
        DetectorConfig::from_section(value, section, item_key, chn_key, chn_id)
    }
}

/// Builds a Tapo AI/smart detector probe subrequest.
#[must_use]
pub fn probe_ai_detector(kind: AiDetectorKind, chn_id: Option<u32>) -> BatchSubRequest {
    let (get_method, _, section, item_key, _) = kind.wire_spec();
    let mut body = Map::new();
    body.insert("name".to_owned(), json!([item_key]));
    if let Some(id) = chn_id {
        body.insert("chn_id".to_owned(), json!([id]));
    }
    BatchSubRequest::new(
        get_method,
        Some(Value::Object(Map::from_iter([(
            section.to_owned(),
            Value::Object(body),
        )]))),
    )
}

/// Builds a read-modify-write Tapo AI/smart detector update preserving unknown fields.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `sensitivity` is empty, >32 bytes, or control chars.
pub fn set_ai_detector(
    kind: AiDetectorKind,
    current: &DetectorConfig,
    enabled: bool,
    sensitivity: Option<&str>,
    chn_id: Option<u32>,
) -> Result<BatchSubRequest, Error> {
    let (_, set_method, section, item_key, chn_key) = kind.wire_spec();
    let mut fields = current.raw_fields.clone();
    fields.insert(
        "enabled".to_owned(),
        Value::String(format_on_off(enabled).to_owned()),
    );
    if let Some(sens) = sensitivity {
        let trimmed = sens.trim();
        if trimmed.is_empty() || trimmed.len() > 32 || trimmed.chars().any(char::is_control) {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        fields.insert("sensitivity".to_owned(), Value::String(trimmed.to_owned()));
    }
    let payload = chn_id.map_or_else(
        || json!({ section: { item_key: fields } }),
        |id| {
            let key = id.to_string();
            json!({ section: { "chn_id": [id], chn_key: { key: fields } } })
        },
    );
    Ok(BatchSubRequest::new(set_method, Some(payload)))
}

/// Builds a `setMicrophoneVolume` request bounded to `0..=100`.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `volume > 100`.
pub fn set_microphone_volume(volume: u8) -> Result<BatchSubRequest, Error> {
    if volume > 100 {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "setMicrophoneVolume",
        Some(json!({ "audio_config": { "microphone": { "volume": volume } } })),
    ))
}
