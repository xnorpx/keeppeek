//! Typed domain models parsed from Tapo control, capability, event, and storage payloads.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Error, ErrorKind};
use crate::legacy::{extract_channel_map, parse_i64_flexible, parse_on_off};
use crate::{CHILDREN_MAX, PROFILES_MAX};

/// Normalized device identity and firmware metadata from `getDeviceInfo` or `get_device_info`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Device manufacturer (`"TP-Link"` when present).
    pub manufacturer: Option<String>,
    /// Hardware model string (for example `"C200"` or `"D235"`).
    pub model: Option<String>,
    /// Tapo device type identifier (for example `"SMART.IPCAMERA"` or `"SMART.TAPOHUB"`).
    pub device_type: Option<String>,
    /// User-configured camera alias.
    pub alias: Option<String>,
    /// Firmware software version string.
    pub firmware_version: Option<String>,
    /// Hardware revision string.
    pub hardware_version: Option<String>,
    /// Unique device identifier.
    pub device_id: Option<String>,
    /// Hardware identifier.
    pub hw_id: Option<String>,
    /// OEM identifier.
    pub oem_id: Option<String>,
    /// Device MAC address (colon or dash separated as reported).
    pub mac: Option<String>,
    /// Local IP address if reported in basic info.
    pub ip: Option<String>,
    /// Wireless RSSI in dBm if reported.
    pub rssi: Option<i64>,
    /// Regulatory region code if reported.
    pub region: Option<String>,
    /// Whether the device reports dual-lens / multi-channel capability.
    pub lens_mask_supported: Option<bool>,
}

impl DeviceInfo {
    /// Parses `getDeviceInfo` (nested `device_info.basic_info`) or KLAP `get_device_info`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the payload is not a JSON object.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let root = value
            .pointer("/device_info/basic_info")
            .or_else(|| value.get("basic_info"))
            .unwrap_or(value);
        let obj = root
            .as_object()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Ok(Self {
            manufacturer: str_field(obj, &["manufacturer", "device_manufacturer"])
                .or_else(|| Some("TP-Link".to_owned())),
            model: str_field(obj, &["device_model", "model"]),
            device_type: str_field(obj, &["device_type", "type"]),
            alias: str_field(obj, &["device_alias", "nickname", "alias"]),
            firmware_version: str_field(obj, &["sw_version", "fw_ver", "firmware_version"]),
            hardware_version: str_field(obj, &["hw_version", "hw_ver", "hardware_version"]),
            device_id: str_field(obj, &["dev_id", "device_id"]),
            hw_id: str_field(obj, &["hw_id"]),
            oem_id: str_field(obj, &["oem_id"]),
            mac: str_field(obj, &["mac"]),
            ip: str_field(obj, &["ip"]),
            rssi: obj.get("rssi").and_then(parse_i64_flexible),
            region: str_field(obj, &["region", "specs"]),
            lens_mask_supported: obj.get("lens_mask").and_then(parse_on_off),
        })
    }
}

/// Supported module list returned by `getModuleSpec`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModuleSpec {
    /// Raw module names mapped to capability strings or versions.
    pub modules: BTreeMap<String, Value>,
}

impl ModuleSpec {
    /// Parses `function.module_spec` from `getModuleSpec`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] when the payload lacks a JSON object.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let root = value.pointer("/function/module_spec").unwrap_or(value);
        let obj = root
            .as_object()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let mut modules = BTreeMap::new();
        for (key, val) in obj {
            modules.insert(key.clone(), val.clone());
        }
        Ok(Self { modules })
    }
}

/// Component capability flag reported by `getChildDeviceComponentList`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChildComponent {
    /// Component name (for example `"ptz"`, `"lens_mask"`, `"floodlight"`).
    pub id: String,
    /// Optional component version reported by the hub.
    pub version: Option<i64>,
}

/// Hub child device entry from `getChildDeviceList` (capped at [`CHILDREN_MAX`]).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChildDevice {
    /// Stable hub-assigned child device ID (`device_id`).
    pub device_id: String,
    /// User-assigned child alias or nickname.
    pub alias: Option<String>,
    /// Child hardware model.
    pub model: Option<String>,
    /// Child device type or category.
    pub device_type: Option<String>,
    /// Child firmware version.
    pub firmware_version: Option<String>,
    /// Child hardware version.
    pub hardware_version: Option<String>,
    /// Child MAC address if reported.
    pub mac: Option<String>,
    /// Online status string (`"online"` / `"offline"`).
    pub status: Option<String>,
    /// Battery percentage when reported (`0..=100`).
    pub battery_percent: Option<u8>,
    /// Parsed child components when merged from `getChildDeviceComponentList`.
    pub components: Vec<ChildComponent>,
}

impl ChildDevice {
    /// Parses `child_device_list` from `getChildDeviceList` up to [`CHILDREN_MAX`].
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] if more than [`CHILDREN_MAX`] children exist,
    /// or [`ErrorKind::MalformedResponse`] if an item lacks a valid `device_id`.
    pub fn list_from_json(value: &Value) -> Result<Vec<Self>, Error> {
        let list = value
            .pointer("/child_device_list")
            .or_else(|| value.pointer("/childControl/child_device_list"))
            .or_else(|| value.as_array().map(|_| value))
            .and_then(Value::as_array)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if list.len() > CHILDREN_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            out.push(Self::from_item(item)?);
        }
        Ok(out)
    }

    fn from_item(item: &Value) -> Result<Self, Error> {
        let obj = item
            .as_object()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let device_id = str_field(obj, &["device_id"])
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let battery_percent = obj
            .get("battery_percentage")
            .or_else(|| obj.get("battery_percent"))
            .and_then(parse_i64_flexible)
            .and_then(|pct| u8::try_from(pct).ok())
            .filter(|&pct| pct <= 100);
        Ok(Self {
            device_id,
            alias: str_field(obj, &["alias", "nickname", "device_alias"]),
            model: str_field(obj, &["model", "device_model"]),
            device_type: str_field(obj, &["category", "device_type"]),
            firmware_version: str_field(obj, &["fw_ver", "sw_version"]),
            hardware_version: str_field(obj, &["hw_ver", "hw_version"]),
            mac: str_field(obj, &["mac"]),
            status: str_field(obj, &["status"]),
            battery_percent,
            components: Vec::new(),
        })
    }
}

/// Parses `getChildDeviceComponentList` keyed by `device_id`.
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] if entries exceed [`CHILDREN_MAX`].
pub fn parse_child_components(
    value: &Value,
) -> Result<BTreeMap<String, Vec<ChildComponent>>, Error> {
    let list = value
        .pointer("/child_component_list")
        .or_else(|| value.pointer("/childControl/child_component_list"))
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if list.len() > CHILDREN_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let mut map = BTreeMap::new();
    for item in list {
        let Some(id) = item.get("device_id").and_then(Value::as_str) else {
            continue;
        };
        let components = item
            .get("component_list")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(PROFILES_MAX)
                    .filter_map(|comp| {
                        let name = comp.get("id").and_then(Value::as_str)?.to_owned();
                        let version = comp.get("ver_code").and_then(parse_i64_flexible);
                        Some(ChildComponent { id: name, version })
                    })
                    .collect()
            })
            .unwrap_or_default();
        map.insert(id.to_owned(), components);
    }
    Ok(map)
}

/// Physical lens / channel descriptor from `getAllChnInfo`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChannelInfo {
    /// Numeric channel identifier (for example `1` or `2`).
    pub channel_id: u32,
    /// Optional channel alias or lens name.
    pub alias: Option<String>,
    /// Optional lens status (`"online"` etc.).
    pub status: Option<String>,
}

impl ChannelInfo {
    /// Parses `system.chn_info` from `getAllChnInfo` up to [`PROFILES_MAX`].
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] if channel count exceeds [`PROFILES_MAX`].
    pub fn list_from_json(value: &Value) -> Result<Vec<Self>, Error> {
        let list = value
            .pointer("/system/chn_info")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if list.len() > PROFILES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let mut out = Vec::new();
        for item in list {
            let channel_id = item
                .get("chn_id")
                .or_else(|| item.get("channel_id"))
                .and_then(parse_i64_flexible)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
            out.push(Self {
                channel_id,
                alias: item
                    .get("chn_name")
                    .or_else(|| item.get("alias"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                status: item
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
        }
        Ok(out)
    }
}

/// Dual-camera capability summary from `getDualCamCapability`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DualCamCapability {
    /// Whether the device reports dual-cam support.
    pub supported: bool,
    /// Raw capability fields reported by the camera.
    pub raw: BTreeMap<String, Value>,
}

/// Video stream quality profile parsed from `getVideoQualities`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VideoQuality {
    /// Stream profile name (for example `"main"` or `"minor"`).
    pub stream: String,
    /// Video codec string (`"H.264"`, `"H.265"`, etc.).
    pub codec: Option<String>,
    /// Resolution string (for example `"1920*1080"` or `"2560*1440"`).
    pub resolution: Option<String>,
    /// Video width in pixels when parsed.
    pub width: Option<u32>,
    /// Video height in pixels when parsed.
    pub height: Option<u32>,
    /// Frame rate in fps when reported.
    pub fps: Option<u32>,
    /// Bitrate in kbps when reported.
    pub bitrate_kbps: Option<u32>,
}

impl VideoQuality {
    /// Parses `video.main` / `video.minor` entries from `getVideoQualities`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `video` is absent.
    pub fn list_from_json(value: &Value) -> Result<Vec<Self>, Error> {
        let video = value
            .get("video")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let mut out = Vec::new();
        for (stream, entry) in video {
            if out.len() >= PROFILES_MAX {
                return Err(Error::new(ErrorKind::LimitExceeded));
            }
            let Some(obj) = entry.as_object() else {
                continue;
            };
            let resolution = str_field(obj, &["resolution"]);
            let (width, height) = resolution
                .as_deref()
                .and_then(parse_dimensions)
                .map_or((None, None), |(w, h)| (Some(w), Some(h)));
            out.push(Self {
                stream: stream.clone(),
                codec: str_field(obj, &["encode_type", "codec"]),
                resolution,
                width,
                height,
                fps: obj
                    .get("frame_rate")
                    .and_then(parse_i64_flexible)
                    .and_then(|v| u32::try_from(v).ok()),
                bitrate_kbps: obj
                    .get("bitrate")
                    .and_then(parse_i64_flexible)
                    .and_then(|v| u32::try_from(v).ok()),
            });
        }
        Ok(out)
    }
}

/// Supported video capability options parsed from `getVideoCapability`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VideoCapability {
    /// Supported video codec names per stream.
    pub encode_types: Vec<String>,
    /// Supported resolution strings.
    pub resolutions: Vec<String>,
    /// Supported frame rates in fps.
    pub frame_rates: Vec<u32>,
}

impl VideoCapability {
    /// Parses `video_capability` fields from `getVideoCapability`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `video_capability` is absent.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let cap = value
            .get("video_capability")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let main = cap.get("main").and_then(Value::as_object).unwrap_or(cap);
        let encode_types = string_list(main.get("encode_types"));
        let resolutions = string_list(main.get("resolutions"));
        let frame_rates = main
            .get("frame_rates")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(PROFILES_MAX)
                    .filter_map(parse_i64_flexible)
                    .filter_map(|v| u32::try_from(v).ok())
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            encode_types,
            resolutions,
            frame_rates,
        })
    }
}

/// Hardware audio capability spec returned by `getAudioSpec`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AudioSpec {
    /// Supported speaker codecs (for example `["PCMA"]`).
    pub speaker_codecs: Vec<String>,
    /// Supported speaker sample rates in Hz.
    pub speaker_sample_rates_hz: Vec<u32>,
    /// Supported microphone codecs.
    pub mic_codecs: Vec<String>,
    /// Supported microphone sample rates in Hz.
    pub mic_sample_rates_hz: Vec<u32>,
}

impl AudioSpec {
    /// Parses `audio_capability` from `getAudioSpec`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `audio_capability` is missing.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let cap = value
            .get("audio_capability")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let speaker = cap.get("device_speaker").and_then(Value::as_object);
        let mic = cap.get("device_microphone").and_then(Value::as_object);
        Ok(Self {
            speaker_codecs: speaker
                .map(|o| string_list(o.get("encode_type")))
                .unwrap_or_default(),
            speaker_sample_rates_hz: speaker.map(parse_sample_rates_hz).unwrap_or_default(),
            mic_codecs: mic
                .map(|o| string_list(o.get("encode_type")))
                .unwrap_or_default(),
            mic_sample_rates_hz: mic.map(parse_sample_rates_hz).unwrap_or_default(),
        })
    }
}

/// Microphone or speaker runtime configuration from `getAudioConfig`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AudioEndpointConfig {
    /// Configured codec name (`"alaw"`, `"ulaw"`, `"opus"`, etc.).
    pub encode_type: Option<String>,
    /// Configured sample rate in Hz (converted from kHz when reported as kHz).
    pub sample_rate_hz: Option<u32>,
    /// Configured volume (`0..=100`).
    pub volume: Option<u8>,
    /// Mute state when reported.
    pub mute: Option<bool>,
}

/// Combined audio configuration returned by `getAudioConfig`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AudioConfig {
    /// Microphone configuration.
    pub microphone: Option<AudioEndpointConfig>,
    /// Speaker configuration.
    pub speaker: Option<AudioEndpointConfig>,
    /// Whether audio recording is enabled.
    pub record_audio_enabled: Option<bool>,
}

impl AudioConfig {
    /// Parses `audio_config` from `getAudioConfig`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `audio_config` is absent.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let cfg = value
            .get("audio_config")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Ok(Self {
            microphone: cfg.get("microphone").and_then(parse_audio_endpoint),
            speaker: cfg.get("speaker").and_then(parse_audio_endpoint),
            record_audio_enabled: cfg
                .get("record_audio")
                .and_then(|v| v.get("enabled"))
                .and_then(parse_on_off),
        })
    }
}

/// Pan/tilt motor capability parsed from `getMotorCapability`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MotorCapability {
    /// Pan degrees range `(min, max)` if reported.
    pub pan_range: Option<(i32, i32)>,
    /// Tilt degrees range `(min, max)` if reported.
    pub tilt_range: Option<(i32, i32)>,
    /// True when the device supports discrete `movestep` commands.
    pub step_supported: bool,
    /// True when the device supports continuous movement (never assumed true).
    pub continuous_supported: bool,
}

impl MotorCapability {
    /// Parses `motor.capability` from `getMotorCapability`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `motor` is absent.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let cap = value
            .pointer("/motor/capability")
            .or_else(|| value.get("motor"))
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let pan_range = parse_range_pair(cap.get("pan_range"));
        let tilt_range = parse_range_pair(cap.get("tilt_range"));
        let step_supported = cap
            .get("movestep")
            .and_then(parse_on_off)
            .unwrap_or_else(|| pan_range.is_some() || tilt_range.is_some());
        let continuous_supported = cap
            .get("continuous_move")
            .and_then(parse_on_off)
            .unwrap_or(false);
        Ok(Self {
            pan_range,
            tilt_range,
            step_supported,
            continuous_supported,
        })
    }
}

/// Saved PTZ preset parsed from `getPresetConfig`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// Camera-assigned preset ID string.
    pub id: String,
    /// User-assigned preset name.
    pub name: String,
}

impl Preset {
    /// Parses parallel `preset.preset.id` and `preset.preset.name` arrays up to [`PROFILES_MAX`].
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if arrays are missing or mismatched.
    pub fn list_from_json(value: &Value) -> Result<Vec<Self>, Error> {
        let preset_obj = value
            .pointer("/preset/preset")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let ids = preset_obj
            .get("id")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let names = preset_obj
            .get("name")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if ids.len() != names.len() {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        if ids.len() > PROFILES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let mut out = Vec::with_capacity(ids.len());
        for (id_val, name_val) in ids.iter().zip(names.iter()) {
            let id =
                scalar_to_string(id_val).ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
            let name = name_val
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
            out.push(Self { id, name });
        }
        Ok(out)
    }
}

/// Night vision operating mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum NightVisionMode {
    /// Infrared black-and-white night vision (`"inf"` or `"auto"`).
    Infrared,
    /// Full-color white-light night vision (`"wtl"`).
    FullColor,
    /// Smart switching mode (`"smart"`).
    Smart,
    /// Always off (`"off"`).
    Off,
}

impl NightVisionMode {
    /// Parses Tapo wire mode names into [`NightVisionMode`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "inf" | "auto" | "md" => Some(Self::Infrared),
            "wtl" | "full_color" => Some(Self::FullColor),
            "smart" => Some(Self::Smart),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Returns the wire string for `setNightVisionModeConfig`.
    #[must_use]
    pub const fn as_wire(self) -> &'static str {
        match self {
            Self::Infrared => "inf",
            Self::FullColor => "wtl",
            Self::Smart => "smart",
            Self::Off => "off",
        }
    }
}

/// Readable camera imaging settings from `getLdc`, `getLightFrequencyInfo`, and night vision.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ImagingSettings {
    /// Vertical/horizontal flip mode (`"center"`, `"off"`, etc.).
    pub flip_type: Option<String>,
    /// Lens distortion correction state.
    pub ldc_enabled: Option<bool>,
    /// Powerline flicker frequency mode (`"auto"`, `"50"`, `"60"`).
    pub light_freq_mode: Option<String>,
    /// Night-vision mode string when present.
    pub night_vision_mode: Option<String>,
    /// Wide dynamic range / HDR flag when present.
    pub hdr_enabled: Option<bool>,
}

/// Privacy / lens-mask status from `getLensMaskConfig`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PrivacyConfig {
    /// Whether the privacy lens mask is currently enabled.
    pub enabled: bool,
}

impl PrivacyConfig {
    /// Parses `lens_mask.lens_mask_info.enabled`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the `enabled` field is missing.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let enabled = value
            .pointer("/lens_mask/lens_mask_info/enabled")
            .and_then(parse_on_off)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Ok(Self { enabled })
    }
}

/// Spotlight / white-lamp configuration preserving unknown fields for read-modify-write.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WhiteLampConfig {
    /// Whether manual white-lamp force state is active.
    pub force_state: Option<bool>,
    /// White-lamp intensity level (`1..=100` or model-specific scale).
    pub intensity_level: Option<u8>,
    /// Forced duration in seconds when present.
    pub force_time_secs: Option<u32>,
    /// All original fields preserved verbatim for read-modify-write safety.
    pub raw_fields: BTreeMap<String, Value>,
}

impl WhiteLampConfig {
    /// Parses single-channel or `switch_chn` white-lamp configuration.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `image` switch fields are missing.
    pub fn from_json(value: &Value, chn_id: Option<u32>) -> Result<Self, Error> {
        let image = value.get("image").unwrap_or(value);
        let map = extract_channel_map(image, "switch", "switch_chn");
        let selected = select_channel_entry(&map, chn_id)
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let raw_fields = selected
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Ok(Self {
            force_state: selected.get("force_wtl_state").and_then(parse_on_off),
            intensity_level: selected
                .get("wtl_intensity_level")
                .and_then(parse_i64_flexible)
                .and_then(|v| u8::try_from(v).ok()),
            force_time_secs: selected
                .get("wtl_force_time")
                .and_then(parse_i64_flexible)
                .and_then(|v| u32::try_from(v).ok()),
            raw_fields,
        })
    }
}

/// Alarm configuration preserving modes, volume, duration, and unknown fields.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AlarmConfig {
    /// Whether alarm is enabled.
    pub enabled: bool,
    /// Enabled alarm modes (for example `["sound", "light"]` or `["siren"]`).
    pub alarm_mode: Vec<String>,
    /// Optional alarm type string.
    pub alarm_type: Option<String>,
    /// Optional light type string.
    pub light_type: Option<String>,
    /// Optional alarm volume.
    pub alarm_volume: Option<i64>,
    /// Optional alarm duration.
    pub alarm_duration: Option<i64>,
    /// Unknown fields preserved for read-modify-write.
    pub raw_fields: BTreeMap<String, Value>,
}

impl AlarmConfig {
    /// Parses direct camera `msg_alarm.chn1_msg_alarm_info` or child `msg_alarm`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `enabled` is absent.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let info = value
            .pointer("/msg_alarm/chn1_msg_alarm_info")
            .or_else(|| value.get("msg_alarm"))
            .unwrap_or(value);
        let obj = info
            .as_object()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let enabled = obj
            .get("enabled")
            .and_then(parse_on_off)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let alarm_mode = string_list(obj.get("alarm_mode"));
        let raw_fields = obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(Self {
            enabled,
            alarm_mode,
            alarm_type: obj.get("alarm_type").and_then(scalar_to_string),
            light_type: obj.get("light_type").and_then(scalar_to_string),
            alarm_volume: obj.get("alarm_volume").and_then(parse_i64_flexible),
            alarm_duration: obj.get("alarm_duration").and_then(parse_i64_flexible),
            raw_fields,
        })
    }
}

/// Motion detection configuration preserving `digital_sensitivity` and unknown fields.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MotionConfig {
    /// Whether motion detection is enabled.
    pub enabled: bool,
    /// Numeric digital sensitivity string/number when present (required on hub children).
    pub digital_sensitivity: Option<String>,
    /// Sensitivity label (`"low"`, `"medium"`, `"high"`) when present.
    pub sensitivity: Option<String>,
    /// Original fields preserved verbatim for safe read-modify-write.
    pub raw_fields: BTreeMap<String, Value>,
}

impl MotionConfig {
    /// Parses `motion_detection.motion_det` or `motion_detection.motion_det_chn`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the motion block or `enabled` is missing.
    pub fn from_json(value: &Value, chn_id: Option<u32>) -> Result<Self, Error> {
        let root = value.get("motion_detection").unwrap_or(value);
        let map = extract_channel_map(root, "motion_det", "motion_det_chn");
        let obj = select_channel_entry(&map, chn_id)
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let enabled = obj
            .get("enabled")
            .and_then(parse_on_off)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let raw_fields = obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(Self {
            enabled,
            digital_sensitivity: obj.get("digital_sensitivity").and_then(scalar_to_string),
            sensitivity: obj.get("sensitivity").and_then(scalar_to_string),
            raw_fields,
        })
    }
}

/// Generic AI/sound detector state (`enabled` + optional sensitivity), preserving unknown fields.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DetectorConfig {
    /// Whether this detector is enabled.
    pub enabled: bool,
    /// Optional numeric or string sensitivity.
    pub sensitivity: Option<String>,
    /// Original fields preserved verbatim for safe read-modify-write.
    pub raw_fields: BTreeMap<String, Value>,
}

impl DetectorConfig {
    /// Parses a detector response under `section` (`"people_detection"`, `"pet_detection"`, etc.).
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if `enabled` is missing.
    pub fn from_section(
        value: &Value,
        section: &str,
        item_key: &str,
        chn_key: &str,
        chn_id: Option<u32>,
    ) -> Result<Self, Error> {
        let root = value.get(section).unwrap_or(value);
        let map = extract_channel_map(root, item_key, chn_key);
        let obj = select_channel_entry(&map, chn_id)
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let enabled = obj
            .get("enabled")
            .and_then(parse_on_off)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let raw_fields = obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(Self {
            enabled,
            sensitivity: obj.get("sensitivity").and_then(scalar_to_string),
            raw_fields,
        })
    }
}

/// Summary of probed detector capabilities on a device.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct DetectorsSummary {
    /// Motion detection state.
    pub motion: Option<MotionConfig>,
    /// Person/human detection state.
    pub person: Option<DetectorConfig>,
    /// Vehicle detection state.
    pub vehicle: Option<DetectorConfig>,
    /// Pet detection state.
    pub pet: Option<DetectorConfig>,
    /// Package detection state.
    pub package: Option<DetectorConfig>,
    /// Line-crossing detection state.
    pub line_crossing: Option<DetectorConfig>,
    /// Tamper detection state.
    pub tamper: Option<DetectorConfig>,
    /// Baby-cry / sound detection state.
    pub sound: Option<DetectorConfig>,
}

/// Battery, charging, power mode, and PIR sensitivity metadata.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BatteryStatus {
    /// Battery charge percentage (`0..=100`).
    pub percent: Option<u8>,
    /// Whether the battery is currently charging.
    pub charging: Option<bool>,
    /// Power mode string (`"BATTERY"`, `"SOLAR"`, `"DC"`, etc.).
    pub power_mode: Option<String>,
    /// Battery temperature in Celsius if reported.
    pub temperature_c: Option<i64>,
    /// PIR sensor sensitivity (`10..=100`).
    pub pir_sensitivity: Option<u8>,
}

impl BatteryStatus {
    /// Parses `battery.status` from `getBatteryStatus`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the battery status object is absent.
    pub fn from_json(value: &Value) -> Result<Self, Error> {
        let obj = value
            .pointer("/battery/status")
            .or_else(|| value.get("status"))
            .unwrap_or(value)
            .as_object()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Ok(Self {
            percent: obj
                .get("battery_percentage")
                .or_else(|| obj.get("percent"))
                .and_then(parse_i64_flexible)
                .and_then(|v| u8::try_from(v).ok())
                .filter(|&v| v <= 100),
            charging: obj.get("is_charging").and_then(|v| match v {
                Value::Bool(b) => Some(*b),
                _ => parse_on_off(v).or_else(|| parse_i64_flexible(v).map(|n| n != 0)),
            }),
            power_mode: str_field(obj, &["power", "power_mode"]),
            temperature_c: obj.get("temperature").and_then(parse_i64_flexible),
            pir_sensitivity: obj
                .get("pir_sensitivity")
                .and_then(parse_i64_flexible)
                .and_then(|v| u8::try_from(v).ok()),
        })
    }
}

/// SD card or hub storage status from `getSdCardStatus` or `getHubStorage`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct StorageStatus {
    /// Storage status label (for example `"normal"`, `"offline"`, `"unformatted"`).
    pub status: String,
    /// Total storage capacity in megabytes when reported.
    pub total_mb: Option<u64>,
    /// Used storage in megabytes when reported.
    pub used_mb: Option<u64>,
    /// Free storage in megabytes when reported.
    pub free_mb: Option<u64>,
    /// Whether circular loop recording is enabled when known.
    pub loop_recording: Option<bool>,
}

impl StorageStatus {
    /// Parses `harddisk_manage.hd_info` from `getSdCardStatus`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::StorageUnavailable`] if `hd_info` is empty, or
    /// [`ErrorKind::MalformedResponse`] on invalid structure.
    pub fn from_sd_json(value: &Value) -> Result<Self, Error> {
        let list = value
            .pointer("/harddisk_manage/hd_info")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let first = list
            .first()
            .and_then(Value::as_object)
            .ok_or_else(|| Error::new(ErrorKind::StorageUnavailable))?;
        let disk = first
            .get("hd_info_1")
            .and_then(Value::as_object)
            .unwrap_or(first);
        let status = str_field(disk, &["status", "detect_status"])
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Ok(Self {
            status,
            total_mb: parse_mb(disk.get("total_space")),
            used_mb: parse_mb(disk.get("used_space")),
            free_mb: parse_mb(disk.get("free_space")),
            loop_recording: disk.get("loop").and_then(parse_on_off),
        })
    }
}

/// Raw detection event entry from `searchDetectionList`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RawDetectionEvent {
    /// Event start timestamp in device seconds.
    pub start_time_secs: i64,
    /// Event end timestamp in device seconds.
    pub end_time_secs: i64,
    /// Vendor alarm/event type string or code.
    pub alarm_type: String,
}

/// Stored recording clip entry from `searchVideoOfDay` or `searchVideoWithUTC`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecordingClip {
    /// Clip start timestamp in device seconds.
    pub start_time_secs: i64,
    /// Clip end timestamp in device seconds.
    pub end_time_secs: i64,
    /// Vendor event/recording type code.
    pub event_type: i64,
    /// Channel index associated with the clip.
    pub channel: u32,
}

fn select_channel_entry(map: &BTreeMap<String, Value>, chn_id: Option<u32>) -> Option<&Value> {
    if let Some(id) = chn_id {
        let key = id.to_string();
        if let Some(found) = map.get(&key) {
            return Some(found);
        }
    }
    map.get("default").or_else(|| map.values().next())
}

fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

fn scalar_to_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(PROFILES_MAX)
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_dimensions(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.split_once(['*', 'x', 'X'])?;
    let width = w.trim().parse::<u32>().ok()?;
    let height = h.trim().parse::<u32>().ok()?;
    Some((width, height))
}

fn parse_sample_rates_hz(obj: &serde_json::Map<String, Value>) -> Vec<u32> {
    obj.get("sampling_rate")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(PROFILES_MAX)
                .filter_map(parse_i64_flexible)
                .filter_map(|v| u32::try_from(v).ok())
                .map(|v| if v <= 96 { v * 1000 } else { v })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_audio_endpoint(val: &Value) -> Option<AudioEndpointConfig> {
    let obj = val.as_object()?;
    let raw_rate = obj
        .get("sampling_rate")
        .and_then(parse_i64_flexible)
        .and_then(|v| u32::try_from(v).ok());
    let sample_rate_hz = raw_rate.map(|r| if r <= 96 { r * 1000 } else { r });
    Some(AudioEndpointConfig {
        encode_type: str_field(obj, &["encode_type"]),
        sample_rate_hz,
        volume: obj
            .get("volume")
            .and_then(parse_i64_flexible)
            .and_then(|v| u8::try_from(v).ok())
            .filter(|&v| v <= 100),
        mute: obj.get("mute").and_then(parse_on_off),
    })
}

fn parse_range_pair(val: Option<&Value>) -> Option<(i32, i32)> {
    let arr = val?.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let min = i32::try_from(parse_i64_flexible(&arr[0])?).ok()?;
    let max = i32::try_from(parse_i64_flexible(&arr[1])?).ok()?;
    Some((min, max))
}

fn parse_mb(val: Option<&Value>) -> Option<u64> {
    let raw = val
        .and_then(Value::as_str)
        .or_else(|| val.and_then(Value::as_u64).map(|_| ""));
    if let Some(num) = val.and_then(Value::as_u64) {
        return Some(num);
    }
    let text = raw?.trim();
    if let Some(gb) = text.strip_suffix("GB") {
        return gb
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 1024.0) as u64);
    }
    let mb = text.strip_suffix("MB").unwrap_or(text).trim();
    mb.parse::<u64>().ok()
}
