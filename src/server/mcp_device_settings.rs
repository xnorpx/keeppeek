//! Bounded Administrator handlers for inspecting and updating on-camera hardware settings.
//!
//! Supports Reolink HTTP API, Hikvision ISAPI, Dahua HTTP CGI, and ONVIF Media adapters with
//! fail-closed policy enforcement, dry-run validation, read-back verification,
//! hard security exclusions, and non-sensitive audit logging.

use super::{
    ApiPrincipal, CameraEntry, ControlCommandError, ReolinkClient, ServerState,
    camera_control::{
        execute_tapo_json, execute_tapo_subrequest, has_tapo_control_credentials,
        is_tapo_camera_entry, map_tapo_control_error, tapo_child_id, tapo_client,
    },
    record_access_audit, unix_time_ms,
};
use crate::{
    access::{AccessRole, ClientClassificationReason},
    api::proto,
    cameras::{
        CameraBackend, IrCutMode,
        reolink::{ReolinkEncState, ReolinkGopRange, ReolinkLoginError},
        validate_pinned_onvif_endpoint,
    },
    runtime::{FacadeSender, RouterMessage},
};
use ::isapi::management::{
    Capabilities, Endpoint, EventTrigger, Motion, MotionGrid, Preset, PtzCapabilities, Rule,
    RuleKind, Stream, Time, TimeMode,
};
use onvif::soap::client::{AuthType, ClientBuilder, Credentials as OnvifCredentials};
use schema::{
    devicemgmt, media as onvif_media, onvif as onvif_xsd, transport::Error as SoapTransportError,
};
use serde_json::{Map, Value, json};
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use tapo::blocking::{ControlClient, RequestIdempotency};
use tapo::control::{
    AiDetectorKind as TapoAiDetectorKind, goto_preset as tapo_goto_preset_req,
    probe_ai_detector as tapo_probe_ai_detector, probe_alarm as tapo_probe_alarm,
    probe_audio_config as tapo_probe_audio_config, probe_lens_mask as tapo_probe_lens_mask,
    probe_motion_detection as tapo_probe_motion_detection,
    probe_motor_capability as tapo_probe_motor_capability,
    probe_night_vision as tapo_probe_night_vision, probe_presets as tapo_probe_presets,
    probe_video_qualities as tapo_probe_video_qualities, probe_white_lamp as tapo_probe_white_lamp,
    set_ai_detector as tapo_set_ai_detector, set_alarm_enabled as tapo_set_alarm_enabled,
    set_microphone_volume as tapo_set_microphone_volume,
    set_motion_detection as tapo_set_motion_detection,
    set_night_vision_mode as tapo_set_night_vision_mode, set_privacy_mode as tapo_set_privacy_mode,
    set_speaker_volume as tapo_set_speaker_volume, set_white_lamp as tapo_set_white_lamp,
};
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::model::{
    AlarmConfig as TapoAlarmConfig, AudioConfig as TapoAudioConfig,
    DetectorConfig as TapoDetectorConfig, MotionConfig as TapoMotionConfig,
    MotorCapability as TapoMotorCapability, NightVisionMode as TapoNightVisionMode,
    Preset as TapoPreset, PrivacyConfig as TapoPrivacyConfig, VideoQuality as TapoVideoQuality,
    WhiteLampConfig as TapoWhiteLampConfig,
};
use url::Url;
use zeroize::Zeroize;

const ALL_SECTIONS: [&str; 7] = [
    "encoder", "imaging", "lighting", "motion", "osd", "time", "ptz",
];
const MAX_SETTINGS_DEPTH: usize = 6;
const MAX_SETTINGS_KEYS: usize = 128;
const MAX_ONVIF_CONFIGS: usize = 8;
const MAX_ONVIF_OSDS: usize = 16;
const MAX_OSD_CHARS: usize = 64;
const KEYFRAME_INTERVAL_SECS_MIN: u32 = 1;
const KEYFRAME_INTERVAL_SECS_MAX: u32 = 60;
const REOLINK_OSD_CHARS_MAX: usize = 32;
const REOLINK_IMAGE_VALUE_MAX: u32 = 255;
const REOLINK_MD_SENSITIVITY_MAX: u32 = 50;
const REOLINK_AI_SENSITIVITY_MAX: u32 = 100;
const REOLINK_GOP_MAX: u32 = 1_000;
const ISAPI_SENSITIVITY_MAX: u32 = 100;
const ISAPI_DIMENSION_MAX: u32 = 8_192;
const ISAPI_BITRATE_KBPS_MAX: u32 = 100_000;
const ISAPI_FRAME_RATE_HUNDREDTHS_MAX: u32 = 12_000;
const ISAPI_GOV_LENGTH_MAX: u32 = 1_000;
const ISAPI_STREAMS_MAX: usize = 8;
const ISAPI_PRESET_ID_MAX: u32 = 300;
const DAHUA_DIMENSION_MAX: u32 = 8_192;
const DAHUA_FPS_MAX: u32 = 120;
const DAHUA_BITRATE_KBPS_MAX: u32 = 100_000;
const DAHUA_GOV_LENGTH_MAX: u32 = 1_000;
const DAHUA_COLOR_VALUE_MAX: u32 = 100;
const DAHUA_SENSITIVITY_MAX: u32 = 100;
const HTTPS_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const ONVIF_QUALITY_MIN: f64 = 0.0;
const ONVIF_QUALITY_MAX: f64 = 100.0;
const ONVIF_FPS_MIN: i32 = 1;
const ONVIF_FPS_MAX: i32 = 120;
const ONVIF_DIMENSION_MIN: i32 = 1;
const ONVIF_DIMENSION_MAX: i32 = 8_192;
const ONVIF_GOV_MIN: i32 = 1;
const ONVIF_GOV_MAX: i32 = 1_000;

const EXCLUDED_SETTING_KEYS: [&str; 32] = [
    "factoryreset",
    "reset",
    "restoredefaults",
    "reboot",
    "firmware",
    "firmwareupdate",
    "upgrade",
    "flash",
    "password",
    "passwd",
    "newpassword",
    "username",
    "user",
    "users",
    "credentials",
    "auth",
    "accesskey",
    "ip",
    "ipaddress",
    "network",
    "networkinterface",
    "interfaces",
    "dhcp",
    "gateway",
    "subnet",
    "netmask",
    "dns",
    "ports",
    "httpport",
    "httpsport",
    "rtspport",
    "onvifport",
];

const _: () = {
    assert!(MAX_SETTINGS_DEPTH > 0);
    assert!(MAX_SETTINGS_KEYS >= 16);
    assert!(REOLINK_OSD_CHARS_MAX <= MAX_OSD_CHARS);
    assert!(ISAPI_SENSITIVITY_MAX == 100);
};

/// Explicit write policy passed by the caller without coupling to config structs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct McpDeviceWritePolicy {
    pub(super) allow_camera_device_writes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CameraProtocol {
    Reolink,
    Isapi,
    Dahua,
    Tapo,
    Onvif,
    RtspOnly,
}

impl CameraProtocol {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Reolink => "reolink",
            Self::Isapi => "isapi",
            Self::Dahua => "dahua",
            Self::Tapo => "tapo",
            Self::Onvif => "onvif",
            Self::RtspOnly => "rtsp_only",
        }
    }
}

struct DeviceSnapshot {
    protocol: CameraProtocol,
    supported_sections: Vec<&'static str>,
    settings: Map<String, Value>,
}

struct UpdateOutcome {
    validated: bool,
    diff_before: Map<String, Value>,
    diff_after: Map<String, Value>,
    unsupported: Vec<String>,
    applied_sections: Vec<String>,
    verified_settings: Map<String, Value>,
    warnings: Vec<String>,
    restart_or_reconnect_expected: bool,
}

/// Reads live hardware settings and supported sections for one camera.
pub(super) fn get_camera_device_settings(
    state: &ServerState,
    _router_tx: &FacadeSender<RouterMessage>,
    principal: &ApiPrincipal,
    camera_id: &str,
    args: &Value,
    deadline: Instant,
) -> Result<Value, ControlCommandError> {
    require_admin(principal)?;
    let _ = args_object(args)?;
    let camera_id = validate_camera_id(camera_id)?;
    let _ = remaining_timeout(deadline)?;
    let camera = find_camera(state, camera_id)?;
    let mut snapshot = read_camera_settings(
        &camera,
        state.battery_wake.as_ref(),
        state.shutdown_token(),
        deadline,
    )?;
    scrub_sensitive_map(&mut snapshot.settings);
    let unsupported = ALL_SECTIONS
        .iter()
        .copied()
        .filter(|section| !snapshot.supported_sections.contains(section))
        .collect::<Vec<_>>();
    Ok(json!({
        "camera_id": camera.info.id,
        "protocol": snapshot.protocol.as_str(),
        "supported_sections": snapshot.supported_sections,
        "unsupported_sections": unsupported,
        "settings": Value::Object(snapshot.settings),
    }))
}

struct PartialWriteError {
    applied_sections: Vec<String>,
    failed_section: &'static str,
    cause: ControlCommandError,
}

impl PartialWriteError {
    const fn from_error(error: ControlCommandError) -> Self {
        Self {
            applied_sections: Vec::new(),
            failed_section: "",
            cause: error,
        }
    }

    const fn at_section(
        applied_sections: Vec<String>,
        failed_section: &'static str,
        cause: ControlCommandError,
    ) -> Self {
        Self {
            applied_sections,
            failed_section,
            cause,
        }
    }

    fn into_control_error(self) -> ControlCommandError {
        if self.applied_sections.is_empty() {
            return self.cause;
        }
        ControlCommandError::new(
            self.cause.code,
            self.cause._http_status,
            format!(
                "partial device settings write: applied_sections=[{}], failed_section={}: {}",
                self.applied_sections.join(","),
                self.failed_section,
                self.cause.message
            ),
        )
    }
}

/// Validates or applies bounded on-camera hardware setting updates with read-back verification.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn update_camera_device_settings(
    state: &ServerState,
    router_tx: &FacadeSender<RouterMessage>,
    principal: &ApiPrincipal,
    camera_id: &str,
    args: &Value,
    policy: McpDeviceWritePolicy,
    read_only: bool,
    deadline: Instant,
) -> Result<Value, ControlCommandError> {
    update_camera_device_settings_classified(
        state,
        router_tx,
        principal,
        ClientClassificationReason::DirectLocal,
        camera_id,
        args,
        policy,
        read_only,
        deadline,
    )
}

/// Validates or applies bounded on-camera hardware setting updates with caller classification audit.
#[allow(clippy::too_many_arguments)]
pub(super) fn update_camera_device_settings_classified(
    state: &ServerState,
    _router_tx: &FacadeSender<RouterMessage>,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    camera_id: &str,
    args: &Value,
    policy: McpDeviceWritePolicy,
    read_only: bool,
    deadline: Instant,
) -> Result<Value, ControlCommandError> {
    require_admin(principal)?;
    let map = args_object(args)?;
    reject_unknown_keys(map, &["camera_id", "dry_run", "settings"], "arguments")?;
    let camera_id = validate_camera_id(camera_id)?;
    let _ = remaining_timeout(deadline)?;
    let requested = extract_requested_settings(map)?;
    if let Err(error) = reject_excluded_fields(requested) {
        audit_device_update(
            state,
            principal,
            classification,
            camera_id,
            "denied_excluded_field",
        );
        return Err(error);
    }
    let dry_run = optional_bool(map, "dry_run")?.unwrap_or(true);
    if !dry_run && (!policy.allow_camera_device_writes || read_only) {
        audit_device_update(
            state,
            principal,
            classification,
            camera_id,
            "denied_write_policy",
        );
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            "on-camera device writes are disabled in [mcp].allow_camera_device_writes or read-only mode",
        ));
    }
    let camera = find_camera(state, camera_id)?;
    let protocol = detect_protocol(&camera);
    let mut outcome = match execute_protocol_update(
        &camera,
        protocol,
        requested,
        dry_run,
        state.battery_wake.as_ref(),
        state.shutdown_token(),
        deadline,
    ) {
        Ok(outcome) => outcome,
        Err(partial) => {
            if !dry_run && !partial.applied_sections.is_empty() {
                let target = format!(
                    "{}:applied={}",
                    camera.info.id,
                    partial.applied_sections.join(",")
                );
                audit_device_update(state, principal, classification, &target, "partial_failure");
            }
            return Err(partial.into_control_error());
        }
    };
    scrub_sensitive_map(&mut outcome.diff_before);
    scrub_sensitive_map(&mut outcome.diff_after);
    scrub_sensitive_map(&mut outcome.verified_settings);
    Ok(format_update_response(
        state,
        principal,
        classification,
        &camera.info.id,
        protocol,
        dry_run,
        outcome,
    ))
}

fn format_update_response(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    camera_id: &str,
    protocol: CameraProtocol,
    dry_run: bool,
    outcome: UpdateOutcome,
) -> Value {
    let audit_outcome = if dry_run { "dry_run" } else { "applied" };
    audit_device_update(state, principal, classification, camera_id, audit_outcome);
    let audit = json!({
        "action": "mcp_camera_device_settings_update",
        "camera_id": camera_id,
        "principal_id": principal.id(),
        "dry_run": dry_run,
        "sections": outcome.applied_sections,
        "outcome": audit_outcome,
    });
    if dry_run {
        return json!({
            "camera_id": camera_id,
            "protocol": protocol.as_str(),
            "dry_run": true,
            "validated": outcome.validated,
            "diff": {
                "before": Value::Object(outcome.diff_before),
                "after": Value::Object(outcome.diff_after),
            },
            "unsupported": outcome.unsupported,
            "audit": audit,
        });
    }
    json!({
        "camera_id": camera_id,
        "protocol": protocol.as_str(),
        "dry_run": false,
        "applied": true,
        "applied_sections": outcome.applied_sections,
        "verified_settings": Value::Object(outcome.verified_settings),
        "warnings": outcome.warnings,
        "restart_or_reconnect_expected": outcome.restart_or_reconnect_expected,
        "unsupported": outcome.unsupported,
        "audit": audit,
    })
}

fn require_admin(principal: &ApiPrincipal) -> Result<(), ControlCommandError> {
    if principal.role == AccessRole::Administrator {
        return Ok(());
    }
    Err(ControlCommandError::new(
        proto::ErrorCode::Rejected,
        403,
        "Administrator access is required",
    ))
}

fn validate_camera_id(camera_id: &str) -> Result<&str, ControlCommandError> {
    let trimmed = camera_id.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return Err(invalid("camera_id must contain 1 to 256 printable bytes"));
    }
    Ok(trimmed)
}

fn remaining_timeout(deadline: Instant) -> Result<Duration, ControlCommandError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Timeout,
            504,
            "device settings request exceeded its timeout deadline",
        ));
    }
    Ok(deadline.saturating_duration_since(now))
}

fn find_camera(state: &ServerState, camera_id: &str) -> Result<CameraEntry, ControlCommandError> {
    state.camera(camera_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })
}

fn args_object(args: &Value) -> Result<&Map<String, Value>, ControlCommandError> {
    if args.is_null() {
        static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
        return Ok(&EMPTY);
    }
    args.as_object()
        .ok_or_else(|| invalid("tool arguments must be a JSON object"))
}

fn optional_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, ControlCommandError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_bool()
        .map(Some)
        .ok_or_else(|| invalid(&format!("{key} must be a boolean")))
}

fn extract_requested_settings(
    map: &Map<String, Value>,
) -> Result<&Map<String, Value>, ControlCommandError> {
    let settings = map
        .get("settings")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("settings must be a non-empty JSON object"))?;
    if settings.is_empty() {
        return Err(invalid("settings must specify at least one section"));
    }
    Ok(settings)
}

fn normalize_excluded_key(key: &str) -> String {
    key.chars()
        .filter(|ch| !matches!(ch, '-' | '_') && !ch.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn reject_excluded_fields(settings: &Map<String, Value>) -> Result<(), ControlCommandError> {
    let mut visited = 0usize;
    let mut stack: Vec<(&Value, usize)> = settings.values().map(|v| (v, 1)).collect();
    for key in settings.keys() {
        check_excluded_key(key, &mut visited)?;
    }
    while let Some((current, depth)) = stack.pop() {
        if depth > MAX_SETTINGS_DEPTH {
            return Err(invalid("settings nesting exceeds depth limit"));
        }
        match current {
            Value::Object(map) => {
                for (key, value) in map {
                    check_excluded_key(key, &mut visited)?;
                    stack.push((value, depth + 1));
                }
            }
            Value::Array(items) => {
                for item in items {
                    visited += 1;
                    if visited > MAX_SETTINGS_KEYS {
                        return Err(invalid("settings object exceeds maximum field count"));
                    }
                    stack.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_excluded_key(key: &str, visited: &mut usize) -> Result<(), ControlCommandError> {
    *visited += 1;
    if *visited > MAX_SETTINGS_KEYS {
        return Err(invalid("settings object exceeds maximum field count"));
    }
    let normalized = normalize_excluded_key(key);
    if EXCLUDED_SETTING_KEYS.contains(&normalized.as_str()) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            format!("device setting '{key}' is prohibited by security policy"),
        ));
    }
    Ok(())
}

fn reject_unknown_keys(
    map: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), ControlCommandError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(&format!("unknown field '{key}' in {context}")));
        }
    }
    Ok(())
}

fn detect_protocol(camera: &CameraEntry) -> CameraProtocol {
    if camera.info.is_reolink || camera.configuration.backend == CameraBackend::ReoProto {
        return CameraProtocol::Reolink;
    }
    if crate::isapi::Route::for_control(
        &camera.configuration,
        camera.info.ports.http,
        camera.info.manufacturer.as_deref(),
    )
    .is_some()
    {
        return CameraProtocol::Isapi;
    }
    if super::camera_control::dahua_route(camera).is_some() {
        return CameraProtocol::Dahua;
    }
    if has_tapo_control_credentials(&camera.configuration) {
        return CameraProtocol::Tapo;
    }
    if camera.configuration.onvif_port.is_some() || camera.info.ports.onvif.is_some() {
        return CameraProtocol::Onvif;
    }
    if camera.configuration.tapo.is_some() || is_tapo_camera_entry(camera) {
        return CameraProtocol::Tapo;
    }
    CameraProtocol::RtspOnly
}

fn empty_sections_map() -> Map<String, Value> {
    let mut map = Map::new();
    for section in ALL_SECTIONS {
        map.insert(section.to_owned(), Value::Null);
    }
    map
}

fn read_camera_settings(
    camera: &CameraEntry,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    match detect_protocol(camera) {
        CameraProtocol::Reolink => read_reolink_settings(camera, battery_wake, shutdown, deadline),
        CameraProtocol::Isapi => read_isapi_settings(camera, deadline),
        CameraProtocol::Dahua => read_dahua_settings(camera, deadline),
        CameraProtocol::Tapo => read_tapo_settings(camera, deadline),
        CameraProtocol::Onvif => read_onvif_settings(camera, deadline),
        CameraProtocol::RtspOnly => Ok(DeviceSnapshot {
            protocol: CameraProtocol::RtspOnly,
            supported_sections: Vec::new(),
            settings: empty_sections_map(),
        }),
    }
}

fn execute_protocol_update(
    camera: &CameraEntry,
    protocol: CameraProtocol,
    requested: &Map<String, Value>,
    dry_run: bool,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    for section in requested.keys() {
        if !ALL_SECTIONS.contains(&section.as_str()) {
            return Err(PartialWriteError::from_error(invalid(&format!(
                "unknown device settings section '{section}'"
            ))));
        }
    }
    match protocol {
        CameraProtocol::Reolink => {
            update_reolink_settings(camera, requested, dry_run, battery_wake, shutdown, deadline)
        }
        CameraProtocol::Isapi => update_isapi_settings(camera, requested, dry_run, deadline),
        CameraProtocol::Dahua => update_dahua_settings(camera, requested, dry_run, deadline),
        CameraProtocol::Tapo => update_tapo_settings(camera, requested, dry_run, deadline),
        CameraProtocol::Onvif => update_onvif_settings(camera, requested, dry_run, deadline),
        CameraProtocol::RtspOnly => {
            let unsupported = requested.keys().cloned().collect::<Vec<_>>();
            if !dry_run {
                return Err(PartialWriteError::from_error(ControlCommandError::new(
                    proto::ErrorCode::UnsupportedRequest,
                    501,
                    "RTSP-only cameras do not support on-camera device setting updates",
                )));
            }
            Ok(UpdateOutcome {
                validated: false,
                diff_before: Map::new(),
                diff_after: Map::new(),
                unsupported,
                applied_sections: Vec::new(),
                verified_settings: Map::new(),
                warnings: Vec::new(),
                restart_or_reconnect_expected: false,
            })
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KeyframeSpec {
    Lowest,
    IntervalSecs(u32),
    GovLength(u32),
}

fn parse_keyframe_spec(
    obj: &Map<String, Value>,
    max_gov: u32,
) -> Result<Option<KeyframeSpec>, ControlCommandError> {
    let gov = optional_u32_range(obj, "gov_length", 1, max_gov)?;
    let secs = optional_u32_range(
        obj,
        "keyframe_interval_secs",
        KEYFRAME_INTERVAL_SECS_MIN,
        KEYFRAME_INTERVAL_SECS_MAX,
    )?;
    let preset = optional_enum_str(obj, "keyframe_interval", &["lowest"])?;
    let count =
        usize::from(gov.is_some()) + usize::from(secs.is_some()) + usize::from(preset.is_some());
    if count > 1 {
        return Err(invalid(
            "encoder.gov_length, encoder.keyframe_interval_secs, and encoder.keyframe_interval are mutually exclusive",
        ));
    }
    Ok(gov
        .map(KeyframeSpec::GovLength)
        .or_else(|| secs.map(KeyframeSpec::IntervalSecs))
        .or_else(|| preset.map(|_| KeyframeSpec::Lowest)))
}

fn https_candidate_port(
    explicit_http_port: Option<u16>,
    discovered_https_port: Option<u16>,
) -> (Option<u16>, bool) {
    let discovered = discovered_https_port.filter(|port| *port != 0);
    match explicit_http_port {
        Some(443) => (Some(443), false),
        None | Some(80) => (Some(discovered.unwrap_or(443)), true),
        Some(_) => (discovered, true),
    }
}

fn collect_verified_sections(
    after: Result<DeviceSnapshot, ControlCommandError>,
    sections: &[String],
) -> (Map<String, Value>, Vec<String>) {
    let mut verified = Map::new();
    let mut warnings = Vec::new();
    match after {
        Ok(snapshot) => {
            for section in sections {
                if let Some(value) = snapshot.settings.get(section).filter(|v| !v.is_null()) {
                    verified.insert(section.clone(), value.clone());
                } else {
                    warnings.push(format!(
                        "read-back verification did not return updated section '{section}'"
                    ));
                }
            }
        }
        Err(_) => warnings.push("post-write read-back verification failed".to_owned()),
    }
    (verified, warnings)
}

fn open_reolink_client(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<ReolinkClient, ControlCommandError> {
    let remaining = remaining_timeout(deadline)?;
    let (ip, explicit_port, http_port, username, password) = camera.control.as_ref().map_or_else(
        || {
            (
                camera.configuration.ip,
                camera.configuration.http_port,
                camera.configuration.http_port.or(camera.info.ports.http),
                camera.configuration.username.as_str(),
                camera.configuration.password.as_str(),
            )
        },
        |control| {
            (
                control.ip,
                camera.configuration.http_port.or(control.http_port),
                control.http_port.or(camera.info.ports.http),
                control.username.as_str(),
                control.password.as_str(),
            )
        },
    );
    let (https_port, allow_fallback) = https_candidate_port(explicit_port, camera.info.ports.https);
    if let Some(port) = https_port {
        let probe_deadline = deadline.min(Instant::now() + HTTPS_PROBE_TIMEOUT);
        let mut https = ReolinkClient::new_https_with_timeout(ip, Some(port), remaining, true)
            .with_deadline(probe_deadline);
        match https.login_classified(username, password) {
            Ok(()) => return Ok(https.with_deadline(deadline)),
            Err(ReolinkLoginError::Rejected(_)) => {
                return Err(unavailable("Reolink camera authentication failed"));
            }
            Err(ReolinkLoginError::Transport(_)) if allow_fallback => {
                tracing::debug!(ip = %ip, port, "Reolink HTTPS probe failed; falling back to HTTP");
            }
            Err(ReolinkLoginError::Transport(_)) => {
                let _ = remaining_timeout(deadline)?;
                return Err(unavailable("Reolink HTTPS connection failed"));
            }
        }
    }
    let remaining = remaining_timeout(deadline)?;
    let mut client = ReolinkClient::new_with_http_port_and_timeout(ip, http_port, remaining)
        .with_deadline(deadline);
    client
        .login(username, password)
        .map_err(|_| unavailable("Reolink camera authentication or connection failed"))?;
    Ok(client)
}

fn read_reolink_settings(
    camera: &CameraEntry,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    if super::camera_control::is_reolink_bcudp(camera) {
        return read_reolink_bcudp_settings(camera, battery_wake, shutdown, deadline);
    }
    let mut client = open_reolink_client(camera, deadline)?;
    let (snapshot, _) = read_reolink_snapshot(&client, deadline)?;
    let _ = client.logout();
    Ok(snapshot)
}

fn baichuan_probe_options(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<crate::reolink::ReolinkProbeOptions, ControlCommandError> {
    let timeout = remaining_timeout(deadline)?.min(Duration::from_secs(20));
    let mut options = crate::reolink::ReolinkProbeOptions::new(
        camera.configuration.ip,
        camera.configuration.transport,
        camera.configuration.username.clone(),
        camera.configuration.password.clone(),
    );
    options.uid = camera
        .battery_uid
        .clone()
        .or_else(|| camera.configuration.uid.clone());
    options.timeout = timeout;
    Ok(options)
}

type CanonicalDetectionState<'a> = (&'a str, (bool, bool, Option<bool>));

fn canonical_detections_map(entries: &[CanonicalDetectionState<'_>]) -> Value {
    let mut map = Map::new();
    for &kind in crate::api::CANONICAL_DETECTION_TYPES.iter() {
        let (supported, controllable, enabled) = entries
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, state)| *state)
            .unwrap_or((false, false, None));
        map.insert(
            kind.to_owned(),
            json!({
                "supported": supported,
                "controllable": controllable,
                "enabled": enabled,
            }),
        );
    }
    Value::Object(map)
}

fn parse_canonical_detections_patch(
    obj: &Map<String, Value>,
) -> Result<Vec<(&'static str, bool)>, ControlCommandError> {
    let Some(val) = obj.get("detections").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let map = val
        .as_object()
        .ok_or_else(|| invalid("motion.detections must be a JSON object"))?;
    let mut updates = Vec::with_capacity(map.len());
    for (raw_key, spec) in map {
        let canonical = crate::api::CANONICAL_DETECTION_TYPES
            .into_iter()
            .find(|k| *k == raw_key.as_str())
            .ok_or_else(|| invalid(&format!("unsupported motion.detections.{raw_key}")))?;
        let enabled = match spec {
            Value::Bool(b) => *b,
            Value::Object(item) => {
                reject_unknown_keys(item, &["enabled"], "motion.detections")?;
                optional_bool(item, "enabled")?.ok_or_else(|| {
                    invalid(&format!("motion.detections.{raw_key}.enabled is required"))
                })?
            }
            _ => {
                return Err(invalid(&format!(
                    "motion.detections.{raw_key} must be a boolean or {{enabled}} object"
                )));
            }
        };
        updates.push((canonical, enabled));
    }
    Ok(updates)
}

fn bcudp_settings_to_snapshot(settings: &crate::reolink::BaichuanDeviceSettings) -> DeviceSnapshot {
    let detections = canonical_detections_map(&[
        (
            "motion",
            (settings.pir.supported, true, settings.pir.enabled),
        ),
        (
            "person",
            (
                settings.ai_people.supported,
                false,
                settings.ai_people.enabled,
            ),
        ),
        (
            "vehicle",
            (
                settings.ai_vehicle.supported,
                false,
                settings.ai_vehicle.enabled,
            ),
        ),
    ]);
    let mut map = empty_sections_map();
    map.insert(
        "motion".to_owned(),
        json!({
            "enabled": settings.pir.enabled,
            "sensitivity": settings.pir.sensitivity,
            "detections": detections,
            "pir": {
                "supported": settings.pir.supported,
                "enabled": settings.pir.enabled,
                "sensitivity": settings.pir.sensitivity,
                "reduce_false_alarm": settings.pir.reduce_false_alarm,
                "interval": settings.pir.interval,
                "error_status": settings.pir.error_status,
            },
            "ai_alarm": {
                "people": {
                    "supported": settings.ai_people.supported,
                    "enabled": settings.ai_people.enabled,
                    "sensitivity": settings.ai_people.sensitivity,
                    "error_status": settings.ai_people.error_status,
                },
                "vehicle": {
                    "supported": settings.ai_vehicle.supported,
                    "enabled": settings.ai_vehicle.enabled,
                    "sensitivity": settings.ai_vehicle.sensitivity,
                    "error_status": settings.ai_vehicle.error_status,
                },
            },
            "notifications": {
                "email_enabled": settings.email_task.enabled,
                "smtp_server": settings.email.smtp_server,
                "smtp_port": settings.email.smtp_port,
                "ssl": settings.email.ssl,
                "ftp_server": settings.ftp.server,
                "ftp_port": settings.ftp.port,
                "ftp_only_ftps": settings.ftp.only_ftps,
                "ftp_mode": settings.ftp.mode,
                "ftp_stream_type": settings.ftp.stream_type,
                "ftp_pic_policy": settings.ftp.pic_policy,
                "ftp_video_policy": settings.ftp.video_policy,
                "email_task_enabled": settings.email_task.enabled,
                "ftp_task_enabled": settings.ftp_task.enabled,
                "push_task_enabled": settings.push_task.enabled,
            },
            "battery": {
                "supported": settings.battery.supported,
                "percent": settings.battery.percent,
                "charge_status": settings.battery.charge_status,
                "temperature_c": settings.battery.temperature_c,
                "voltage_mv": settings.battery.voltage_mv,
                "current_ma": settings.battery.current_ma,
            },
            "ranges": {
                "sensitivity": [0, 100],
                "ai_sensitivity": [0, REOLINK_AI_SENSITIVITY_MAX],
            },
        }),
    );
    DeviceSnapshot {
        protocol: CameraProtocol::Reolink,
        supported_sections: vec!["motion"],
        settings: map,
    }
}

const fn baichuan_motion_patch_from_plan(
    plan: &ReolinkPlan,
) -> crate::reolink::BaichuanMotionPatch {
    crate::reolink::BaichuanMotionPatch {
        pir_enabled: plan.motion_enabled,
        pir_sensitivity: plan.motion_sensitivity,
        ai_people_sensitivity: plan.ai_people_sensitivity,
        ai_vehicle_sensitivity: plan.ai_vehicle_sensitivity,
    }
}

fn read_reolink_bcudp_settings(
    camera: &CameraEntry,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let options = baichuan_probe_options(camera, deadline)?;
    let fallback_shutdown = shutdown.is_none().then(crate::shutdown::Shutdown::new);
    let shutdown_ref = shutdown
        .or(fallback_shutdown.as_ref())
        .expect("fallback shutdown initialized when caller shutdown is None");
    let settings =
        crate::reolink::read_baichuan_device_settings(&options, battery_wake, shutdown_ref)
            .map_err(|_| unavailable("Reolink BCUDP settings read failed"))?;
    Ok(bcudp_settings_to_snapshot(&settings))
}

fn read_reolink_snapshot(
    client: &ReolinkClient,
    deadline: Instant,
) -> Result<(DeviceSnapshot, Option<ReolinkEncState>), ControlCommandError> {
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let _ = remaining_timeout(deadline)?;
    let enc_state = client.get_enc_state(0).ok();
    if let Some(encoder) = read_reolink_encoder(client, enc_state.as_ref()) {
        supported.push("encoder");
        settings.insert("encoder".to_owned(), encoder);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(imaging) = read_reolink_imaging(client) {
        supported.push("imaging");
        settings.insert("imaging".to_owned(), imaging);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(lighting) = read_reolink_lighting(client) {
        supported.push("lighting");
        settings.insert("lighting".to_owned(), lighting);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(motion) = read_reolink_motion(client) {
        supported.push("motion");
        settings.insert("motion".to_owned(), motion);
    }
    read_reolink_tail_sections(client, deadline, &mut supported, &mut settings)?;
    Ok((
        DeviceSnapshot {
            protocol: CameraProtocol::Reolink,
            supported_sections: supported,
            settings,
        },
        enc_state,
    ))
}

fn read_reolink_tail_sections(
    client: &ReolinkClient,
    deadline: Instant,
    supported: &mut Vec<&'static str>,
    settings: &mut Map<String, Value>,
) -> Result<(), ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    if let Ok(channel_name) = client.get_osd(0) {
        supported.push("osd");
        settings.insert(
            "osd".to_owned(),
            json!({
                "channel_name": channel_name,
                "max_chars": REOLINK_OSD_CHARS_MAX,
            }),
        );
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(time) = read_reolink_time(client) {
        supported.push("time");
        settings.insert("time".to_owned(), time);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(ptz) = read_reolink_ptz(client) {
        supported.push("ptz");
        settings.insert("ptz".to_owned(), ptz);
    }
    Ok(())
}

fn read_reolink_encoder(
    client: &ReolinkClient,
    enc_state: Option<&ReolinkEncState>,
) -> Option<Value> {
    let profiles = enc_state
        .and_then(|state| ReolinkClient::profiles_from_enc(0, &state.raw_enc).ok())
        .or_else(|| client.get_enc(0).ok());
    let audio = client.get_audio_cfg(0).ok();
    if profiles.is_none() && audio.is_none() {
        return None;
    }
    let streams = profiles
        .unwrap_or_default()
        .into_iter()
        .map(|profile| {
            json!({
                "name": profile.name,
                "video": profile.video,
                "audio": profile.audio,
            })
        })
        .collect::<Vec<_>>();
    let ranges = json!({
        "mainStream": enc_state
            .and_then(|state| state.main_gop_range)
            .map(|range| json!({ "gov_length": [range.min, range.max] })),
        "subStream": enc_state
            .and_then(|state| state.sub_gop_range)
            .map(|range| json!({ "gov_length": [range.min, range.max] })),
    });
    Some(json!({
        "streams": streams,
        "audio": audio,
        "ranges": ranges,
    }))
}

fn read_reolink_imaging(client: &ReolinkClient) -> Option<Value> {
    let image = client.get_image(0).ok();
    let isp = client.get_isp(0).ok();
    if image.is_none() && isp.is_none() {
        return None;
    }
    Some(json!({
        "image": image,
        "isp": isp,
        "ranges": { "brightness": [0, 255], "contrast": [0, 255], "saturation": [0, 255], "sharpness": [0, 255] },
    }))
}

fn read_reolink_lighting(client: &ReolinkClient) -> Option<Value> {
    let ir_mode = client.get_ir_lights(0).ok();
    let white_led = client.get_white_led(0).ok();
    if ir_mode.is_none() && white_led.is_none() {
        return None;
    }
    Some(json!({
        "ir_mode": ir_mode,
        "white_led": white_led,
        "options": { "ir_mode": ["auto", "on", "off"], "white_led_brightness": [0, 100] },
    }))
}

fn read_reolink_motion(client: &ReolinkClient) -> Option<Value> {
    let enabled = client.motion_enabled(0).ok();
    let md_alarm = client.get_md_alarm(0).ok();
    let ai_people = client.get_ai_alarm(0, "people").ok();
    let ai_vehicle = client.get_ai_alarm(0, "vehicle").ok();
    if enabled.is_none() && md_alarm.is_none() && ai_people.is_none() && ai_vehicle.is_none() {
        return None;
    }
    let ai_state = client
        .get_ai_state(0)
        .ok()
        .map(|val| super::camera_control::parse_reolink_ai_state(&val));
    let has_ai = |kind: &str, legacy_ok: bool| -> (bool, bool, Option<bool>) {
        let supported = ai_state
            .as_ref()
            .map_or(legacy_ok, |map| map.get(kind).is_some_and(|d| d.supported));
        (supported, false, None)
    };
    let detections = canonical_detections_map(&[
        ("motion", (enabled.is_some(), enabled.is_some(), enabled)),
        ("person", has_ai("person", ai_people.is_some())),
        ("vehicle", has_ai("vehicle", ai_vehicle.is_some())),
        ("animal", has_ai("animal", false)),
        ("package", has_ai("package", false)),
    ]);
    Some(json!({
        "enabled": enabled,
        "md_alarm": md_alarm,
        "ai_alarm": { "people": ai_people, "vehicle": ai_vehicle },
        "ranges": { "sensitivity": [0, REOLINK_MD_SENSITIVITY_MAX], "ai_sensitivity": [0, REOLINK_AI_SENSITIVITY_MAX] },
        "detections": detections,
    }))
}

fn read_reolink_time(client: &ReolinkClient) -> Option<Value> {
    let time = client.get_time().ok();
    let ntp = client.get_ntp().ok();
    if time.is_none() && ntp.is_none() {
        return None;
    }
    Some(json!({ "time": time, "ntp": ntp }))
}

fn read_reolink_ptz(client: &ReolinkClient) -> Option<Value> {
    let presets = client.get_ptz_presets(0).ok();
    let guard = client.get_ptz_guard(0).ok();
    if presets.is_none() && guard.is_none() {
        return None;
    }
    Some(json!({ "presets": presets, "guard": guard }))
}

struct ReolinkImageUpdate {
    brightness: Option<u32>,
    contrast: Option<u32>,
    saturation: Option<u32>,
    sharpness: Option<u32>,
}

struct ReolinkIspUpdate {
    day_night: Option<String>,
    hdr: Option<u32>,
    exposure: Option<String>,
    back_light: Option<String>,
}

#[derive(Clone, Copy)]
enum ReolinkStreamTarget {
    Main,
    Sub,
    All,
}

#[derive(Clone, Copy)]
struct ReolinkEncoderRequest {
    stream: ReolinkStreamTarget,
    spec: KeyframeSpec,
}

#[derive(Default)]
struct ReolinkPlan {
    encoder_request: Option<ReolinkEncoderRequest>,
    encoder_payload: Option<Value>,
    imaging_image: Option<ReolinkImageUpdate>,
    imaging_isp: Option<ReolinkIspUpdate>,
    ir_mode: Option<IrCutMode>,
    white_led: Option<(u32, Option<u32>, Option<u32>)>,
    motion_enabled: Option<bool>,
    motion_sensitivity: Option<u32>,
    ai_people_sensitivity: Option<u32>,
    ai_vehicle_sensitivity: Option<u32>,
    osd_name: Option<String>,
    ntp: Option<(String, u16)>,
    ptz_guard: Option<(bool, Option<String>)>,
    sections: Vec<String>,
    unsupported: Vec<String>,
    diff_after: Map<String, Value>,
}

fn update_reolink_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    if super::camera_control::is_reolink_bcudp(camera) {
        return update_reolink_bcudp_settings(
            camera,
            requested,
            dry_run,
            battery_wake,
            shutdown,
            deadline,
        );
    }
    let mut plan = validate_reolink_plan(requested, REOLINK_MD_SENSITIVITY_MAX)
        .map_err(PartialWriteError::from_error)?;
    let mut client =
        open_reolink_client(camera, deadline).map_err(PartialWriteError::from_error)?;
    let (before, enc_state) =
        read_reolink_snapshot(&client, deadline).map_err(PartialWriteError::from_error)?;
    filter_reolink_unsupported_sections(&mut plan, &before.supported_sections);
    let mut diff_before = Map::new();
    for section in &plan.sections {
        if let Some(value) = before.settings.get(section) {
            diff_before.insert(section.clone(), value.clone());
        }
    }
    if let Some(req) = plan.encoder_request.take()
        && plan.sections.iter().any(|section| section == "encoder")
    {
        prepare_reolink_encoder_plan(enc_state.as_ref(), req, &mut plan, &mut diff_before)
            .map_err(PartialWriteError::from_error)?;
    }
    let restart_expected = plan.encoder_payload.is_some();
    if dry_run {
        let _ = client.logout();
        return Ok(UpdateOutcome {
            validated: !plan.sections.is_empty(),
            diff_before,
            diff_after: plan.diff_after,
            unsupported: plan.unsupported,
            applied_sections: plan.sections,
            verified_settings: Map::new(),
            warnings: Vec::new(),
            restart_or_reconnect_expected: restart_expected,
        });
    }
    if plan.sections.is_empty() {
        let _ = client.logout();
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable on this Reolink camera",
        )));
    }
    let apply_result = apply_reolink_plan(&client, &plan, deadline);
    let readback = if apply_result.is_ok() {
        Some(read_reolink_snapshot(&client, deadline).map(|(snapshot, _)| snapshot))
    } else {
        None
    };
    let _ = client.logout();
    apply_result?;
    let (verified, warnings) = match readback {
        Some(after) => collect_verified_sections(after, &plan.sections),
        None => (Map::new(), Vec::new()),
    };
    Ok(UpdateOutcome {
        validated: true,
        diff_before,
        diff_after: plan.diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified,
        warnings,
        restart_or_reconnect_expected: restart_expected,
    })
}

fn filter_reolink_unsupported_sections(plan: &mut ReolinkPlan, supported: &[&'static str]) {
    let sections = std::mem::take(&mut plan.sections);
    let mut kept = Vec::with_capacity(sections.len());
    for section in sections {
        if supported.contains(&section.as_str()) {
            kept.push(section);
        } else {
            plan.diff_after.remove(&section);
            clear_reolink_section(plan, &section);
            plan.unsupported.push(section);
        }
    }
    plan.sections = kept;
}

fn clear_reolink_section(plan: &mut ReolinkPlan, section: &str) {
    match section {
        "encoder" => {
            plan.encoder_request = None;
            plan.encoder_payload = None;
        }
        "imaging" => {
            plan.imaging_image = None;
            plan.imaging_isp = None;
        }
        "lighting" => {
            plan.ir_mode = None;
            plan.white_led = None;
        }
        "motion" => {
            plan.motion_enabled = None;
            plan.motion_sensitivity = None;
            plan.ai_people_sensitivity = None;
            plan.ai_vehicle_sensitivity = None;
        }
        "osd" => plan.osd_name = None,
        "time" => plan.ntp = None,
        "ptz" => plan.ptz_guard = None,
        _ => {}
    }
}

fn validate_reolink_plan(
    requested: &Map<String, Value>,
    max_md_sensitivity: u32,
) -> Result<ReolinkPlan, ControlCommandError> {
    let mut plan = ReolinkPlan::default();
    for (section, value) in requested {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "encoder" => parse_reolink_encoder_update(obj, &mut plan)?,
            "imaging" => parse_reolink_imaging_update(obj, &mut plan)?,
            "lighting" => parse_reolink_lighting_update(obj, &mut plan)?,
            "motion" => parse_reolink_motion_update(obj, max_md_sensitivity, &mut plan)?,
            "osd" => parse_reolink_osd_update(obj, &mut plan)?,
            "time" => parse_reolink_time_update(obj, &mut plan)?,
            "ptz" => parse_reolink_ptz_update(obj, &mut plan)?,
            _ => plan.unsupported.push(section.clone()),
        }
    }
    Ok(plan)
}

fn bcudp_section_diff_map(snapshot: &DeviceSnapshot, sections: &[String]) -> Map<String, Value> {
    let mut map = Map::new();
    for section in sections {
        if let Some(value) = snapshot.settings.get(section) {
            map.insert(section.clone(), value.clone());
        }
    }
    map
}

fn bcudp_partial_write_error(err: crate::reolink::BaichuanMotionUpdateError) -> PartialWriteError {
    PartialWriteError::at_section(
        err.applied_steps,
        "motion",
        unavailable(&format!(
            "Reolink BCUDP motion update failed: {}",
            err.source
        )),
    )
}

fn update_reolink_bcudp_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: Option<&crate::shutdown::Shutdown>,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let mut plan = validate_reolink_plan(requested, REOLINK_AI_SENSITIVITY_MAX)
        .map_err(PartialWriteError::from_error)?;
    filter_reolink_unsupported_sections(&mut plan, &["motion"]);
    if dry_run {
        let before = read_reolink_bcudp_settings(camera, battery_wake, shutdown, deadline)
            .map_err(PartialWriteError::from_error)?;
        let diff_before = bcudp_section_diff_map(&before, &plan.sections);
        return Ok(UpdateOutcome {
            validated: !plan.sections.is_empty(),
            diff_before,
            diff_after: plan.diff_after,
            unsupported: plan.unsupported,
            applied_sections: plan.sections,
            verified_settings: Map::new(),
            warnings: Vec::new(),
            restart_or_reconnect_expected: false,
        });
    }
    if plan.sections.is_empty() {
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable on this Reolink BCUDP camera",
        )));
    }
    let patch = baichuan_motion_patch_from_plan(&plan);
    let options =
        baichuan_probe_options(camera, deadline).map_err(PartialWriteError::from_error)?;
    let fallback_shutdown = shutdown.is_none().then(crate::shutdown::Shutdown::new);
    let shutdown_ref = shutdown
        .or(fallback_shutdown.as_ref())
        .expect("fallback shutdown initialized when caller shutdown is None");
    let (before_raw, updated_raw) = crate::reolink::apply_baichuan_motion_single_session(
        &options,
        &patch,
        battery_wake,
        shutdown_ref,
    )
    .map_err(bcudp_partial_write_error)?;
    let before = bcudp_settings_to_snapshot(&before_raw);
    let after = bcudp_settings_to_snapshot(&updated_raw);
    let diff_before = bcudp_section_diff_map(&before, &plan.sections);
    let diff_after = bcudp_section_diff_map(&after, &plan.sections);
    let (verified, warnings) = collect_verified_sections(Ok(after), &plan.sections);
    Ok(UpdateOutcome {
        validated: true,
        diff_before,
        diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified,
        warnings,
        restart_or_reconnect_expected: false,
    })
}

fn parse_reolink_encoder_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "stream",
            "gov_length",
            "keyframe_interval_secs",
            "keyframe_interval",
        ],
        "encoder",
    )?;
    let stream = match optional_enum_str(obj, "stream", &["main", "sub", "all"])?.as_deref() {
        Some("main") => ReolinkStreamTarget::Main,
        Some("sub") => ReolinkStreamTarget::Sub,
        None | Some("all") => ReolinkStreamTarget::All,
        Some(_) => unreachable!("validated stream enum"),
    };
    let spec = parse_keyframe_spec(obj, REOLINK_GOP_MAX)?.ok_or_else(|| {
        invalid(
            "encoder update must specify keyframe_interval, keyframe_interval_secs, or gov_length",
        )
    })?;
    plan.encoder_request = Some(ReolinkEncoderRequest { stream, spec });
    plan.sections.push("encoder".to_owned());
    Ok(())
}

fn prepare_reolink_encoder_plan(
    enc_state: Option<&ReolinkEncState>,
    req: ReolinkEncoderRequest,
    plan: &mut ReolinkPlan,
    diff_before: &mut Map<String, Value>,
) -> Result<(), ControlCommandError> {
    let Some(state) = enc_state else {
        drop_unsupported_reolink_encoder(plan, diff_before);
        return Ok(());
    };
    let mut next_enc = state.raw_enc.clone();
    let targets = match req.stream {
        ReolinkStreamTarget::Main => vec![("mainStream", state.main_gop_range)],
        ReolinkStreamTarget::Sub => vec![("subStream", state.sub_gop_range)],
        ReolinkStreamTarget::All => vec![
            ("mainStream", state.main_gop_range),
            ("subStream", state.sub_gop_range),
        ],
    };
    let (mut before_streams, mut after_streams, mut updated_any) = (Map::new(), Map::new(), false);
    for (key, gop_range) in targets {
        let Some(stream_obj) = next_enc.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        let current_gop = stream_obj.get("gop").and_then(Value::as_u64);
        if current_gop.is_none() && gop_range.is_none() {
            continue;
        }
        updated_any = true;
        let target_gop = resolve_reolink_target_gop(key, req.spec, gop_range)?;
        let range_json = gop_range.map(|r| json!([r.min, r.max]));
        before_streams.insert(
            key.to_owned(),
            json!({ "gov_length": current_gop, "gov_length_range": range_json }),
        );
        after_streams.insert(
            key.to_owned(),
            json!({ "gov_length": target_gop, "gov_length_range": range_json }),
        );
        stream_obj.insert("gop".to_owned(), json!(target_gop));
    }
    if !updated_any {
        drop_unsupported_reolink_encoder(plan, diff_before);
        return Ok(());
    }
    diff_before.insert("encoder".to_owned(), json!({ "streams": before_streams }));
    plan.diff_after
        .insert("encoder".to_owned(), json!({ "streams": after_streams }));
    if next_enc != state.raw_enc {
        plan.encoder_payload = Some(next_enc);
    }
    Ok(())
}

fn resolve_reolink_target_gop(
    stream_name: &str,
    spec: KeyframeSpec,
    range: Option<ReolinkGopRange>,
) -> Result<u32, ControlCommandError> {
    let (min, max) = range.map_or((1, KEYFRAME_INTERVAL_SECS_MAX), |r| (r.min, r.max));
    match spec {
        KeyframeSpec::Lowest => Ok(1u32.clamp(min, max)),
        KeyframeSpec::IntervalSecs(secs) => Ok(secs.clamp(min, max)),
        KeyframeSpec::GovLength(gov) if (min..=max).contains(&gov) => Ok(gov),
        KeyframeSpec::GovLength(_) => Err(invalid(&format!(
            "encoder.gov_length for {stream_name} must be within range {min}..={max}"
        ))),
    }
}

fn drop_unsupported_reolink_encoder(plan: &mut ReolinkPlan, diff_before: &mut Map<String, Value>) {
    plan.sections.retain(|section| section != "encoder");
    diff_before.remove("encoder");
    plan.diff_after.remove("encoder");
    clear_reolink_section(plan, "encoder");
    plan.unsupported.push("encoder".to_owned());
}

fn parse_reolink_imaging_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "brightness",
            "contrast",
            "saturation",
            "sharpness",
            "day_night",
            "hdr",
            "exposure",
            "back_light",
        ],
        "imaging",
    )?;
    let brightness = optional_u32_range(obj, "brightness", 0, REOLINK_IMAGE_VALUE_MAX)?;
    let contrast = optional_u32_range(obj, "contrast", 0, REOLINK_IMAGE_VALUE_MAX)?;
    let saturation = optional_u32_range(obj, "saturation", 0, REOLINK_IMAGE_VALUE_MAX)?;
    let sharpness = optional_u32_range(obj, "sharpness", 0, REOLINK_IMAGE_VALUE_MAX)?;
    let day_night = optional_enum_str(obj, "day_night", &["Auto", "Color", "Black&White"])?;
    let hdr = optional_u32_range(obj, "hdr", 0, 2)?;
    let exposure = optional_printable_str(obj, "exposure", 32)?;
    let back_light = optional_printable_str(obj, "back_light", 32)?;
    if brightness.is_none()
        && contrast.is_none()
        && saturation.is_none()
        && sharpness.is_none()
        && day_night.is_none()
        && hdr.is_none()
        && exposure.is_none()
        && back_light.is_none()
    {
        return Err(invalid(
            "imaging update must specify at least one supported field",
        ));
    }
    if brightness.is_some() || contrast.is_some() || saturation.is_some() || sharpness.is_some() {
        plan.imaging_image = Some(ReolinkImageUpdate {
            brightness,
            contrast,
            saturation,
            sharpness,
        });
    }
    if day_night.is_some() || hdr.is_some() || exposure.is_some() || back_light.is_some() {
        plan.imaging_isp = Some(ReolinkIspUpdate {
            day_night,
            hdr,
            exposure,
            back_light,
        });
    }
    plan.sections.push("imaging".to_owned());
    plan.diff_after
        .insert("imaging".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn parse_reolink_lighting_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["ir_mode", "white_led"], "lighting")?;
    if let Some(mode) = optional_printable_str(obj, "ir_mode", 16)? {
        plan.ir_mode = Some(match mode.to_ascii_lowercase().as_str() {
            "auto" => IrCutMode::Auto,
            "on" => IrCutMode::On,
            "off" => IrCutMode::Off,
            _ => return Err(invalid("lighting.ir_mode must be auto, on, or off")),
        });
    }
    if let Some(led_value) = obj.get("white_led").filter(|value| !value.is_null()) {
        let led = led_value
            .as_object()
            .ok_or_else(|| invalid("lighting.white_led must be a JSON object"))?;
        reject_unknown_keys(led, &["state", "brightness", "mode"], "lighting.white_led")?;
        let state = optional_u32_range(led, "state", 0, 1)?
            .ok_or_else(|| invalid("lighting.white_led.state must be 0 or 1"))?;
        let bright = optional_u32_range(led, "brightness", 0, 100)?;
        let mode = optional_u32_range(led, "mode", 0, 3)?;
        plan.white_led = Some((state, bright, mode));
    }
    if plan.ir_mode.is_none() && plan.white_led.is_none() {
        return Err(invalid("lighting update must specify ir_mode or white_led"));
    }
    plan.sections.push("lighting".to_owned());
    plan.diff_after
        .insert("lighting".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn parse_reolink_motion_update(
    obj: &Map<String, Value>,
    max_md_sensitivity: u32,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "enabled",
            "sensitivity",
            "ai_people_sensitivity",
            "ai_vehicle_sensitivity",
            "detections",
        ],
        "motion",
    )?;
    let mut motion_enabled = optional_bool(obj, "enabled")?;
    for (kind, flag) in parse_canonical_detections_patch(obj)? {
        if kind == "motion" {
            motion_enabled = Some(motion_enabled.unwrap_or(flag));
        } else {
            plan.unsupported.push("motion".to_owned());
            return Ok(());
        }
    }
    plan.motion_enabled = motion_enabled;
    plan.motion_sensitivity = optional_u32_range(obj, "sensitivity", 0, max_md_sensitivity)?;
    plan.ai_people_sensitivity =
        optional_u32_range(obj, "ai_people_sensitivity", 0, REOLINK_AI_SENSITIVITY_MAX)?;
    plan.ai_vehicle_sensitivity =
        optional_u32_range(obj, "ai_vehicle_sensitivity", 0, REOLINK_AI_SENSITIVITY_MAX)?;
    if plan.motion_enabled.is_none()
        && plan.motion_sensitivity.is_none()
        && plan.ai_people_sensitivity.is_none()
        && plan.ai_vehicle_sensitivity.is_none()
    {
        return Err(invalid(
            "motion update must specify at least one supported field",
        ));
    }
    plan.sections.push("motion".to_owned());
    plan.diff_after
        .insert("motion".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn parse_reolink_osd_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["channel_name"], "osd")?;
    let name = optional_printable_str(obj, "channel_name", REOLINK_OSD_CHARS_MAX)?
        .ok_or_else(|| invalid("osd.channel_name is required"))?;
    plan.osd_name = Some(name);
    plan.sections.push("osd".to_owned());
    plan.diff_after
        .insert("osd".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn parse_reolink_time_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["ntp_server", "ntp_port"], "time")?;
    let server = optional_printable_str(obj, "ntp_server", 128)?
        .ok_or_else(|| invalid("time.ntp_server is required"))?;
    if server.chars().any(char::is_whitespace) {
        return Err(invalid("time.ntp_server must not contain whitespace"));
    }
    let port = optional_u32_range(obj, "ntp_port", 1, u32::from(u16::MAX))?
        .map_or(123, |value| u16::try_from(value).unwrap_or(123));
    plan.ntp = Some((server, port));
    plan.sections.push("time".to_owned());
    plan.diff_after
        .insert("time".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn parse_reolink_ptz_update(
    obj: &Map<String, Value>,
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["guard_enabled", "guard_preset_cmd"], "ptz")?;
    let enable = optional_bool(obj, "guard_enabled")?
        .ok_or_else(|| invalid("ptz.guard_enabled is required"))?;
    let preset_cmd = optional_printable_str(obj, "guard_preset_cmd", 32)?;
    plan.ptz_guard = Some((enable, preset_cmd));
    plan.sections.push("ptz".to_owned());
    plan.diff_after
        .insert("ptz".to_owned(), Value::Object(obj.clone()));
    Ok(())
}

fn record_applied_section(applied: &mut Vec<String>, section: &str) {
    if !applied.iter().any(|entry| entry == section) {
        applied.push(section.to_owned());
    }
}

fn apply_reolink_plan(
    client: &ReolinkClient,
    plan: &ReolinkPlan,
    deadline: Instant,
) -> Result<(), PartialWriteError> {
    let mut applied = Vec::new();
    if let Some(enc) = &plan.encoder_payload {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "encoder", err))?;
        client.set_enc_raw(enc.clone()).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "encoder",
                unavailable("Reolink SetEnc failed"),
            )
        })?;
        record_applied_section(&mut applied, "encoder");
    }
    if let Some(img) = &plan.imaging_image {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "imaging", err))?;
        client
            .set_image(
                0,
                img.brightness,
                img.contrast,
                img.saturation,
                img.sharpness,
            )
            .map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "imaging",
                    unavailable("Reolink SetImage failed"),
                )
            })?;
        record_applied_section(&mut applied, "imaging");
    }
    if let Some(isp) = &plan.imaging_isp {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "imaging", err))?;
        client
            .set_isp(
                0,
                isp.day_night.as_deref(),
                isp.hdr,
                isp.exposure.as_deref(),
                isp.back_light.as_deref(),
            )
            .map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "imaging",
                    unavailable("Reolink SetIsp failed"),
                )
            })?;
        record_applied_section(&mut applied, "imaging");
    }
    apply_reolink_lighting(client, plan, deadline, &mut applied)?;
    apply_reolink_tail_plan(client, plan, deadline, &mut applied)
}

fn apply_reolink_lighting(
    client: &ReolinkClient,
    plan: &ReolinkPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    if let Some(mode) = plan.ir_mode.clone() {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "lighting", err))?;
        client.set_ir_lights(0, mode).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "lighting",
                unavailable("Reolink SetIrLights failed"),
            )
        })?;
        record_applied_section(applied, "lighting");
    }
    if let Some((state, bright, mode)) = plan.white_led {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "lighting", err))?;
        client.set_white_led(0, state, bright, mode).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "lighting",
                unavailable("Reolink SetWhiteLed failed"),
            )
        })?;
        record_applied_section(applied, "lighting");
    }
    Ok(())
}

fn apply_reolink_tail_plan(
    client: &ReolinkClient,
    plan: &ReolinkPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    apply_reolink_motion(client, plan, deadline, applied)?;
    if let Some(name) = &plan.osd_name {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "osd", err))?;
        client.set_osd(0, name).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "osd",
                unavailable("Reolink SetOsd failed"),
            )
        })?;
        record_applied_section(applied, "osd");
    }
    if let Some((server, port)) = &plan.ntp {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "time", err))?;
        client.set_ntp(server, *port).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "time",
                unavailable("Reolink SetNtp failed"),
            )
        })?;
        record_applied_section(applied, "time");
    }
    if let Some((enable, cmd)) = &plan.ptz_guard {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "ptz", err))?;
        client
            .set_ptz_guard(0, *enable, cmd.as_deref())
            .map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "ptz",
                    unavailable("Reolink SetPtzGuard failed"),
                )
            })?;
        record_applied_section(applied, "ptz");
    }
    Ok(())
}

fn apply_reolink_motion(
    client: &ReolinkClient,
    plan: &ReolinkPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    if let Some(enabled) = plan.motion_enabled {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        client.set_alarm(0, enabled).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable("Reolink SetAlarm failed"),
            )
        })?;
        record_applied_section(applied, "motion");
    }
    if let Some(sensitivity) = plan.motion_sensitivity {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        client.set_md_alarm(0, sensitivity).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable("Reolink SetMdAlarm failed"),
            )
        })?;
        record_applied_section(applied, "motion");
    }
    if let Some(sensitivity) = plan.ai_people_sensitivity {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        client.set_ai_alarm(0, "people", sensitivity).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable("Reolink SetAiAlarm people failed"),
            )
        })?;
        record_applied_section(applied, "motion");
    }
    if let Some(sensitivity) = plan.ai_vehicle_sensitivity {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        client
            .set_ai_alarm(0, "vehicle", sensitivity)
            .map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "motion",
                    unavailable("Reolink SetAiAlarm vehicle failed"),
                )
            })?;
        record_applied_section(applied, "motion");
    }
    Ok(())
}

fn open_isapi_client(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<(::isapi::blocking::Client, crate::isapi::Route), ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    let route = crate::isapi::Route::for_control(
        &camera.configuration,
        camera.info.ports.http,
        camera.info.manufacturer.as_deref(),
    )
    .ok_or_else(|| unavailable("Hikvision ISAPI route is unavailable for this camera"))?;
    let (https_port, allow_fallback) =
        https_candidate_port(camera.configuration.http_port, camera.info.ports.https);
    if let Some(port) = https_port {
        let origin = format!("https://{}", SocketAddr::new(camera.configuration.ip, port));
        let mut client = ::isapi::blocking::Client::builder(
            &origin,
            ::isapi::Credentials::new(
                camera.configuration.username.clone(),
                camera.configuration.password.clone(),
            ),
        )
        .allow_self_signed_tls(true)
        .build()
        .map_err(|_| unavailable("Hikvision ISAPI HTTPS client could not be initialized"))?;
        let probe_deadline = deadline.min(Instant::now() + HTTPS_PROBE_TIMEOUT);
        match ::isapi::management::DeviceInfo::query()
            .and_then(|query| client.query_until(&query, probe_deadline))
        {
            Ok(_) => return Ok((client, route)),
            Err(err) if err.is_authentication() => {
                return Err(unavailable("Hikvision ISAPI authentication failed"));
            }
            Err(err) if err.is_not_activated() => {
                return Err(unavailable("Hikvision ISAPI camera is not activated"));
            }
            Err(err) if err.is_transport() && allow_fallback => {
                tracing::debug!(
                    ip = %camera.configuration.ip,
                    port,
                    "ISAPI HTTPS probe failed; falling back to HTTP"
                );
            }
            Err(err) if err.is_transport() => {
                let _ = remaining_timeout(deadline)?;
                return Err(unavailable("Hikvision ISAPI HTTPS connection failed"));
            }
            Err(_) => return Ok((client, route)),
        }
    }
    let client = ::isapi::blocking::Client::new(
        &route.origin,
        ::isapi::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )
    .map_err(|_| unavailable("Hikvision ISAPI client could not be initialized"))?;
    Ok((client, route))
}

fn read_isapi_settings(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let (mut client, route) = open_isapi_client(camera, deadline)?;
    read_isapi_snapshot(&mut client, route.channel, deadline)
}

fn read_isapi_snapshot(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let _ = remaining_timeout(deadline)?;
    if let Ok(query) = Stream::list()
        && let Ok(streams) = client.query_until(&query, deadline)
    {
        supported.push("encoder");
        let mut items = Vec::with_capacity(streams.len().min(ISAPI_STREAMS_MAX));
        for stream in streams.iter().take(ISAPI_STREAMS_MAX) {
            let gov_range = read_isapi_stream_gov_range(client, stream.id(), deadline);
            items.push(isapi_stream_json(stream, gov_range.map(|(a, b)| [a, b])));
        }
        settings.insert(
            "encoder".to_owned(),
            json!({
                "streams": items,
                "ranges": {
                    "width": [1, ISAPI_DIMENSION_MAX],
                    "height": [1, ISAPI_DIMENSION_MAX],
                    "bitrate_kbps": [1, ISAPI_BITRATE_KBPS_MAX],
                    "frame_rate_hundredths": [1, ISAPI_FRAME_RATE_HUNDREDTHS_MAX],
                    "gov_length": [1, ISAPI_GOV_LENGTH_MAX],
                },
            }),
        );
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(motion) = read_isapi_motion(client, channel, deadline) {
        supported.push("motion");
        settings.insert("motion".to_owned(), motion);
    }
    let _ = remaining_timeout(deadline)?;
    if let Ok(query) = Time::query()
        && let Ok(time) = client.query_until(&query, deadline)
    {
        supported.push("time");
        settings.insert("time".to_owned(), isapi_time_json(&time));
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(ptz) = read_isapi_ptz(client, channel, deadline) {
        supported.push("ptz");
        settings.insert("ptz".to_owned(), ptz);
    }
    Ok(DeviceSnapshot {
        protocol: CameraProtocol::Isapi,
        supported_sections: supported,
        settings,
    })
}

fn read_isapi_stream_gov_range(
    client: &mut ::isapi::blocking::Client,
    stream_id: u32,
    deadline: Instant,
) -> Option<(u32, u32)> {
    if Instant::now() >= deadline {
        return None;
    }
    let query = Capabilities::query(Endpoint::Stream(stream_id)).ok()?;
    let caps = client.query_until(&query, deadline).ok()?;
    let field = caps.field(&["Video", "GovLength"]).ok().flatten()?;
    let min = field.minimum().and_then(|v| u32::try_from(v).ok())?;
    let max = field.maximum().and_then(|v| u32::try_from(v).ok())?;
    ((1..=ISAPI_GOV_LENGTH_MAX).contains(&min) && min <= max)
        .then_some((min, max.min(ISAPI_GOV_LENGTH_MAX)))
}

fn isapi_stream_json(stream: &Stream, gov_range: Option<[u32; 2]>) -> Value {
    let doc = stream.document();
    json!({
        "id": stream.id(),
        "codec": isapi_doc_field(doc, &["Video", "videoCodecType"]),
        "width": isapi_doc_u32(doc, &["Video", "videoResolutionWidth"]),
        "height": isapi_doc_u32(doc, &["Video", "videoResolutionHeight"]),
        "bitrate_kbps": isapi_doc_u32(doc, &["Video", "constantBitRate"]),
        "frame_rate_hundredths": stream.frame_rate_hundredths().ok().flatten(),
        "gov_length": stream.gov_length().ok().flatten(),
        "key_frame_interval_ms": stream.key_frame_interval_ms().ok().flatten(),
        "gov_length_range": gov_range,
    })
}

fn isapi_doc_u32(doc: &::isapi::Document, path: &[&str]) -> Option<u32> {
    isapi_doc_field(doc, path)?.parse::<u32>().ok()
}

fn isapi_doc_field(doc: &::isapi::Document, path: &[&str]) -> Option<String> {
    let serialized = serde_json::to_value(doc).ok()?;
    let mut node = serialized.get("content")?.get("Xml")?;
    for segment in path {
        let children = node.get("content")?.as_array()?;
        node = children.iter().find_map(|item| {
            let elem = item.get("Element")?;
            let name = elem.get("name")?.as_str()?;
            let local = name.rsplit(':').next().unwrap_or(name);
            (local == *segment).then_some(elem)
        })?;
    }
    let mut text = String::new();
    for item in node.get("content")?.as_array()? {
        if let Some(part) = item.get("Text").and_then(Value::as_str) {
            text.push_str(part);
        }
    }
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn isapi_motion_grid_json(grid: MotionGrid) -> Value {
    json!({
        "rows": grid.rows(),
        "columns": grid.columns(),
        "active_cells": grid.active_cells(),
        "total_cells": grid.total_cells(),
        "coverage_percent": (grid.coverage_percent() * 10.0).round() / 10.0,
    })
}

fn read_isapi_motion(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    deadline: Instant,
) -> Option<Value> {
    let motion = Motion::query(channel)
        .ok()
        .and_then(|query| client.query_until(&query, deadline).ok());
    let trigger = if Instant::now() < deadline {
        EventTrigger::vmd(channel)
            .ok()
            .and_then(|query| client.query_until(&query, deadline).ok())
    } else {
        None
    };
    let mut rules = Map::new();
    for (label, kind) in [
        ("line", RuleKind::Line),
        ("field", RuleKind::Field),
        ("region_entrance", RuleKind::RegionEntrance),
        ("region_exit", RuleKind::RegionExit),
    ] {
        if Instant::now() >= deadline {
            break;
        }
        if let Ok(query) = Rule::query(kind, channel)
            && let Ok(rule) = client.query_until(&query, deadline)
        {
            rules.insert(label.to_owned(), Value::Bool(rule.enabled()));
        }
    }
    if motion.is_none() && trigger.is_none() && rules.is_empty() {
        return None;
    }
    let target_types = motion.as_ref().and_then(Motion::target_types);
    let target_entry = |token: &str| {
        target_types.map_or((false, false, None), |items| {
            (true, true, Some(items.iter().any(|t| t == token)))
        })
    };
    let rule_entry = |name: &str| {
        rules
            .get(name)
            .and_then(Value::as_bool)
            .map_or((false, false, None), |flag| (true, true, Some(flag)))
    };
    let detections = canonical_detections_map(&[
        (
            "motion",
            (
                motion.is_some(),
                motion.is_some(),
                motion.as_ref().map(Motion::enabled),
            ),
        ),
        ("person", target_entry("human")),
        ("vehicle", target_entry("vehicle")),
        ("line_crossing", rule_entry("line")),
        ("intrusion", rule_entry("field")),
    ]);
    Some(json!({
        "enabled": motion.as_ref().map(Motion::enabled),
        "sensitivity": motion.as_ref().and_then(Motion::sensitivity),
        "target_types": target_types,
        "grid": motion.as_ref().and_then(Motion::grid).map(isapi_motion_grid_json),
        "notify_surveillance_center": trigger.as_ref().map(EventTrigger::notifies_center),
        "rules": Value::Object(rules),
        "ranges": { "sensitivity": [0, ISAPI_SENSITIVITY_MAX] },
        "detections": detections,
    }))
}

fn isapi_time_json(time: &Time) -> Value {
    json!({
        "mode": match time.mode() {
            TimeMode::Manual => "manual",
            TimeMode::Ntp => "ntp",
        },
        "local_time": time.local_time(),
        "zone": time.zone(),
    })
}

fn read_isapi_ptz(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    deadline: Instant,
) -> Option<Value> {
    let presets = Preset::list(channel)
        .ok()
        .and_then(|query| client.query_until(&query, deadline).ok());
    let caps = PtzCapabilities::query(channel)
        .ok()
        .and_then(|query| client.query_until(&query, deadline).ok());
    if presets.is_none() && caps.is_none() {
        return None;
    }
    let preset_list = presets
        .unwrap_or_default()
        .into_iter()
        .map(|preset| json!({ "id": preset.id(), "name": preset.name() }))
        .collect::<Vec<_>>();
    Some(json!({
        "presets": preset_list,
        "pan_range": caps.as_ref().and_then(PtzCapabilities::pan_range),
        "tilt_range": caps.as_ref().and_then(PtzCapabilities::tilt_range),
        "zoom_range": caps.as_ref().and_then(PtzCapabilities::zoom_range),
    }))
}

#[derive(Default)]
struct IsapiPlan {
    streams: Vec<Stream>,
    motion: Option<Motion>,
    event_trigger: Option<EventTrigger>,
    rules: Vec<(RuleKind, Rule)>,
    time: Option<Time>,
    preset: Option<Preset>,
    sections: Vec<String>,
    unsupported: Vec<String>,
    diff_before: Map<String, Value>,
    diff_after: Map<String, Value>,
    restart_expected: bool,
}

fn update_isapi_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let (mut client, route) =
        open_isapi_client(camera, deadline).map_err(PartialWriteError::from_error)?;
    let plan = build_isapi_plan(&mut client, route.channel, requested, deadline)
        .map_err(PartialWriteError::from_error)?;
    if dry_run {
        return Ok(UpdateOutcome {
            validated: !plan.sections.is_empty(),
            diff_before: plan.diff_before,
            diff_after: plan.diff_after,
            unsupported: plan.unsupported,
            applied_sections: plan.sections,
            verified_settings: Map::new(),
            warnings: Vec::new(),
            restart_or_reconnect_expected: plan.restart_expected,
        });
    }
    if plan.sections.is_empty() {
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable on this ISAPI camera",
        )));
    }
    let reboot_required = apply_isapi_plan(&mut client, route.channel, &plan, deadline)?;
    let (verified_map, warnings) = collect_verified_sections(
        read_isapi_snapshot(&mut client, route.channel, deadline),
        &plan.sections,
    );
    Ok(UpdateOutcome {
        validated: true,
        diff_before: plan.diff_before,
        diff_after: plan.diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified_map,
        warnings,
        restart_or_reconnect_expected: plan.restart_expected || reboot_required,
    })
}

fn build_isapi_plan(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    requested: &Map<String, Value>,
    deadline: Instant,
) -> Result<IsapiPlan, ControlCommandError> {
    let mut plan = IsapiPlan::default();
    for (section, value) in requested {
        let _ = remaining_timeout(deadline)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "encoder" => plan_isapi_encoder(client, channel, obj, &mut plan, deadline)?,
            "motion" => plan_isapi_motion(client, channel, obj, &mut plan, deadline)?,
            "time" => plan_isapi_time(client, obj, &mut plan, deadline)?,
            "ptz" => plan_isapi_ptz(client, channel, obj, &mut plan, deadline)?,
            _ => plan.unsupported.push(section.clone()),
        }
    }
    Ok(plan)
}

struct IsapiVideoPatch {
    width: Option<u32>,
    height: Option<u32>,
    bitrate_kbps: Option<u32>,
    frame_rate_hundredths: Option<u32>,
}

impl IsapiVideoPatch {
    const fn is_empty(&self) -> bool {
        self.width.is_none()
            && self.height.is_none()
            && self.bitrate_kbps.is_none()
            && self.frame_rate_hundredths.is_none()
    }
}

struct IsapiEncoderRequest {
    explicit_stream_id: Option<u32>,
    video: IsapiVideoPatch,
    keyframe_spec: Option<KeyframeSpec>,
}

fn parse_isapi_encoder_request(
    obj: &Map<String, Value>,
) -> Result<IsapiEncoderRequest, ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "stream_id",
            "width",
            "height",
            "bitrate_kbps",
            "frame_rate_hundredths",
            "gov_length",
            "keyframe_interval_secs",
            "keyframe_interval",
        ],
        "encoder",
    )?;
    let req = IsapiEncoderRequest {
        explicit_stream_id: optional_u32_range(obj, "stream_id", 1, 99_999)?,
        video: IsapiVideoPatch {
            width: optional_u32_range(obj, "width", 1, ISAPI_DIMENSION_MAX)?,
            height: optional_u32_range(obj, "height", 1, ISAPI_DIMENSION_MAX)?,
            bitrate_kbps: optional_u32_range(obj, "bitrate_kbps", 1, ISAPI_BITRATE_KBPS_MAX)?,
            frame_rate_hundredths: optional_u32_range(
                obj,
                "frame_rate_hundredths",
                1,
                ISAPI_FRAME_RATE_HUNDREDTHS_MAX,
            )?,
        },
        keyframe_spec: parse_keyframe_spec(obj, ISAPI_GOV_LENGTH_MAX)?,
    };
    if req.video.is_empty() && req.keyframe_spec.is_none() {
        return Err(invalid(
            "encoder update must specify video or keyframe settings",
        ));
    }
    Ok(req)
}

fn plan_isapi_encoder(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let req = parse_isapi_encoder_request(obj)?;
    let single_mode = req.explicit_stream_id.is_some() || !req.video.is_empty();
    let single_id = single_mode.then(|| {
        req.explicit_stream_id
            .unwrap_or_else(|| channel.saturating_mul(100).saturating_add(1))
    });
    let targets = load_isapi_target_streams(client, channel, single_id, deadline)?;
    let (before_items, after_items) = plan_isapi_stream_updates(
        client,
        &targets,
        &req.video,
        req.keyframe_spec,
        single_mode,
        plan,
        deadline,
    )?;
    if before_items.is_empty() {
        plan.unsupported.push("encoder".to_owned());
        return Ok(());
    }
    let (before, after) = if single_mode {
        (
            before_items.into_iter().next().unwrap_or(Value::Null),
            after_items.into_iter().next().unwrap_or(Value::Null),
        )
    } else {
        (
            json!({ "streams": before_items }),
            json!({ "streams": after_items }),
        )
    };
    plan.diff_before.insert("encoder".to_owned(), before);
    plan.diff_after.insert("encoder".to_owned(), after);
    plan.sections.push("encoder".to_owned());
    Ok(())
}

fn is_isapi_non_gop_stream(stream: &Stream, gov_range: Option<(u32, u32)>) -> bool {
    let is_jpeg = isapi_doc_field(stream.document(), &["Video", "videoCodecType"])
        .is_some_and(|codec| codec.to_ascii_uppercase().contains("JPEG"));
    is_jpeg && stream.gov_length().ok().flatten().is_none() && gov_range.is_none()
}

fn plan_isapi_stream_updates(
    client: &mut ::isapi::blocking::Client,
    targets: &[Stream],
    video: &IsapiVideoPatch,
    keyframe_spec: Option<KeyframeSpec>,
    single_mode: bool,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(Vec<Value>, Vec<Value>), ControlCommandError> {
    let (mut before_items, mut after_items) = (
        Vec::with_capacity(targets.len()),
        Vec::with_capacity(targets.len()),
    );
    for current_src in targets {
        let mut current = current_src.clone();
        let gov_range = read_isapi_stream_gov_range(client, current.id(), deadline);
        if keyframe_spec.is_some() && is_isapi_non_gop_stream(&current, gov_range) {
            if !single_mode && video.is_empty() {
                continue;
            }
            if video.is_empty() {
                return Ok((Vec::new(), Vec::new()));
            }
            return Err(invalid(
                "ISAPI stream does not support gov_length or keyframe interval",
            ));
        }
        let range_pair = gov_range.map(|(a, b)| [a, b]);
        before_items.push(isapi_stream_json(&current, range_pair));
        let original_doc = current.document().clone();
        if !video.is_empty() {
            apply_isapi_video_fields(&mut current, video)?;
        }
        if let Some(spec) = keyframe_spec {
            let target_gov = compute_isapi_target_gov(
                spec,
                current.frame_rate_hundredths().ok().flatten(),
                gov_range,
            )?;
            current
                .set_gov_length(target_gov)
                .map_err(|_| invalid("encoder.gov_length is out of ISAPI range"))?;
        }
        after_items.push(isapi_stream_json(&current, range_pair));
        if current.document() != &original_doc {
            plan.restart_expected = true;
            plan.streams.push(current);
        }
    }
    Ok((before_items, after_items))
}

fn load_isapi_target_streams(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    single_stream_id: Option<u32>,
    deadline: Instant,
) -> Result<Vec<Stream>, ControlCommandError> {
    if let Some(stream_id) = single_stream_id {
        let query =
            Stream::query(stream_id).map_err(|_| invalid("encoder.stream_id is invalid"))?;
        let current = client
            .query_until(&query, deadline)
            .map_err(|_| unavailable("ISAPI stream query failed"))?;
        return Ok(vec![current]);
    }
    let list_query = Stream::list().map_err(|_| invalid("ISAPI stream list query is invalid"))?;
    let all_streams = client
        .query_until(&list_query, deadline)
        .map_err(|_| unavailable("ISAPI stream list query failed"))?;
    let mut matching: Vec<Stream> = all_streams
        .iter()
        .filter(|stream| stream.id() / 100 == channel)
        .take(ISAPI_STREAMS_MAX)
        .cloned()
        .collect();
    if matching.is_empty() && channel == 1 && all_streams.iter().all(|stream| stream.id() < 100) {
        matching = all_streams.into_iter().take(ISAPI_STREAMS_MAX).collect();
    }
    if matching.is_empty() {
        return Err(unavailable("no ISAPI streaming channels reported"));
    }
    Ok(matching)
}

fn apply_isapi_video_fields(
    current: &mut Stream,
    video: &IsapiVideoPatch,
) -> Result<(), ControlCommandError> {
    let width = video
        .width
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "videoResolutionWidth"]))
        .ok_or_else(|| invalid("encoder.width is required"))?;
    let height = video
        .height
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "videoResolutionHeight"]))
        .ok_or_else(|| invalid("encoder.height is required"))?;
    let bitrate = video
        .bitrate_kbps
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "constantBitRate"]))
        .ok_or_else(|| invalid("encoder.bitrate_kbps is required"))?;
    let fps = video
        .frame_rate_hundredths
        .or_else(|| current.frame_rate_hundredths().ok().flatten())
        .ok_or_else(|| invalid("encoder.frame_rate_hundredths is required"))?;
    current
        .set_video(width, height, bitrate, fps)
        .map_err(|_| invalid("encoder parameters are out of ISAPI range"))
}

fn compute_isapi_target_gov(
    spec: KeyframeSpec,
    fps_hundredths: Option<u32>,
    gov_range: Option<(u32, u32)>,
) -> Result<u32, ControlCommandError> {
    let (min, max) = gov_range.unwrap_or((1, ISAPI_GOV_LENGTH_MAX));
    let secs = match spec {
        KeyframeSpec::GovLength(gov) if (min..=max).contains(&gov) => return Ok(gov),
        KeyframeSpec::GovLength(_) => {
            return Err(invalid(&format!(
                "encoder.gov_length must be within range {min}..={max}"
            )));
        }
        KeyframeSpec::Lowest => 1,
        KeyframeSpec::IntervalSecs(s) => s,
    };
    let desired = fps_hundredths.filter(|fps| *fps > 0).map_or(min, |fps| {
        let rounded = (u64::from(secs) * u64::from(fps) + 50) / 100;
        u32::try_from(rounded.max(1)).unwrap_or(max)
    });
    Ok(desired.clamp(min, max))
}

fn optional_target_types(
    obj: &Map<String, Value>,
) -> Result<Option<Vec<String>>, ControlCommandError> {
    let Some(value) = obj.get("target_types") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let items = value
        .as_array()
        .ok_or_else(|| invalid("motion.target_types must be an array of strings"))?;
    if items.len() > 8 {
        return Err(invalid("motion.target_types may contain at most 8 entries"));
    }
    let mut targets = Vec::with_capacity(items.len());
    for item in items {
        let raw = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase()))
            .ok_or_else(|| invalid("motion.target_types entries must be lowercase identifiers"))?;
        targets.push(raw.to_owned());
    }
    Ok(Some(targets))
}

struct IsapiMotionPatch<'a> {
    enabled: Option<bool>,
    sensitivity: Option<u32>,
    target_types: Option<Vec<String>>,
    full_grid: bool,
    notify_center: bool,
    rules: Option<&'a Map<String, Value>>,
    detections: Vec<(&'static str, bool)>,
}

fn parse_isapi_motion_patch(
    obj: &Map<String, Value>,
) -> Result<IsapiMotionPatch<'_>, ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "enabled",
            "sensitivity",
            "target_types",
            "full_grid",
            "notify_surveillance_center",
            "rules",
            "detections",
        ],
        "motion",
    )?;
    let enabled = optional_bool(obj, "enabled")?;
    let sensitivity = optional_u32_range(obj, "sensitivity", 0, ISAPI_SENSITIVITY_MAX)?;
    let target_types = optional_target_types(obj)?;
    let full_grid = optional_bool(obj, "full_grid")?;
    if full_grid == Some(false) {
        return Err(invalid("motion.full_grid can only be set to true"));
    }
    let notify_center = optional_bool(obj, "notify_surveillance_center")?;
    if notify_center == Some(false) {
        return Err(invalid(
            "motion.notify_surveillance_center can only be set to true",
        ));
    }
    let rules = obj
        .get("rules")
        .filter(|value| !value.is_null())
        .map(|value| {
            value
                .as_object()
                .ok_or_else(|| invalid("motion.rules must be a JSON object"))
        })
        .transpose()?;
    let detections = parse_canonical_detections_patch(obj)?;
    if enabled.is_none()
        && sensitivity.is_none()
        && target_types.is_none()
        && full_grid != Some(true)
        && notify_center != Some(true)
        && rules.is_none()
        && detections.is_empty()
    {
        return Err(invalid(
            "motion update must specify enabled, sensitivity, target_types, full_grid, notify_surveillance_center, rules, or detections",
        ));
    }
    Ok(IsapiMotionPatch {
        enabled,
        sensitivity,
        target_types,
        full_grid: full_grid == Some(true),
        notify_center: notify_center == Some(true),
        rules,
        detections,
    })
}

fn plan_isapi_motion(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let mut patch = parse_isapi_motion_patch(obj)?;
    let mut extra_rules = Map::new();
    let mut target_toggles = Vec::new();
    for &(kind, flag) in &patch.detections {
        match kind {
            "motion" => patch.enabled = Some(patch.enabled.unwrap_or(flag)),
            "person" => target_toggles.push(("human", flag)),
            "vehicle" => target_toggles.push(("vehicle", flag)),
            "line_crossing" => {
                extra_rules.insert("line".to_owned(), Value::Bool(flag));
            }
            "intrusion" => {
                extra_rules.insert("field".to_owned(), Value::Bool(flag));
            }
            _ => {
                plan.unsupported.push("motion".to_owned());
                return Ok(());
            }
        }
    }
    let before = read_isapi_motion(client, channel, deadline).unwrap_or(Value::Null);
    let mut after = before.clone();
    if patch.enabled.is_some()
        || patch.sensitivity.is_some()
        || patch.target_types.is_some()
        || !target_toggles.is_empty()
        || patch.full_grid
    {
        let query = Motion::query(channel).map_err(|_| invalid("invalid camera channel"))?;
        let mut motion = client
            .query_until(&query, deadline)
            .map_err(|_| unavailable("ISAPI motion query failed"))?;
        if !target_toggles.is_empty() {
            let Some(existing) = motion.target_types() else {
                plan.unsupported.push("motion".to_owned());
                return Ok(());
            };
            let mut next = patch
                .target_types
                .take()
                .unwrap_or_else(|| existing.to_vec());
            for (token, enable) in target_toggles {
                next.retain(|item| item != token);
                if enable && next.len() < 8 {
                    next.push(token.to_owned());
                }
            }
            patch.target_types = Some(next);
        }
        apply_motion_mutations(&mut motion, &patch, &mut after)?;
        plan.motion = Some(motion);
    }
    if patch.notify_center {
        let query = EventTrigger::vmd(channel).map_err(|_| invalid("invalid camera channel"))?;
        let mut trigger = client
            .query_until(&query, deadline)
            .map_err(|_| unavailable("ISAPI VMD event trigger query failed"))?;
        let changed = trigger
            .ensure_notify_center()
            .map_err(|_| invalid("failed to update VMD event trigger notification"))?;
        after["notify_surveillance_center"] = Value::Bool(true);
        if changed {
            plan.event_trigger = Some(trigger);
        }
    }
    if let Some(rules_obj) = patch.rules {
        plan_isapi_rules(client, channel, rules_obj, &mut after, plan, deadline)?;
    }
    if !extra_rules.is_empty() {
        plan_isapi_rules(client, channel, &extra_rules, &mut after, plan, deadline)?;
    }
    plan.diff_before.insert("motion".to_owned(), before);
    plan.diff_after.insert("motion".to_owned(), after);
    plan.sections.push("motion".to_owned());
    Ok(())
}

fn apply_motion_mutations(
    motion: &mut Motion,
    patch: &IsapiMotionPatch<'_>,
    after: &mut Value,
) -> Result<(), ControlCommandError> {
    if let Some(enabled) = patch.enabled {
        motion
            .set_enabled(enabled)
            .map_err(|_| invalid("invalid motion enabled value"))?;
        after["enabled"] = Value::Bool(enabled);
    }
    if let Some(sensitivity) = patch.sensitivity {
        motion
            .set_sensitivity(sensitivity)
            .map_err(|_| invalid("motion sensitivity must be between 0 and 100"))?;
        after["sensitivity"] = json!(sensitivity);
    }
    if let Some(targets) = &patch.target_types {
        let refs: Vec<&str> = targets.iter().map(String::as_str).collect();
        motion.set_target_types(&refs).map_err(|_| {
            invalid("camera motion config does not support Motion 2.0 target_types")
        })?;
        after["target_types"] = json!(motion.target_types().unwrap_or(&[]));
    }
    if patch.full_grid {
        motion
            .set_full_grid()
            .map_err(|_| invalid("camera motion config does not expose a writable grid map"))?;
        if let Some(grid) = motion.grid() {
            after["grid"] = isapi_motion_grid_json(grid);
        }
    }
    Ok(())
}

fn plan_isapi_rules(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    rules_obj: &Map<String, Value>,
    after: &mut Value,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    for (name, value) in rules_obj {
        let _ = remaining_timeout(deadline)?;
        let enabled = value
            .as_bool()
            .ok_or_else(|| invalid(&format!("motion.rules.{name} must be a boolean")))?;
        let kind = match name.as_str() {
            "line" => RuleKind::Line,
            "field" => RuleKind::Field,
            "region_entrance" => RuleKind::RegionEntrance,
            "region_exit" => RuleKind::RegionExit,
            _ => return Err(invalid(&format!("unknown ISAPI smart rule '{name}'"))),
        };
        let query = Rule::query(kind, channel).map_err(|_| invalid("invalid rule channel"))?;
        let mut rule = client
            .query_until(&query, deadline)
            .map_err(|_| unavailable("ISAPI smart rule query failed"))?;
        rule.set_enabled(enabled)
            .map_err(|_| invalid("invalid smart rule enabled value"))?;
        after["rules"][name] = Value::Bool(enabled);
        plan.rules.push((kind, rule));
    }
    Ok(())
}

fn plan_isapi_time(
    client: &mut ::isapi::blocking::Client,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let query = Time::query().map_err(|_| invalid("invalid ISAPI time query"))?;
    let mut clock = client
        .query_until(&query, deadline)
        .map_err(|_| unavailable("ISAPI time query failed"))?;
    let before = isapi_time_json(&clock);
    let mode = match optional_printable_str(obj, "mode", 16)?.as_deref() {
        Some("manual") => TimeMode::Manual,
        Some("ntp") | Some("NTP") => TimeMode::Ntp,
        None => clock.mode(),
        Some(_) => return Err(invalid("time.mode must be manual or ntp")),
    };
    let local_time = optional_printable_str(obj, "local_time", 64)?
        .or_else(|| clock.local_time().map(str::to_owned))
        .ok_or_else(|| invalid("time.local_time is required in RFC 3339 format"))?;
    let zone = optional_printable_str(obj, "zone", 128)?
        .or_else(|| clock.zone().map(str::to_owned))
        .ok_or_else(|| invalid("time.zone is required"))?;
    clock
        .set(mode, &local_time, &zone)
        .map_err(|_| invalid("time.local_time must be RFC 3339 and time.zone must be valid"))?;
    plan.diff_before.insert("time".to_owned(), before);
    plan.diff_after
        .insert("time".to_owned(), isapi_time_json(&clock));
    plan.time = Some(clock);
    plan.sections.push("time".to_owned());
    Ok(())
}

fn plan_isapi_ptz(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let store = obj
        .get("store_preset")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("ptz update requires store_preset object"))?;
    let id = optional_u32_range(store, "id", 1, ISAPI_PRESET_ID_MAX)?
        .ok_or_else(|| invalid("ptz.store_preset.id must be between 1 and 300"))?;
    let name = optional_printable_str(store, "name", 64)?
        .ok_or_else(|| invalid("ptz.store_preset.name is required"))?;
    let preset = Preset::new(id, &name).map_err(|_| invalid("ptz preset id or name is invalid"))?;
    let before = read_isapi_ptz(client, channel, deadline).unwrap_or(Value::Null);
    plan.diff_before.insert("ptz".to_owned(), before);
    plan.diff_after.insert(
        "ptz".to_owned(),
        json!({ "store_preset": { "id": id, "name": name } }),
    );
    plan.preset = Some(preset);
    plan.sections.push("ptz".to_owned());
    Ok(())
}

fn apply_isapi_plan(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    plan: &IsapiPlan,
    deadline: Instant,
) -> Result<bool, PartialWriteError> {
    let mut applied = Vec::new();
    let mut reboot_required = false;
    for stream in &plan.streams {
        reboot_required |= run_isapi_command(
            client,
            stream.update().map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "encoder",
                    invalid("ISAPI stream update failed"),
                )
            })?,
            deadline,
            &mut applied,
            "encoder",
            "ISAPI stream write failed",
        )?;
    }
    reboot_required |= apply_isapi_motion_plan(client, channel, plan, deadline, &mut applied)?;
    if let Some(time) = &plan.time {
        reboot_required |= run_isapi_command(
            client,
            time.update().map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "time",
                    invalid("ISAPI time update failed"),
                )
            })?,
            deadline,
            &mut applied,
            "time",
            "ISAPI time write failed",
        )?;
    }
    if let Some(preset) = &plan.preset {
        reboot_required |= run_isapi_command(
            client,
            preset.store(channel).map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "ptz",
                    invalid("ISAPI preset update failed"),
                )
            })?,
            deadline,
            &mut applied,
            "ptz",
            "ISAPI preset write failed",
        )?;
    }
    Ok(reboot_required)
}

fn apply_isapi_motion_plan(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    plan: &IsapiPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<bool, PartialWriteError> {
    let mut reboot_required = false;
    if let Some(motion) = &plan.motion {
        reboot_required |= run_isapi_command(
            client,
            motion.update(channel).map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "motion",
                    invalid("ISAPI motion update failed"),
                )
            })?,
            deadline,
            applied,
            "motion",
            "ISAPI motion write failed",
        )?;
    }
    if let Some(trigger) = &plan.event_trigger {
        reboot_required |= run_isapi_command(
            client,
            trigger.update(channel).map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "motion",
                    invalid("ISAPI event trigger update failed"),
                )
            })?,
            deadline,
            applied,
            "motion",
            "ISAPI event trigger write failed",
        )?;
    }
    for (_, rule) in &plan.rules {
        reboot_required |= run_isapi_command(
            client,
            rule.update(channel).map_err(|_| {
                PartialWriteError::at_section(
                    applied.clone(),
                    "motion",
                    invalid("ISAPI rule update failed"),
                )
            })?,
            deadline,
            applied,
            "motion",
            "ISAPI rule write failed",
        )?;
    }
    Ok(reboot_required)
}

fn run_isapi_command(
    client: &mut ::isapi::blocking::Client,
    request: ::isapi::Request,
    deadline: Instant,
    applied: &mut Vec<String>,
    section: &'static str,
    failure_msg: &str,
) -> Result<bool, PartialWriteError> {
    let _ = remaining_timeout(deadline)
        .map_err(|err| PartialWriteError::at_section(applied.clone(), section, err))?;
    let status = client.command_until(&request, deadline).map_err(|_| {
        PartialWriteError::at_section(applied.clone(), section, unavailable(failure_msg))
    })?;
    record_applied_section(applied, section);
    Ok(status.reboot_required())
}

fn open_dahua_client(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<(::dahua::blocking::Client, crate::dahua::Route), ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    let route = super::camera_control::dahua_route(camera)
        .ok_or_else(|| unavailable("Dahua CGI route is unavailable for this camera"))?;
    let (https_port, allow_fallback) =
        https_candidate_port(camera.configuration.http_port, camera.info.ports.https);
    if let Some(port) = https_port
        && let Some(client) = probe_dahua_https(camera, port, allow_fallback, deadline)?
    {
        return Ok((client, route));
    }
    let client = build_dahua_client(&route.origin, camera, false, deadline, || {
        unavailable("Dahua CGI client could not be initialized")
    })?;
    Ok((client, route))
}

fn build_dahua_client(
    origin: &str,
    camera: &CameraEntry,
    allow_self_signed_tls: bool,
    deadline: Instant,
    on_err: impl FnOnce() -> ControlCommandError,
) -> Result<::dahua::blocking::Client, ControlCommandError> {
    ::dahua::blocking::Client::builder(
        origin,
        ::dahua::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )
    .allow_self_signed_tls(allow_self_signed_tls)
    .cancelled(move || Instant::now() >= deadline)
    .build()
    .map_err(|_| on_err())
}

fn probe_dahua_https(
    camera: &CameraEntry,
    port: u16,
    allow_fallback: bool,
    deadline: Instant,
) -> Result<Option<::dahua::blocking::Client>, ControlCommandError> {
    let origin = format!("https://{}", SocketAddr::new(camera.configuration.ip, port));
    let probe_deadline = deadline.min(Instant::now() + HTTPS_PROBE_TIMEOUT);
    let mut probe_client = build_dahua_client(&origin, camera, true, probe_deadline, || {
        unavailable("Dahua CGI HTTPS client could not be initialized")
    })?;
    match probe_client.system_info() {
        Ok(_) => {
            let client = build_dahua_client(&origin, camera, true, deadline, || {
                unavailable("Dahua CGI HTTPS client could not be initialized")
            })?;
            Ok(Some(client))
        }
        Err(err) if err.is_authentication() => Err(unavailable("Dahua CGI authentication failed")),
        Err(err)
            if allow_fallback
                && (err.is_transport()
                    || err.is_timeout()
                    || (err.is_cancelled() && Instant::now() < deadline)) =>
        {
            tracing::debug!(
                ip = %camera.configuration.ip,
                port,
                "Dahua HTTPS probe failed; falling back to HTTP"
            );
            Ok(None)
        }
        Err(err) if err.is_transport() || err.is_timeout() => {
            let _ = remaining_timeout(deadline)?;
            Err(unavailable("Dahua CGI HTTPS connection failed"))
        }
        Err(_) => {
            let _ = remaining_timeout(deadline)?;
            let client = build_dahua_client(&origin, camera, true, deadline, || {
                unavailable("Dahua CGI HTTPS client could not be initialized")
            })?;
            Ok(Some(client))
        }
    }
}

fn read_dahua_settings(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let (mut client, route) = open_dahua_client(camera, deadline)?;
    read_dahua_snapshot(&mut client, route.channel, deadline)
}

fn read_dahua_snapshot(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let _ = remaining_timeout(deadline)?;
    if let Some(encoder) = read_dahua_encoder(client, channel) {
        supported.push("encoder");
        settings.insert("encoder".to_owned(), encoder);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(imaging) = read_dahua_imaging(client, channel) {
        supported.push("imaging");
        settings.insert("imaging".to_owned(), imaging);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(motion) = read_dahua_motion(client, channel) {
        supported.push("motion");
        settings.insert("motion".to_owned(), motion);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(ptz) = read_dahua_ptz(client, channel) {
        supported.push("ptz");
        settings.insert("ptz".to_owned(), ptz);
    }
    Ok(DeviceSnapshot {
        protocol: CameraProtocol::Dahua,
        supported_sections: supported,
        settings,
    })
}

fn dahua_stream_json(
    id: String,
    slot: &'static str,
    index: u32,
    stream: &::dahua::record::StreamFormat,
) -> Value {
    json!({
        "id": id,
        "slot": slot,
        "index": index,
        "enabled": stream.video.enabled,
        "codec": stream.video.compression,
        "width": stream.video.width,
        "height": stream.video.height,
        "fps": stream.video.fps,
        "bitrate_kbps": stream.video.bitrate_kbps,
        "gov_length": stream.video.gop,
        "audio_enabled": stream.audio.enabled,
        "audio_codec": stream.audio.compression,
        "audio_sample_rate_hz": stream.audio.sample_rate_hz,
    })
}

fn read_dahua_encoder(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
) -> Option<Value> {
    let encode = client.encode_config().ok()?;
    let ch = encode.channel(channel)?;
    let mut streams = Vec::new();
    for (&index, stream) in &ch.main_formats {
        let id = if index == 0 {
            "main".to_owned()
        } else {
            format!("main_{index}")
        };
        streams.push(dahua_stream_json(id, "MainFormat", index, stream));
    }
    for (&index, stream) in &ch.extra_formats {
        let id = if index == 0 {
            "sub".to_owned()
        } else {
            format!("extra_{index}")
        };
        streams.push(dahua_stream_json(id, "ExtraFormat", index, stream));
    }
    let caps = client.encode_caps(Some(channel)).ok();
    let ch_caps = caps.as_ref().and_then(|c| c.channel(channel));
    let resolutions = ch_caps.map(|c| {
        c.resolutions
            .iter()
            .map(|(w, h)| format!("{w}x{h}"))
            .collect::<Vec<_>>()
    });
    Some(json!({
        "streams": streams,
        "capabilities": {
            "video_codecs": ch_caps.map(|c| c.video_compressions.clone()),
            "resolutions": resolutions,
            "fps_max": ch_caps.and_then(|c| c.fps_max),
            "audio_codecs": ch_caps.map(|c| c.audio_compressions.clone()),
        },
        "ranges": {
            "width": [1, DAHUA_DIMENSION_MAX],
            "height": [1, DAHUA_DIMENSION_MAX],
            "fps": [1, DAHUA_FPS_MAX],
            "bitrate_kbps": [1, DAHUA_BITRATE_KBPS_MAX],
            "gov_length": [1, DAHUA_GOV_LENGTH_MAX],
        },
    }))
}

fn read_dahua_imaging(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
) -> Option<Value> {
    let colors = client.video_color_config().ok()?;
    let color = colors.channel(channel)?;
    Some(json!({
        "brightness": color.brightness,
        "contrast": color.contrast,
        "saturation": color.saturation,
        "hue": color.hue,
        "ranges": {
            "brightness": [0, DAHUA_COLOR_VALUE_MAX],
            "contrast": [0, DAHUA_COLOR_VALUE_MAX],
            "saturation": [0, DAHUA_COLOR_VALUE_MAX],
            "hue": [0, DAHUA_COLOR_VALUE_MAX],
        },
    }))
}

fn read_dahua_motion(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
) -> Option<Value> {
    let config = client.motion_detect_config().ok()?;
    let motion = config.channel(channel)?;
    let detections = canonical_detections_map(&[("motion", (true, true, Some(motion.enabled)))]);
    Some(json!({
        "enabled": motion.enabled,
        "sensitivity": motion.sensitivity,
        "ranges": { "sensitivity": [0, DAHUA_SENSITIVITY_MAX] },
        "detections": detections,
    }))
}

fn read_dahua_ptz(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
) -> Option<Value> {
    let caps = client.ptz_capabilities(channel).ok()?;
    if !caps.supported {
        return None;
    }
    let presets = caps
        .presets
        .iter()
        .map(|preset| json!({ "id": preset.index, "name": preset.name }))
        .collect::<Vec<_>>();
    Some(json!({
        "pan_tilt": caps.supports_pan_tilt,
        "zoom": caps.supports_zoom,
        "presets": presets,
    }))
}

#[derive(Default)]
struct DahuaPlan {
    encoder_requests: Vec<::dahua::Request>,
    imaging_requests: Vec<::dahua::Request>,
    motion_requests: Vec<::dahua::Request>,
    sections: Vec<String>,
    unsupported: Vec<String>,
    diff_before: Map<String, Value>,
    diff_after: Map<String, Value>,
    restart_expected: bool,
}

fn update_dahua_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let (mut client, route) =
        open_dahua_client(camera, deadline).map_err(PartialWriteError::from_error)?;
    let plan = build_dahua_plan(&mut client, route.channel, requested, deadline)
        .map_err(PartialWriteError::from_error)?;
    if dry_run {
        return Ok(UpdateOutcome {
            validated: !plan.sections.is_empty(),
            diff_before: plan.diff_before,
            diff_after: plan.diff_after,
            unsupported: plan.unsupported,
            applied_sections: plan.sections,
            verified_settings: Map::new(),
            warnings: Vec::new(),
            restart_or_reconnect_expected: plan.restart_expected,
        });
    }
    if plan.sections.is_empty() {
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable on this Dahua camera",
        )));
    }
    apply_dahua_plan(&mut client, &plan, deadline)?;
    let (verified_map, warnings) = collect_verified_sections(
        read_dahua_snapshot(&mut client, route.channel, deadline),
        &plan.sections,
    );
    Ok(UpdateOutcome {
        validated: true,
        diff_before: plan.diff_before,
        diff_after: plan.diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified_map,
        warnings,
        restart_or_reconnect_expected: plan.restart_expected,
    })
}

fn build_dahua_plan(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
    requested: &Map<String, Value>,
    deadline: Instant,
) -> Result<DahuaPlan, ControlCommandError> {
    let mut plan = DahuaPlan::default();
    for (section, value) in requested {
        let _ = remaining_timeout(deadline)?;
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "encoder" => plan_dahua_encoder(client, channel, obj, &mut plan)?,
            "imaging" => plan_dahua_imaging(client, channel, obj, &mut plan)?,
            "motion" => plan_dahua_motion(client, channel, obj, &mut plan)?,
            _ => plan.unsupported.push(section.clone()),
        }
    }
    Ok(plan)
}

#[derive(Clone, Copy)]
enum DahuaStreamTarget {
    Main,
    Sub,
    All,
}

struct DahuaEncoderRequest {
    stream: DahuaStreamTarget,
    width: Option<u32>,
    height: Option<u32>,
    fps: Option<u32>,
    bitrate_kbps: Option<u32>,
    keyframe_spec: Option<KeyframeSpec>,
}

fn parse_dahua_encoder_request(
    obj: &Map<String, Value>,
) -> Result<DahuaEncoderRequest, ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "stream",
            "width",
            "height",
            "fps",
            "bitrate_kbps",
            "gov_length",
            "keyframe_interval_secs",
            "keyframe_interval",
        ],
        "encoder",
    )?;
    let width = optional_u32_range(obj, "width", 1, DAHUA_DIMENSION_MAX)?;
    let height = optional_u32_range(obj, "height", 1, DAHUA_DIMENSION_MAX)?;
    let fps = optional_u32_range(obj, "fps", 1, DAHUA_FPS_MAX)?;
    let bitrate_kbps = optional_u32_range(obj, "bitrate_kbps", 1, DAHUA_BITRATE_KBPS_MAX)?;
    let keyframe_spec = parse_keyframe_spec(obj, DAHUA_GOV_LENGTH_MAX)?;
    if width.is_none()
        && height.is_none()
        && fps.is_none()
        && bitrate_kbps.is_none()
        && keyframe_spec.is_none()
    {
        return Err(invalid(
            "encoder update must specify video or keyframe settings",
        ));
    }
    let has_video_override =
        width.is_some() || height.is_some() || fps.is_some() || bitrate_kbps.is_some();
    let stream = match optional_enum_str(obj, "stream", &["main", "sub", "all"])?.as_deref() {
        Some("main") => DahuaStreamTarget::Main,
        Some("sub") => DahuaStreamTarget::Sub,
        Some("all") => DahuaStreamTarget::All,
        None if has_video_override => DahuaStreamTarget::Main,
        None => DahuaStreamTarget::All,
        Some(_) => unreachable!("validated stream enum"),
    };
    Ok(DahuaEncoderRequest {
        stream,
        width,
        height,
        fps,
        bitrate_kbps,
        keyframe_spec,
    })
}

fn plan_dahua_encoder(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
    obj: &Map<String, Value>,
    plan: &mut DahuaPlan,
) -> Result<(), ControlCommandError> {
    let req = parse_dahua_encoder_request(obj)?;
    let encode = client
        .encode_config()
        .map_err(|_| unavailable("Dahua Encode query failed"))?;
    let ch_encode = encode
        .channel(channel)
        .ok_or_else(|| unavailable("Dahua channel Encode configuration is unavailable"))?;
    let targets = match req.stream {
        DahuaStreamTarget::Main => vec![("main", "MainFormat", ch_encode.main())],
        DahuaStreamTarget::Sub => vec![("sub", "ExtraFormat", ch_encode.sub())],
        DahuaStreamTarget::All => vec![
            ("main", "MainFormat", ch_encode.main()),
            ("sub", "ExtraFormat", ch_encode.sub()),
        ],
    };
    let (mut before_streams, mut after_streams) = (Vec::new(), Vec::new());
    let ch_idx = channel.zero_based_index();
    for (label, slot, current_opt) in targets {
        let Some(current) = current_opt else {
            continue;
        };
        let (before, after, built) = build_dahua_stream_patch(label, slot, ch_idx, current, &req)?;
        before_streams.push(before);
        after_streams.push(after);
        if let Some(request) = built {
            plan.encoder_requests.push(request);
            plan.restart_expected = true;
        }
    }
    if before_streams.is_empty() {
        plan.unsupported.push("encoder".to_owned());
        return Ok(());
    }
    plan.diff_before
        .insert("encoder".to_owned(), json!({ "streams": before_streams }));
    plan.diff_after
        .insert("encoder".to_owned(), json!({ "streams": after_streams }));
    plan.sections.push("encoder".to_owned());
    Ok(())
}

fn build_dahua_stream_patch(
    label: &str,
    slot: &'static str,
    ch_idx: u32,
    current: &::dahua::record::StreamFormat,
    req: &DahuaEncoderRequest,
) -> Result<(Value, Value, Option<::dahua::Request>), ControlCommandError> {
    let before = dahua_stream_json(label.to_owned(), slot, 0, current);
    let mut next = current.clone();
    let mut pairs = Vec::new();
    let prefix = format!("Encode[{ch_idx}].{slot}[0].Video");
    if req.width.is_some() || req.height.is_some() {
        let width = req
            .width
            .or(current.video.width)
            .ok_or_else(|| invalid("encoder.width is required"))?;
        let height = req
            .height
            .or(current.video.height)
            .ok_or_else(|| invalid("encoder.height is required"))?;
        next.video.width = Some(width);
        next.video.height = Some(height);
        pairs.push(format!("{prefix}.Width={width}"));
        pairs.push(format!("{prefix}.Height={height}"));
        pairs.push(format!("{prefix}.Resolution={width}x{height}"));
    }
    if let Some(fps) = req.fps {
        next.video.fps = Some(fps);
        pairs.push(format!("{prefix}.FPS={fps}"));
    }
    if let Some(bitrate) = req.bitrate_kbps {
        next.video.bitrate_kbps = Some(bitrate);
        pairs.push(format!("{prefix}.BitRate={bitrate}"));
    }
    if let Some(spec) = req.keyframe_spec {
        let gov = compute_dahua_target_gov(spec, next.video.fps);
        next.video.gop = Some(gov);
        pairs.push(format!("{prefix}.GOP={gov}"));
    }
    let request = if pairs.is_empty() {
        None
    } else {
        let uri = format!(
            "/cgi-bin/configManager.cgi?action=setConfig&{}",
            pairs.join("&")
        );
        Some(
            ::dahua::Request::get(uri)
                .map_err(|_| invalid("Dahua encoder update parameters are invalid"))?,
        )
    };
    let after = dahua_stream_json(label.to_owned(), slot, 0, &next);
    Ok((before, after, request))
}

fn compute_dahua_target_gov(spec: KeyframeSpec, fps: Option<u32>) -> u32 {
    match spec {
        KeyframeSpec::GovLength(gov) => gov.clamp(1, DAHUA_GOV_LENGTH_MAX),
        KeyframeSpec::Lowest => 1,
        KeyframeSpec::IntervalSecs(secs) => {
            let effective_fps = fps.filter(|value| *value > 0).unwrap_or(1);
            secs.saturating_mul(effective_fps)
                .clamp(1, DAHUA_GOV_LENGTH_MAX)
        }
    }
}

fn plan_dahua_imaging(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
    obj: &Map<String, Value>,
    plan: &mut DahuaPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &["brightness", "contrast", "saturation", "hue"],
        "imaging",
    )?;
    let brightness = optional_u32_range(obj, "brightness", 0, DAHUA_COLOR_VALUE_MAX)?;
    let contrast = optional_u32_range(obj, "contrast", 0, DAHUA_COLOR_VALUE_MAX)?;
    let saturation = optional_u32_range(obj, "saturation", 0, DAHUA_COLOR_VALUE_MAX)?;
    let hue = optional_u32_range(obj, "hue", 0, DAHUA_COLOR_VALUE_MAX)?;
    if brightness.is_none() && contrast.is_none() && saturation.is_none() && hue.is_none() {
        return Err(invalid(
            "imaging update must specify brightness, contrast, saturation, or hue",
        ));
    }
    let before = read_dahua_imaging(client, channel)
        .ok_or_else(|| unavailable("Dahua VideoColor configuration is unavailable"))?;
    let mut after = before.clone();
    let ch_idx = channel.zero_based_index();
    let mut pairs = Vec::new();
    for (json_key, cgi_key, value) in [
        ("brightness", "Brightness", brightness),
        ("contrast", "Contrast", contrast),
        ("saturation", "Saturation", saturation),
        ("hue", "Hue", hue),
    ] {
        if let Some(val) = value {
            after[json_key] = json!(val);
            pairs.push(format!("VideoColor[{ch_idx}][0].{cgi_key}={val}"));
        }
    }
    let uri = format!(
        "/cgi-bin/configManager.cgi?action=setConfig&{}",
        pairs.join("&")
    );
    let request = ::dahua::Request::get(uri)
        .map_err(|_| invalid("Dahua imaging update parameters are invalid"))?;
    plan.imaging_requests.push(request);
    plan.diff_before.insert("imaging".to_owned(), before);
    plan.diff_after.insert("imaging".to_owned(), after);
    plan.sections.push("imaging".to_owned());
    Ok(())
}

fn plan_dahua_motion(
    client: &mut ::dahua::blocking::Client,
    channel: ::dahua::Channel,
    obj: &Map<String, Value>,
    plan: &mut DahuaPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["enabled", "sensitivity", "detections"], "motion")?;
    let mut enabled = optional_bool(obj, "enabled")?;
    for (kind, flag) in parse_canonical_detections_patch(obj)? {
        if kind == "motion" {
            enabled = Some(enabled.unwrap_or(flag));
        } else {
            plan.unsupported.push("motion".to_owned());
            return Ok(());
        }
    }
    let sensitivity = optional_u32_range(obj, "sensitivity", 0, DAHUA_SENSITIVITY_MAX)?;
    if enabled.is_none() && sensitivity.is_none() {
        return Err(invalid(
            "motion update must specify enabled, sensitivity, or detections",
        ));
    }
    let before = read_dahua_motion(client, channel)
        .ok_or_else(|| unavailable("Dahua MotionDetect configuration is unavailable"))?;
    let mut after = before.clone();
    let ch_idx = channel.zero_based_index();
    if let Some(flag) = enabled {
        after["enabled"] = Value::Bool(flag);
        let request = ::dahua::Request::set_motion_detect_enable(channel, flag)
            .map_err(|_| invalid("Dahua motion enabled value is invalid"))?;
        plan.motion_requests.push(request);
    }
    if let Some(sens) = sensitivity {
        after["sensitivity"] = json!(sens);
        let uri = format!(
            "/cgi-bin/configManager.cgi?action=setConfig&MotionDetect[{ch_idx}].MotionDetectWindow[0].Sensitive={sens}"
        );
        let request = ::dahua::Request::get(uri)
            .map_err(|_| invalid("Dahua motion sensitivity value is invalid"))?;
        plan.motion_requests.push(request);
    }
    plan.diff_before.insert("motion".to_owned(), before);
    plan.diff_after.insert("motion".to_owned(), after);
    plan.sections.push("motion".to_owned());
    Ok(())
}

fn apply_dahua_plan(
    client: &mut ::dahua::blocking::Client,
    plan: &DahuaPlan,
    deadline: Instant,
) -> Result<(), PartialWriteError> {
    let mut applied = Vec::new();
    for (section, requests, msg) in [
        (
            "encoder",
            &plan.encoder_requests,
            "Dahua encoder write failed",
        ),
        (
            "imaging",
            &plan.imaging_requests,
            "Dahua imaging write failed",
        ),
        ("motion", &plan.motion_requests, "Dahua motion write failed"),
    ] {
        for request in requests {
            let _ = remaining_timeout(deadline)
                .map_err(|err| PartialWriteError::at_section(applied.clone(), section, err))?;
            client.command(request).map_err(|_| {
                PartialWriteError::at_section(applied.clone(), section, unavailable(msg))
            })?;
            record_applied_section(&mut applied, section);
        }
    }
    Ok(())
}

struct OnvifMediaEndpoint {
    url: Url,
    creds: Option<OnvifCredentials>,
}

impl Drop for OnvifMediaEndpoint {
    fn drop(&mut self) {
        if let Some(creds) = &mut self.creds {
            creds.username.zeroize();
            creds.password.zeroize();
        }
    }
}

impl OnvifMediaEndpoint {
    fn client(
        &self,
        deadline: Instant,
    ) -> Result<onvif::soap::client::Client, ControlCommandError> {
        let timeout = remaining_timeout(deadline)?;
        Ok(ClientBuilder::new(&self.url)
            .credentials(self.creds.clone())
            .auth_type(AuthType::Any)
            .timeout(timeout)
            .follow_redirects(false)
            .build())
    }
}

fn resolve_onvif_media_endpoint(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<OnvifMediaEndpoint, ControlCommandError> {
    let timeout = remaining_timeout(deadline)?;
    let port = camera
        .configuration
        .onvif_port
        .or(camera.info.ports.onvif)
        .unwrap_or(8000);
    let address = SocketAddr::new(camera.configuration.ip, port);
    let device_url = Url::parse(&format!("http://{address}/onvif/device_service"))
        .map_err(|_| unavailable("ONVIF device URL is invalid"))?;
    let creds = (!camera.configuration.username.is_empty()).then(|| OnvifCredentials {
        username: camera.configuration.username.clone(),
        password: camera.configuration.password.clone(),
    });
    let device_client = ClientBuilder::new(&device_url)
        .credentials(creds.clone())
        .auth_type(AuthType::Any)
        .timeout(timeout)
        .follow_redirects(false)
        .build();
    let media_url = match devicemgmt::get_services(
        &device_client,
        &devicemgmt::GetServices {
            include_capability: false,
        },
    ) {
        Ok(resp) => {
            if let Some(service) = resp
                .service
                .into_iter()
                .find(|service| service.namespace.contains("media/wsdl"))
            {
                validate_pinned_onvif_endpoint(&service.x_addr, camera.configuration.ip).map_err(
                    |_| {
                        ControlCommandError::new(
                            proto::ErrorCode::Rejected,
                            403,
                            "camera advertised a disallowed ONVIF media endpoint",
                        )
                    },
                )?
            } else {
                Url::parse(&format!("http://{address}/onvif/media_service"))
                    .map_err(|_| unavailable("ONVIF fallback media URL is invalid"))?
            }
        }
        Err(SoapTransportError::Redirection(_)) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                403,
                "camera attempted a disallowed HTTP redirect during ONVIF discovery",
            ));
        }
        Err(SoapTransportError::Timeout(_)) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Timeout,
                504,
                "ONVIF device service timed out",
            ));
        }
        Err(_) => Url::parse(&format!("http://{address}/onvif/media_service"))
            .map_err(|_| unavailable("ONVIF fallback media URL is invalid"))?,
    };
    Ok(OnvifMediaEndpoint {
        url: media_url,
        creds,
    })
}

fn read_camera_ptz_section(camera: &CameraEntry) -> Option<Value> {
    let cap = super::camera_control::ptz_capability(camera);
    if !cap.supported {
        return None;
    }
    let presets_json = if cap.presets {
        super::camera_control::presets(camera)
            .unwrap_or_default()
            .into_iter()
            .map(|preset| json!({ "id": preset.preset_id, "name": preset.name }))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    Some(json!({
        "supported": cap.supported,
        "continuous_supported": cap.continuous,
        "zoom_supported": cap.zoom,
        "presets_supported": cap.presets,
        "relative_supported": cap.relative,
        "transport": super::camera_control::ptz_transport_label(camera),
        "presets": presets_json,
    }))
}

fn read_onvif_settings(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let endpoint = resolve_onvif_media_endpoint(camera, deadline)?;
    let mut snapshot = read_onvif_snapshot(&endpoint, deadline)?;
    if let Some(ptz) = read_camera_ptz_section(camera) {
        snapshot.supported_sections.push("ptz");
        snapshot.settings.insert("ptz".to_owned(), ptz);
    }
    Ok(snapshot)
}

fn read_onvif_snapshot(
    endpoint: &OnvifMediaEndpoint,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let client = endpoint.client(deadline)?;
    if let Ok(resp) = onvif_media::get_video_encoder_configurations(
        &client,
        &onvif_media::GetVideoEncoderConfigurations {},
    ) {
        supported.push("encoder");
        let mut configs = Vec::new();
        for config in resp.configurations.into_iter().take(MAX_ONVIF_CONFIGS) {
            let opt_client = endpoint.client(deadline)?;
            let options = onvif_media::get_video_encoder_configuration_options(
                &opt_client,
                &onvif_media::GetVideoEncoderConfigurationOptions {
                    configuration_token: Some(onvif_xsd::ReferenceToken(config.token.0.clone())),
                    profile_token: None,
                },
            )
            .ok()
            .map(|resp| onvif_encoder_options_json(&resp.options));
            configs.push(onvif_encoder_json(&config, options));
        }
        settings.insert("encoder".to_owned(), json!({ "configurations": configs }));
    }
    let osd_client = endpoint.client(deadline)?;
    if let Ok(resp) = onvif_media::get_os_ds(
        &osd_client,
        &onvif_media::GetOSDs {
            configuration_token: onvif_xsd::ReferenceToken(String::new()),
        },
    ) {
        supported.push("osd");
        let osds = resp
            .os_ds
            .iter()
            .take(MAX_ONVIF_OSDS)
            .map(onvif_osd_json)
            .collect::<Vec<_>>();
        settings.insert("osd".to_owned(), json!({ "osds": osds }));
    }
    Ok(DeviceSnapshot {
        protocol: CameraProtocol::Onvif,
        supported_sections: supported,
        settings,
    })
}

fn onvif_encoder_json(
    config: &onvif_xsd::VideoEncoderConfiguration,
    options: Option<Value>,
) -> Value {
    json!({
        "token": config.token.0,
        "name": config.name.0,
        "encoding": format!("{:?}", config.encoding),
        "width": config.resolution.width,
        "height": config.resolution.height,
        "quality": config.quality,
        "frame_rate_limit": config.rate_control.as_ref().map(|rc| rc.frame_rate_limit),
        "bitrate_limit": config.rate_control.as_ref().map(|rc| rc.bitrate_limit),
        "gov_length": config
            .h264
            .as_ref()
            .map(|h| h.gov_length)
            .or_else(|| config.mpeg4.as_ref().map(|m| m.gov_length)),
        "options": options,
    })
}

fn onvif_encoder_options_json(options: &onvif_xsd::VideoEncoderConfigurationOptions) -> Value {
    let h264 = options.h264.as_ref().map(|h264| {
        let resolutions = h264
            .resolutions_available
            .iter()
            .map(|res| json!({ "width": res.width, "height": res.height }))
            .collect::<Vec<_>>();
        json!({
            "resolutions": resolutions,
            "frame_rate_range": [h264.frame_rate_range.min, h264.frame_rate_range.max],
            "gov_length_range": [h264.gov_length_range.min, h264.gov_length_range.max],
        })
    });
    json!({
        "quality_range": [options.quality_range.min, options.quality_range.max],
        "h264": h264,
    })
}

fn onvif_osd_json(osd: &onvif_xsd::Osdconfiguration) -> Value {
    json!({
        "token": osd.token.0,
        "type": format!("{:?}", osd._type),
        "plain_text": osd.text_string.as_ref().and_then(|text| text.plain_text.as_deref()),
    })
}

struct OnvifEncoderRequest {
    token_filter: Option<String>,
    quality: Option<f64>,
    frame_rate_limit: Option<i32>,
    bitrate_limit: Option<i32>,
    width: Option<i32>,
    height: Option<i32>,
    keyframe_spec: Option<KeyframeSpec>,
}

impl OnvifEncoderRequest {
    const fn has_video_fields(&self) -> bool {
        self.quality.is_some()
            || self.frame_rate_limit.is_some()
            || self.bitrate_limit.is_some()
            || self.width.is_some()
            || self.height.is_some()
    }

    const fn is_keyframe_only_all(&self) -> bool {
        self.token_filter.is_none()
            && !self.has_video_fields()
            && matches!(
                self.keyframe_spec,
                Some(KeyframeSpec::Lowest | KeyframeSpec::IntervalSecs(_))
            )
    }
}

enum OnvifEncoderPlan {
    Applied {
        before: Value,
        after: Value,
        configs: Vec<onvif_xsd::VideoEncoderConfiguration>,
    },
    Unsupported,
}

fn parse_onvif_encoder_request(
    obj: &Map<String, Value>,
) -> Result<OnvifEncoderRequest, ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "token",
            "quality",
            "frame_rate_limit",
            "bitrate_limit",
            "width",
            "height",
            "gov_length",
            "keyframe_interval_secs",
            "keyframe_interval",
        ],
        "encoder",
    )?;
    let req = OnvifEncoderRequest {
        token_filter: optional_printable_str(obj, "token", 64)?,
        quality: optional_f64(obj, "quality")?,
        frame_rate_limit: optional_i32(obj, "frame_rate_limit")?,
        bitrate_limit: optional_i32(obj, "bitrate_limit")?,
        width: optional_i32(obj, "width")?,
        height: optional_i32(obj, "height")?,
        keyframe_spec: parse_keyframe_spec(obj, u32::try_from(ONVIF_GOV_MAX).unwrap_or(1_000))?,
    };
    if !req.has_video_fields() && req.keyframe_spec.is_none() {
        return Err(invalid(
            "encoder update must specify video or keyframe settings",
        ));
    }
    Ok(req)
}

fn prevalidate_onvif_requested(
    requested: &Map<String, Value>,
) -> Result<Option<OnvifEncoderRequest>, ControlCommandError> {
    let mut encoder_req = None;
    for (section, value) in requested {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        if section == "encoder" {
            encoder_req = Some(parse_onvif_encoder_request(obj)?);
        } else if section == "osd" {
            reject_unknown_keys(obj, &["token", "plain_text"], "osd")?;
        }
    }
    Ok(encoder_req)
}

fn build_onvif_plan(
    endpoint: &OnvifMediaEndpoint,
    requested: &Map<String, Value>,
    prevalidated_encoder: Option<&OnvifEncoderRequest>,
    outcome: &mut UpdateOutcome,
    deadline: Instant,
) -> Result<
    (
        Vec<onvif_xsd::VideoEncoderConfiguration>,
        Option<onvif_xsd::Osdconfiguration>,
    ),
    ControlCommandError,
> {
    let mut pending_encoders = Vec::new();
    let mut pending_osd = None;
    for (section, value) in requested {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "encoder" => {
                let req = prevalidated_encoder.ok_or_else(|| invalid("encoder request missing"))?;
                match plan_onvif_encoders(endpoint, req, deadline)? {
                    OnvifEncoderPlan::Applied {
                        before,
                        after,
                        configs,
                    } => {
                        outcome.diff_before.insert("encoder".to_owned(), before);
                        outcome.diff_after.insert("encoder".to_owned(), after);
                        outcome.applied_sections.push("encoder".to_owned());
                        outcome.restart_or_reconnect_expected = !configs.is_empty();
                        pending_encoders = configs;
                    }
                    OnvifEncoderPlan::Unsupported => outcome.unsupported.push("encoder".to_owned()),
                }
            }
            "osd" => {
                let (before, osd) = plan_onvif_osd(endpoint, obj, deadline)?;
                outcome.diff_before.insert("osd".to_owned(), before);
                outcome
                    .diff_after
                    .insert("osd".to_owned(), onvif_osd_json(&osd));
                outcome.applied_sections.push("osd".to_owned());
                pending_osd = Some(osd);
            }
            _ => outcome.unsupported.push(section.clone()),
        }
    }
    Ok((pending_encoders, pending_osd))
}

fn update_onvif_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let prevalidated_encoder =
        prevalidate_onvif_requested(requested).map_err(PartialWriteError::from_error)?;
    let endpoint =
        resolve_onvif_media_endpoint(camera, deadline).map_err(PartialWriteError::from_error)?;
    let mut outcome = UpdateOutcome {
        validated: false,
        diff_before: Map::new(),
        diff_after: Map::new(),
        unsupported: Vec::new(),
        applied_sections: Vec::new(),
        verified_settings: Map::new(),
        warnings: Vec::new(),
        restart_or_reconnect_expected: false,
    };
    let (pending_encoders, pending_osd) = build_onvif_plan(
        &endpoint,
        requested,
        prevalidated_encoder.as_ref(),
        &mut outcome,
        deadline,
    )
    .map_err(PartialWriteError::from_error)?;
    outcome.validated = !outcome.applied_sections.is_empty();
    if dry_run {
        return Ok(outcome);
    }
    if !outcome.validated {
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable via ONVIF",
        )));
    }
    apply_onvif_updates(&endpoint, pending_encoders, pending_osd, deadline)?;
    (outcome.verified_settings, outcome.warnings) = collect_verified_sections(
        read_onvif_snapshot(&endpoint, deadline),
        &outcome.applied_sections,
    );
    Ok(outcome)
}

fn plan_onvif_encoders(
    endpoint: &OnvifMediaEndpoint,
    req: &OnvifEncoderRequest,
    deadline: Instant,
) -> Result<OnvifEncoderPlan, ControlCommandError> {
    let client = endpoint.client(deadline)?;
    let configs = onvif_media::get_video_encoder_configurations(
        &client,
        &onvif_media::GetVideoEncoderConfigurations {},
    )
    .map_err(|_| unavailable("ONVIF GetVideoEncoderConfigurations failed"))?
    .configurations;
    let keyframe_only_all = req.is_keyframe_only_all();
    let selected: Vec<_> = if keyframe_only_all {
        configs.into_iter().take(MAX_ONVIF_CONFIGS).collect()
    } else {
        vec![
            configs
                .into_iter()
                .find(|cfg| {
                    req.token_filter
                        .as_deref()
                        .is_none_or(|token| cfg.token.0 == token)
                })
                .ok_or_else(|| {
                    invalid("matching ONVIF video encoder configuration was not found")
                })?,
        ]
    };
    if selected.is_empty() {
        return Err(invalid(
            "matching ONVIF video encoder configuration was not found",
        ));
    }
    collect_onvif_encoder_updates(endpoint, req, selected, keyframe_only_all, deadline)
}

fn collect_onvif_encoder_updates(
    endpoint: &OnvifMediaEndpoint,
    req: &OnvifEncoderRequest,
    selected: Vec<onvif_xsd::VideoEncoderConfiguration>,
    keyframe_only_all: bool,
    deadline: Instant,
) -> Result<OnvifEncoderPlan, ControlCommandError> {
    let (mut before_list, mut after_list, mut updated) = (
        Vec::with_capacity(selected.len()),
        Vec::with_capacity(selected.len()),
        Vec::with_capacity(selected.len()),
    );
    for mut config in selected {
        let supports_gov = config.h264.is_some() || config.mpeg4.is_some();
        if req.keyframe_spec.is_some() && !supports_gov {
            if keyframe_only_all {
                continue;
            }
            if !req.has_video_fields() {
                return Ok(OnvifEncoderPlan::Unsupported);
            }
            return Err(invalid(
                "encoder configuration does not support gov_length or keyframe interval",
            ));
        }
        let opt_client = endpoint.client(deadline)?;
        let options = onvif_media::get_video_encoder_configuration_options(
            &opt_client,
            &onvif_media::GetVideoEncoderConfigurationOptions {
                configuration_token: Some(onvif_xsd::ReferenceToken(config.token.0.clone())),
                profile_token: None,
            },
        )
        .ok()
        .map(|resp| resp.options);
        before_list.push(onvif_encoder_json(
            &config,
            options.as_ref().map(onvif_encoder_options_json),
        ));
        let changed = apply_onvif_encoder_request(req, &mut config, options.as_ref())?;
        after_list.push(onvif_encoder_json(&config, None));
        if changed {
            updated.push(config);
        }
    }
    if before_list.is_empty() {
        return Ok(OnvifEncoderPlan::Unsupported);
    }
    let (before, after) = if keyframe_only_all {
        (
            json!({ "configurations": before_list }),
            json!({ "configurations": after_list }),
        )
    } else {
        (
            before_list.into_iter().next().unwrap_or(Value::Null),
            after_list.into_iter().next().unwrap_or(Value::Null),
        )
    };
    Ok(OnvifEncoderPlan::Applied {
        before,
        after,
        configs: updated,
    })
}

struct OnvifEncodingBounds<'a> {
    resolutions: &'a [onvif_xsd::VideoResolution],
    fps_range: Option<(i32, i32)>,
    gov_range: Option<(i32, i32)>,
}

fn bounded_i32_range(range: &onvif_xsd::IntRange, floor: i32, ceiling: i32) -> Option<(i32, i32)> {
    (range.min >= floor && range.min <= range.max && range.min <= ceiling)
        .then_some((range.min, range.max.min(ceiling)))
}

fn select_onvif_encoding_bounds<'a>(
    encoding: &onvif_xsd::VideoEncoding,
    options: Option<&'a onvif_xsd::VideoEncoderConfigurationOptions>,
) -> OnvifEncodingBounds<'a> {
    let empty = OnvifEncodingBounds {
        resolutions: &[],
        fps_range: None,
        gov_range: None,
    };
    let Some(opts) = options else {
        return empty;
    };
    match encoding {
        onvif_xsd::VideoEncoding::H264 => {
            opts.h264.as_ref().map_or(empty, |h| OnvifEncodingBounds {
                resolutions: &h.resolutions_available,
                fps_range: bounded_i32_range(&h.frame_rate_range, ONVIF_FPS_MIN, ONVIF_FPS_MAX),
                gov_range: bounded_i32_range(&h.gov_length_range, ONVIF_GOV_MIN, ONVIF_GOV_MAX),
            })
        }
        onvif_xsd::VideoEncoding::Jpeg => {
            opts.jpeg.as_ref().map_or(empty, |j| OnvifEncodingBounds {
                resolutions: &j.resolutions_available,
                fps_range: bounded_i32_range(&j.frame_rate_range, ONVIF_FPS_MIN, ONVIF_FPS_MAX),
                gov_range: None,
            })
        }
        onvif_xsd::VideoEncoding::Mpeg4 => {
            opts.mpeg4.as_ref().map_or(empty, |m| OnvifEncodingBounds {
                resolutions: &m.resolutions_available,
                fps_range: bounded_i32_range(&m.frame_rate_range, ONVIF_FPS_MIN, ONVIF_FPS_MAX),
                gov_range: bounded_i32_range(&m.gov_length_range, ONVIF_GOV_MIN, ONVIF_GOV_MAX),
            })
        }
        onvif_xsd::VideoEncoding::__Unknown__(_) => empty,
    }
}

fn onvif_quality_bounds(
    options: Option<&onvif_xsd::VideoEncoderConfigurationOptions>,
) -> (f64, f64) {
    options
        .and_then(|opts| {
            let min = f64::from(opts.quality_range.min).max(ONVIF_QUALITY_MIN);
            let max = f64::from(opts.quality_range.max).min(ONVIF_QUALITY_MAX);
            (min <= max).then_some((min, max))
        })
        .unwrap_or((ONVIF_QUALITY_MIN, ONVIF_QUALITY_MAX))
}

#[cfg(test)]
fn apply_onvif_encoder_fields(
    obj: &Map<String, Value>,
    config: &mut onvif_xsd::VideoEncoderConfiguration,
    options: Option<&onvif_xsd::VideoEncoderConfigurationOptions>,
) -> Result<(), ControlCommandError> {
    let req = parse_onvif_encoder_request(obj)?;
    apply_onvif_encoder_request(&req, config, options).map(|_| ())
}

fn apply_onvif_encoder_request(
    req: &OnvifEncoderRequest,
    config: &mut onvif_xsd::VideoEncoderConfiguration,
    options: Option<&onvif_xsd::VideoEncoderConfigurationOptions>,
) -> Result<bool, ControlCommandError> {
    let bounds = select_onvif_encoding_bounds(&config.encoding, options);
    let mut changed = false;
    if let Some(quality) = req.quality {
        let (min, max) = onvif_quality_bounds(options);
        if quality < min || quality > max {
            return Err(invalid(&format!(
                "encoder.quality must be within range {min}..={max}"
            )));
        }
        if (config.quality - quality).abs() > 1e-6 {
            config.quality = quality;
            changed = true;
        }
    }
    if let Some(fps) = req.frame_rate_limit {
        let (min, max) = bounds.fps_range.unwrap_or((ONVIF_FPS_MIN, ONVIF_FPS_MAX));
        if fps < min || fps > max {
            return Err(invalid(&format!(
                "encoder.frame_rate_limit must be within range {min}..={max}"
            )));
        }
        let had_rc = config.rate_control.is_some();
        let rc = config.rate_control.get_or_insert_with(Default::default);
        if !had_rc || rc.frame_rate_limit != fps {
            rc.frame_rate_limit = fps;
            changed = true;
        }
    }
    if let Some(bitrate) = req.bitrate_limit {
        if !(1..=100_000).contains(&bitrate) {
            return Err(invalid(
                "encoder.bitrate_limit must be between 1 and 100000",
            ));
        }
        let had_rc = config.rate_control.is_some();
        let rc = config.rate_control.get_or_insert_with(Default::default);
        if !had_rc || rc.bitrate_limit != bitrate {
            rc.bitrate_limit = bitrate;
            changed = true;
        }
    }
    let res_gov_changed = apply_onvif_resolution_and_gov(req, config, &bounds)?;
    Ok(changed || res_gov_changed)
}

fn apply_onvif_resolution_and_gov(
    req: &OnvifEncoderRequest,
    config: &mut onvif_xsd::VideoEncoderConfiguration,
    bounds: &OnvifEncodingBounds<'_>,
) -> Result<bool, ControlCommandError> {
    let mut changed = false;
    if req.width.is_some() || req.height.is_some() {
        let next_w = req.width.unwrap_or(config.resolution.width);
        let next_h = req.height.unwrap_or(config.resolution.height);
        if !(ONVIF_DIMENSION_MIN..=ONVIF_DIMENSION_MAX).contains(&next_w)
            || !(ONVIF_DIMENSION_MIN..=ONVIF_DIMENSION_MAX).contains(&next_h)
        {
            return Err(invalid(&format!(
                "encoder width and height must be between {ONVIF_DIMENSION_MIN} and {ONVIF_DIMENSION_MAX}"
            )));
        }
        if !bounds.resolutions.is_empty()
            && !bounds
                .resolutions
                .iter()
                .any(|res| res.width == next_w && res.height == next_h)
        {
            return Err(invalid(
                "encoder resolution is not in camera-supported resolutions",
            ));
        }
        if config.resolution.width != next_w || config.resolution.height != next_h {
            config.resolution.width = next_w;
            config.resolution.height = next_h;
            changed = true;
        }
    }
    if let Some(spec) = req.keyframe_spec {
        let (min, max) = bounds.gov_range.unwrap_or((ONVIF_GOV_MIN, ONVIF_GOV_MAX));
        let gov = compute_onvif_target_gov(spec, config, min, max)?;
        if let Some(h264) = config.h264.as_mut()
            && h264.gov_length != gov
        {
            h264.gov_length = gov;
            changed = true;
        }
        if let Some(mpeg4) = config.mpeg4.as_mut()
            && mpeg4.gov_length != gov
        {
            mpeg4.gov_length = gov;
            changed = true;
        }
    }
    Ok(changed)
}

fn compute_onvif_target_gov(
    spec: KeyframeSpec,
    config: &onvif_xsd::VideoEncoderConfiguration,
    min: i32,
    max: i32,
) -> Result<i32, ControlCommandError> {
    let secs = match spec {
        KeyframeSpec::GovLength(g) => {
            let g_i32 = i32::try_from(g).map_err(|_| invalid("encoder.gov_length is invalid"))?;
            if !(min..=max).contains(&g_i32) {
                return Err(invalid(&format!(
                    "encoder.gov_length must be within range {min}..={max}"
                )));
            }
            return Ok(g_i32);
        }
        KeyframeSpec::Lowest => 1i32,
        KeyframeSpec::IntervalSecs(s) => i32::try_from(s).unwrap_or(i32::MAX),
    };
    let fps = config
        .rate_control
        .as_ref()
        .map(|rc| rc.frame_rate_limit)
        .filter(|f| *f > 0);
    Ok(fps
        .map_or(min, |f| secs.saturating_mul(f).max(1))
        .clamp(min, max))
}

fn plan_onvif_osd(
    endpoint: &OnvifMediaEndpoint,
    obj: &Map<String, Value>,
    deadline: Instant,
) -> Result<(Value, onvif_xsd::Osdconfiguration), ControlCommandError> {
    reject_unknown_keys(obj, &["token", "plain_text"], "osd")?;
    let token = optional_printable_str(obj, "token", 64)?
        .ok_or_else(|| invalid("osd.token is required"))?;
    let plain_text = optional_printable_str(obj, "plain_text", MAX_OSD_CHARS)?
        .ok_or_else(|| invalid("osd.plain_text is required"))?;
    let client = endpoint.client(deadline)?;
    let osds = onvif_media::get_os_ds(
        &client,
        &onvif_media::GetOSDs {
            configuration_token: onvif_xsd::ReferenceToken(String::new()),
        },
    )
    .map_err(|_| unavailable("ONVIF GetOSDs failed"))?
    .os_ds;
    let mut target = osds
        .into_iter()
        .find(|osd| osd.token.0 == token)
        .ok_or_else(|| invalid("matching ONVIF OSD token was not found"))?;
    let before = onvif_osd_json(&target);
    let text_cfg = target.text_string.get_or_insert_with(Default::default);
    text_cfg.plain_text = Some(plain_text);
    Ok((before, target))
}

fn apply_onvif_updates(
    endpoint: &OnvifMediaEndpoint,
    encoders: Vec<onvif_xsd::VideoEncoderConfiguration>,
    osd: Option<onvif_xsd::Osdconfiguration>,
    deadline: Instant,
) -> Result<(), PartialWriteError> {
    let mut applied = Vec::new();
    for configuration in encoders {
        let client = endpoint
            .client(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "encoder", err))?;
        onvif_media::set_video_encoder_configuration(
            &client,
            &onvif_media::SetVideoEncoderConfiguration {
                configuration,
                force_persistence: true,
            },
        )
        .map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "encoder",
                unavailable("ONVIF SetVideoEncoderConfiguration failed"),
            )
        })?;
        record_applied_section(&mut applied, "encoder");
    }
    if let Some(osd) = osd {
        let client = endpoint
            .client(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "osd", err))?;
        onvif_media::set_osd(&client, &onvif_media::SetOSD { osd }).map_err(|_| {
            PartialWriteError::at_section(
                applied.clone(),
                "osd",
                unavailable("ONVIF SetOSD failed"),
            )
        })?;
        record_applied_section(&mut applied, "osd");
    }
    Ok(())
}

struct TapoReadState {
    snapshot: DeviceSnapshot,
    motion: Option<TapoMotionConfig>,
    alarm: Option<TapoAlarmConfig>,
    ai_detectors: std::collections::BTreeMap<TapoAiDetectorKind, TapoDetectorConfig>,
    white_lamp: Option<TapoWhiteLampConfig>,
    presets: Vec<TapoPreset>,
}

#[derive(Default)]
struct TapoPlan {
    speaker_volume: Option<u8>,
    mic_volume: Option<u8>,
    privacy_mode: Option<bool>,
    night_vision_mode: Option<TapoNightVisionMode>,
    white_lamp: Option<(bool, Option<u8>)>,
    motion_enabled: Option<bool>,
    alarm_enabled: Option<bool>,
    ai_detectors: Vec<(TapoAiDetectorKind, bool, Option<String>)>,
    goto_preset: Option<String>,
    sections: Vec<String>,
    unsupported: Vec<String>,
    diff_before: Map<String, Value>,
    diff_after: Map<String, Value>,
}

fn read_tapo_settings(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    read_tapo_state(camera, deadline).map(|state| state.snapshot)
}

fn read_tapo_state(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<TapoReadState, ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    let (is_klap, client) = tapo_client(camera)?;
    let child_id = tapo_child_id(camera);
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();

    read_tapo_encoder(
        camera,
        &client,
        child_id,
        &mut supported,
        &mut settings,
        deadline,
    )?;
    let white_lamp = read_tapo_imaging_and_lighting(
        camera,
        &client,
        child_id,
        &mut supported,
        &mut settings,
        deadline,
    )?;
    let (motion, alarm, ai_detectors) = read_tapo_motion_and_alarm(
        camera,
        &client,
        child_id,
        &mut supported,
        &mut settings,
        deadline,
    )?;
    let presets = read_tapo_ptz(
        camera,
        &client,
        child_id,
        is_klap,
        &mut supported,
        &mut settings,
        deadline,
    )?;
    if !supported.contains(&"ptz")
        && let Some(ptz) = read_camera_ptz_section(camera)
    {
        supported.push("ptz");
        settings.insert("ptz".to_owned(), ptz);
    }
    Ok(TapoReadState {
        snapshot: DeviceSnapshot {
            protocol: CameraProtocol::Tapo,
            supported_sections: supported,
            settings,
        },
        motion,
        alarm,
        ai_detectors,
        white_lamp,
        presets,
    })
}

fn read_tapo_imaging_and_lighting(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    supported: &mut Vec<&'static str>,
    settings: &mut Map<String, Value>,
    deadline: Instant,
) -> Result<Option<TapoWhiteLampConfig>, ControlCommandError> {
    let night_vision = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_night_vision(None),
        parse_tapo_night_vision_mode,
        deadline,
    )?;
    let privacy = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_lens_mask(),
        |val| TapoPrivacyConfig::from_json(&val),
        deadline,
    )?;
    if privacy.is_some() || night_vision.is_some() {
        supported.push("imaging");
        settings.insert(
            "imaging".to_owned(),
            json!({
                "privacy_mode": privacy.map(|cfg| cfg.enabled),
                "night_vision_mode": night_vision,
            }),
        );
    }
    let white_lamp = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_white_lamp(None),
        |val| TapoWhiteLampConfig::from_json(&val, None),
        deadline,
    )?;
    if white_lamp.is_some() || night_vision.is_some() {
        supported.push("lighting");
        settings.insert(
            "lighting".to_owned(),
            tapo_lighting_json(white_lamp.as_ref(), night_vision.as_deref()),
        );
    }
    Ok(white_lamp)
}

type TapoMotionReadTuple = (
    Option<TapoMotionConfig>,
    Option<TapoAlarmConfig>,
    std::collections::BTreeMap<TapoAiDetectorKind, TapoDetectorConfig>,
);

fn read_tapo_motion_and_alarm(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    supported: &mut Vec<&'static str>,
    settings: &mut Map<String, Value>,
    deadline: Instant,
) -> Result<TapoMotionReadTuple, ControlCommandError> {
    let motion = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_motion_detection(None),
        |val| TapoMotionConfig::from_json(&val, None),
        deadline,
    )?;
    let alarm = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_alarm(),
        |val| TapoAlarmConfig::from_json(&val),
        deadline,
    )?;
    let mut ai_detectors = std::collections::BTreeMap::new();
    for kind in TapoAiDetectorKind::ALL {
        if let Some(cfg) = tapo_probe_sub(
            camera,
            client,
            child_id,
            tapo_probe_ai_detector(kind, None),
            |val| kind.parse_response(&val, None),
            deadline,
        )? {
            ai_detectors.insert(kind, cfg);
        }
    }
    if motion.is_some() || alarm.is_some() || !ai_detectors.is_empty() {
        supported.push("motion");
        settings.insert(
            "motion".to_owned(),
            tapo_motion_json(motion.as_ref(), alarm.as_ref(), &ai_detectors),
        );
    }
    Ok((motion, alarm, ai_detectors))
}

fn tapo_probe_sub<T>(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    req: tapo::legacy::BatchSubRequest,
    parse: impl FnOnce(Value) -> Result<T, TapoError>,
    deadline: Instant,
) -> Result<Option<T>, ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    match execute_tapo_subrequest(client, child_id, req, RequestIdempotency::IdempotentRead) {
        Ok(val) => parse(val)
            .map(Some)
            .map_err(|err| map_tapo_control_error(camera, &err)),
        Err(err) if err.is_unsupported() => Ok(None),
        Err(err) => Err(map_tapo_control_error(camera, &err)),
    }
}

fn tapo_probe_json<T>(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    req: Value,
    parse: impl FnOnce(Value) -> Result<T, TapoError>,
    deadline: Instant,
) -> Result<Option<T>, ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    match execute_tapo_json(client, child_id, req, RequestIdempotency::IdempotentRead) {
        Ok(val) => parse(val)
            .map(Some)
            .map_err(|err| map_tapo_control_error(camera, &err)),
        Err(err) if err.is_unsupported() => Ok(None),
        Err(err) => Err(map_tapo_control_error(camera, &err)),
    }
}

fn parse_tapo_night_vision_mode(val: Value) -> Result<String, TapoError> {
    let image = val.get("image").unwrap_or(&val);
    let mode = image
        .pointer("/switch/night_vision_mode")
        .or_else(|| {
            image
                .get("switch_chn")
                .and_then(Value::as_object)
                .and_then(|map| map.values().next())
                .and_then(|entry| entry.get("night_vision_mode"))
        })
        .and_then(Value::as_str)
        .ok_or_else(|| TapoError::new(TapoErrorKind::MalformedResponse))?;
    Ok(mode.to_owned())
}

fn read_tapo_encoder(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    supported: &mut Vec<&'static str>,
    settings: &mut Map<String, Value>,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let qualities = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_video_qualities(),
        |val| TapoVideoQuality::list_from_json(&val),
        deadline,
    )?;
    let audio = tapo_probe_sub(
        camera,
        client,
        child_id,
        tapo_probe_audio_config(),
        |val| TapoAudioConfig::from_json(&val),
        deadline,
    )?;
    if qualities.is_none() && audio.is_none() {
        return Ok(());
    }
    supported.push("encoder");
    let streams = qualities
        .unwrap_or_default()
        .into_iter()
        .map(|q| {
            json!({
                "stream": q.stream,
                "codec": q.codec,
                "resolution": q.resolution,
                "width": q.width,
                "height": q.height,
                "fps": q.fps,
                "bitrate_kbps": q.bitrate_kbps,
            })
        })
        .collect::<Vec<_>>();
    let audio_json = audio.as_ref().map(|cfg| {
        json!({
            "speaker_volume": cfg.speaker.as_ref().and_then(|s| s.volume),
            "mic_volume": cfg.microphone.as_ref().and_then(|m| m.volume),
            "record_audio_enabled": cfg.record_audio_enabled,
        })
    });
    settings.insert(
        "encoder".to_owned(),
        json!({
            "streams": streams,
            "audio": audio_json,
            "ranges": { "speaker_volume": [0, 100], "mic_volume": [0, 100] },
        }),
    );
    Ok(())
}

fn read_tapo_ptz(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    is_klap: bool,
    supported: &mut Vec<&'static str>,
    settings: &mut Map<String, Value>,
    deadline: Instant,
) -> Result<Vec<TapoPreset>, ControlCommandError> {
    let motor = tapo_probe_json(
        camera,
        client,
        child_id,
        tapo_probe_motor_capability(),
        |val| TapoMotorCapability::from_json(&val),
        deadline,
    )?;
    let presets = if is_klap {
        None
    } else {
        tapo_probe_sub(
            camera,
            client,
            child_id,
            tapo_probe_presets(),
            |val| TapoPreset::list_from_json(&val),
            deadline,
        )?
    };
    let motor_supported = motor.as_ref().is_some_and(|cap| {
        cap.step_supported
            || cap.continuous_supported
            || cap.pan_range.is_some()
            || cap.tilt_range.is_some()
    });
    let preset_list = presets.unwrap_or_default();
    if !motor_supported && preset_list.is_empty() {
        return Ok(Vec::new());
    }
    supported.push("ptz");
    let presets_json = preset_list
        .iter()
        .map(|preset| json!({ "id": preset.id, "name": preset.name }))
        .collect::<Vec<_>>();
    settings.insert(
        "ptz".to_owned(),
        json!({
            "pan_range": motor.as_ref().and_then(|cap| cap.pan_range),
            "tilt_range": motor.as_ref().and_then(|cap| cap.tilt_range),
            "step_supported": motor.as_ref().is_some_and(|cap| cap.step_supported),
            "continuous_supported": motor.as_ref().is_some_and(|cap| cap.continuous_supported),
            "presets": presets_json,
        }),
    );
    Ok(preset_list)
}

fn tapo_lighting_json(
    white_lamp: Option<&TapoWhiteLampConfig>,
    night_vision: Option<&str>,
) -> Value {
    let lamp = white_lamp.map(|cfg| {
        json!({
            "force_state": cfg.force_state,
            "intensity_level": cfg.intensity_level,
            "force_time_secs": cfg.force_time_secs,
        })
    });
    json!({
        "white_lamp": lamp,
        "night_vision_mode": night_vision,
        "options": {
            "night_vision_mode": ["inf", "wtl", "smart", "off"],
            "white_lamp_intensity": [1, 100],
        },
    })
}

fn tapo_motion_json(
    motion: Option<&TapoMotionConfig>,
    alarm: Option<&TapoAlarmConfig>,
    ai_detectors: &std::collections::BTreeMap<TapoAiDetectorKind, TapoDetectorConfig>,
) -> Value {
    let mut ai_map = Map::new();
    for (kind, cfg) in ai_detectors {
        ai_map.insert(
            kind.key().to_owned(),
            json!({
                "enabled": cfg.enabled,
                "sensitivity": cfg.sensitivity,
            }),
        );
    }
    let ai_entry = |kind: TapoAiDetectorKind| {
        ai_detectors
            .get(&kind)
            .map_or((false, false, None), |cfg| (true, true, Some(cfg.enabled)))
    };
    let detections = canonical_detections_map(&[
        (
            "motion",
            (
                motion.is_some(),
                motion.is_some(),
                motion.map(|cfg| cfg.enabled),
            ),
        ),
        ("person", ai_entry(TapoAiDetectorKind::People)),
        ("vehicle", ai_entry(TapoAiDetectorKind::Vehicle)),
        ("animal", ai_entry(TapoAiDetectorKind::Pet)),
        ("package", ai_entry(TapoAiDetectorKind::Package)),
        ("line_crossing", ai_entry(TapoAiDetectorKind::LineCrossing)),
        ("tamper", ai_entry(TapoAiDetectorKind::Tamper)),
    ]);
    json!({
        "enabled": motion.map(|cfg| cfg.enabled),
        "digital_sensitivity": motion.and_then(|cfg| cfg.digital_sensitivity.as_deref()),
        "sensitivity": motion.and_then(|cfg| cfg.sensitivity.as_deref()),
        "alarm": alarm.map(|cfg| json!({
            "enabled": cfg.enabled,
            "alarm_mode": cfg.alarm_mode,
            "alarm_volume": cfg.alarm_volume,
            "alarm_duration": cfg.alarm_duration,
        })),
        "ai_detection": ai_map,
        "detections": detections,
    })
}

fn update_tapo_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let _ = remaining_timeout(deadline).map_err(PartialWriteError::from_error)?;
    let (_, client) = tapo_client(camera).map_err(PartialWriteError::from_error)?;
    let child_id = tapo_child_id(camera);
    let before = read_tapo_state(camera, deadline).map_err(PartialWriteError::from_error)?;
    let plan = build_tapo_plan(&before, requested).map_err(PartialWriteError::from_error)?;
    if dry_run {
        return Ok(UpdateOutcome {
            validated: !plan.sections.is_empty(),
            diff_before: plan.diff_before,
            diff_after: plan.diff_after,
            unsupported: plan.unsupported,
            applied_sections: plan.sections,
            verified_settings: Map::new(),
            warnings: Vec::new(),
            restart_or_reconnect_expected: false,
        });
    }
    if plan.sections.is_empty() {
        return Err(PartialWriteError::from_error(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "none of the requested sections are writable on this Tapo camera",
        )));
    }
    apply_tapo_plan(camera, &client, child_id, &before, &plan, deadline)?;
    let after = read_tapo_settings(camera, deadline);
    let (verified, warnings) = collect_verified_sections(after, &plan.sections);
    verify_tapo_motion_readback(
        plan.motion_enabled,
        &plan.ai_detectors,
        &verified,
        &plan.sections,
    )?;
    Ok(UpdateOutcome {
        validated: true,
        diff_before: plan.diff_before,
        diff_after: plan.diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified,
        warnings,
        restart_or_reconnect_expected: false,
    })
}

fn verify_tapo_motion_readback(
    expected_enabled: Option<bool>,
    expected_ai: &[(TapoAiDetectorKind, bool, Option<String>)],
    verified: &Map<String, Value>,
    applied_sections: &[String],
) -> Result<(), PartialWriteError> {
    if let Some(expected) = expected_enabled {
        let actual = verified
            .get("motion")
            .and_then(|m| m.get("enabled"))
            .and_then(Value::as_bool);
        if actual != Some(expected) {
            return Err(PartialWriteError::at_section(
                applied_sections.to_vec(),
                "motion",
                ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    502,
                    format!("Tapo motion state was {actual:?} after requesting {expected}"),
                ),
            ));
        }
    }
    for &(kind, expected, _) in expected_ai {
        let actual = verified
            .get("motion")
            .and_then(|m| m.get("ai_detection"))
            .and_then(|ai| ai.get(kind.key()))
            .and_then(|item| item.get("enabled"))
            .and_then(Value::as_bool);
        if actual != Some(expected) {
            return Err(PartialWriteError::at_section(
                applied_sections.to_vec(),
                "motion",
                ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    502,
                    format!(
                        "Tapo {} detection state was {actual:?} after requesting {expected}",
                        kind.key()
                    ),
                ),
            ));
        }
    }
    Ok(())
}

fn build_tapo_plan(
    before: &TapoReadState,
    requested: &Map<String, Value>,
) -> Result<TapoPlan, ControlCommandError> {
    let mut plan = TapoPlan::default();
    for (section, value) in requested {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "encoder" => plan_tapo_encoder(before, obj, &mut plan)?,
            "imaging" => plan_tapo_imaging(before, obj, &mut plan)?,
            "lighting" => plan_tapo_lighting(before, obj, &mut plan)?,
            "motion" => plan_tapo_motion(before, obj, &mut plan)?,
            "ptz" => plan_tapo_ptz(before, obj, &mut plan)?,
            _ => plan.unsupported.push(section.clone()),
        }
    }
    Ok(plan)
}

fn plan_tapo_encoder(
    before: &TapoReadState,
    obj: &Map<String, Value>,
    plan: &mut TapoPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["speaker_volume", "mic_volume", "audio"], "encoder")?;
    let source = if let Some(audio_val) = obj.get("audio").filter(|v| !v.is_null()) {
        let audio = audio_val
            .as_object()
            .ok_or_else(|| invalid("encoder.audio must be a JSON object"))?;
        reject_unknown_keys(audio, &["speaker_volume", "mic_volume"], "encoder.audio")?;
        audio
    } else {
        obj
    };
    let speaker = optional_u32_range(source, "speaker_volume", 0, 100)?
        .map(|v| u8::try_from(v).unwrap_or(100));
    let mic =
        optional_u32_range(source, "mic_volume", 0, 100)?.map(|v| u8::try_from(v).unwrap_or(100));
    if speaker.is_none() && mic.is_none() {
        return Err(invalid(
            "encoder update must specify speaker_volume or mic_volume",
        ));
    }
    if !before.snapshot.supported_sections.contains(&"encoder") {
        plan.unsupported.push("encoder".to_owned());
        return Ok(());
    }
    plan.speaker_volume = speaker;
    plan.mic_volume = mic;
    record_tapo_section_diff(before, plan, "encoder", obj);
    Ok(())
}

fn plan_tapo_imaging(
    before: &TapoReadState,
    obj: &Map<String, Value>,
    plan: &mut TapoPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["privacy_mode", "night_vision_mode"], "imaging")?;
    let privacy = optional_bool(obj, "privacy_mode")?;
    let night = optional_printable_str(obj, "night_vision_mode", 32)?
        .map(|raw| parse_tapo_night_vision_input(&raw))
        .transpose()?;
    if privacy.is_none() && night.is_none() {
        return Err(invalid(
            "imaging update must specify privacy_mode or night_vision_mode",
        ));
    }
    if !before.snapshot.supported_sections.contains(&"imaging") {
        plan.unsupported.push("imaging".to_owned());
        return Ok(());
    }
    plan.privacy_mode = privacy;
    if night.is_some() {
        plan.night_vision_mode = night;
    }
    record_tapo_section_diff(before, plan, "imaging", obj);
    Ok(())
}

fn plan_tapo_lighting(
    before: &TapoReadState,
    obj: &Map<String, Value>,
    plan: &mut TapoPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["white_lamp", "night_vision_mode"], "lighting")?;
    let night = optional_printable_str(obj, "night_vision_mode", 32)?
        .map(|raw| parse_tapo_night_vision_input(&raw))
        .transpose()?;
    let lamp = if let Some(val) = obj.get("white_lamp").filter(|v| !v.is_null()) {
        let lamp_obj = val
            .as_object()
            .ok_or_else(|| invalid("lighting.white_lamp must be a JSON object"))?;
        reject_unknown_keys(
            lamp_obj,
            &["enabled", "force_state", "intensity", "intensity_level"],
            "lighting.white_lamp",
        )?;
        let enabled = optional_bool(lamp_obj, "force_state")?
            .or(optional_bool(lamp_obj, "enabled")?)
            .or_else(|| before.white_lamp.as_ref().and_then(|cfg| cfg.force_state))
            .ok_or_else(|| invalid("lighting.white_lamp requires force_state or enabled"))?;
        let intensity = optional_u32_range(lamp_obj, "intensity_level", 1, 100)?
            .or(optional_u32_range(lamp_obj, "intensity", 1, 100)?)
            .map(|v| u8::try_from(v).unwrap_or(100));
        Some((enabled, intensity))
    } else {
        None
    };
    if night.is_none() && lamp.is_none() {
        return Err(invalid(
            "lighting update must specify white_lamp or night_vision_mode",
        ));
    }
    if lamp.is_some() && before.white_lamp.is_none() {
        plan.unsupported.push("lighting".to_owned());
        return Ok(());
    }
    if night.is_some() && !before.snapshot.supported_sections.contains(&"lighting") {
        plan.unsupported.push("lighting".to_owned());
        return Ok(());
    }
    plan.white_lamp = lamp;
    if night.is_some() {
        plan.night_vision_mode = night;
    }
    record_tapo_section_diff(before, plan, "lighting", obj);
    Ok(())
}

fn plan_tapo_motion(
    before: &TapoReadState,
    obj: &Map<String, Value>,
    plan: &mut TapoPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "enabled",
            "alarm_enabled",
            "alarm",
            "ai_detection",
            "detections",
        ],
        "motion",
    )?;
    let mut motion_enabled = optional_bool(obj, "enabled")?;
    let alarm_enabled = if let Some(alarm_val) = obj.get("alarm").filter(|v| !v.is_null()) {
        let alarm_obj = alarm_val
            .as_object()
            .ok_or_else(|| invalid("motion.alarm must be a JSON object"))?;
        reject_unknown_keys(alarm_obj, &["enabled"], "motion.alarm")?;
        optional_bool(alarm_obj, "enabled")?
    } else {
        optional_bool(obj, "alarm_enabled")?
    };
    let (mut ai_detectors, mut ai_unsupported) = parse_tapo_ai_detector_updates(before, obj)?;
    for (canonical, enabled) in parse_canonical_detections_patch(obj)? {
        if canonical == "motion" {
            motion_enabled = Some(motion_enabled.unwrap_or(enabled));
            continue;
        }
        let mapped = match canonical {
            "person" => Some(TapoAiDetectorKind::People),
            "vehicle" => Some(TapoAiDetectorKind::Vehicle),
            "animal" => Some(TapoAiDetectorKind::Pet),
            "package" => Some(TapoAiDetectorKind::Package),
            "line_crossing" => Some(TapoAiDetectorKind::LineCrossing),
            "tamper" => Some(TapoAiDetectorKind::Tamper),
            _ => None,
        };
        if let Some(kind) = mapped
            && before.ai_detectors.contains_key(&kind)
        {
            ai_detectors.push((kind, enabled, None));
        } else {
            ai_unsupported = true;
        }
    }
    if motion_enabled.is_none()
        && alarm_enabled.is_none()
        && ai_detectors.is_empty()
        && !ai_unsupported
    {
        return Err(invalid(
            "motion update must specify enabled, alarm.enabled, ai_detection, or detections",
        ));
    }
    if (motion_enabled.is_some() && before.motion.is_none())
        || (alarm_enabled.is_some() && before.alarm.is_none())
        || ai_unsupported
    {
        plan.unsupported.push("motion".to_owned());
        return Ok(());
    }
    plan.motion_enabled = motion_enabled;
    plan.alarm_enabled = alarm_enabled;
    plan.ai_detectors = ai_detectors;
    record_tapo_section_diff(before, plan, "motion", obj);
    Ok(())
}

type TapoAiUpdateList = Vec<(TapoAiDetectorKind, bool, Option<String>)>;

fn parse_tapo_ai_detector_updates(
    before: &TapoReadState,
    obj: &Map<String, Value>,
) -> Result<(TapoAiUpdateList, bool), ControlCommandError> {
    let Some(ai_val) = obj.get("ai_detection").filter(|v| !v.is_null()) else {
        return Ok((Vec::new(), false));
    };
    let ai_obj = ai_val
        .as_object()
        .ok_or_else(|| invalid("motion.ai_detection must be a JSON object"))?;
    let mut updates = Vec::new();
    for (raw_key, spec) in ai_obj {
        let kind = TapoAiDetectorKind::ALL
            .into_iter()
            .find(|k| k.key() == raw_key.as_str())
            .ok_or_else(|| invalid(&format!("unsupported motion.ai_detection.{raw_key}")))?;
        let Some(existing) = before.ai_detectors.get(&kind) else {
            return Ok((Vec::new(), true));
        };
        let (enabled, sensitivity) = match spec {
            Value::Bool(b) => (*b, None),
            Value::Object(item) => {
                reject_unknown_keys(item, &["enabled", "sensitivity"], "motion.ai_detection")?;
                let enabled = optional_bool(item, "enabled")?.unwrap_or(existing.enabled);
                let sensitivity = match item.get("sensitivity") {
                    None | Some(Value::Null) => None,
                    Some(Value::Number(num)) => Some(num.to_string()),
                    Some(_) => optional_printable_str(item, "sensitivity", 32)?,
                };
                (enabled, sensitivity)
            }
            _ => {
                return Err(invalid(&format!(
                    "motion.ai_detection.{raw_key} must be a boolean or object"
                )));
            }
        };
        updates.push((kind, enabled, sensitivity));
    }
    Ok((updates, false))
}

fn plan_tapo_ptz(
    before: &TapoReadState,
    obj: &Map<String, Value>,
    plan: &mut TapoPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(obj, &["goto_preset"], "ptz")?;
    let preset_id = match obj.get("goto_preset") {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Object(map)) => {
            reject_unknown_keys(map, &["id"], "ptz.goto_preset")?;
            match map.get("id") {
                Some(Value::String(s)) => s.trim().to_owned(),
                Some(Value::Number(n)) => n.to_string(),
                _ => return Err(invalid("ptz.goto_preset.id is required")),
            }
        }
        _ => return Err(invalid("ptz update requires goto_preset")),
    };
    if preset_id.is_empty() || preset_id.len() > 64 {
        return Err(invalid("ptz.goto_preset must be 1 to 64 characters"));
    }
    if !before.snapshot.supported_sections.contains(&"ptz") {
        plan.unsupported.push("ptz".to_owned());
        return Ok(());
    }
    let resolved = before
        .presets
        .iter()
        .find(|p| p.id == preset_id || p.name == preset_id)
        .map_or(preset_id, |p| p.id.clone());
    plan.goto_preset = Some(resolved);
    record_tapo_section_diff(before, plan, "ptz", obj);
    Ok(())
}

fn parse_tapo_night_vision_input(raw: &str) -> Result<TapoNightVisionMode, ControlCommandError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "inf" | "infrared" | "auto" | "md" => Ok(TapoNightVisionMode::Infrared),
        "wtl" | "full_color" => Ok(TapoNightVisionMode::FullColor),
        "smart" => Ok(TapoNightVisionMode::Smart),
        "off" => Ok(TapoNightVisionMode::Off),
        _ => Err(invalid("night_vision_mode must be inf, wtl, smart, or off")),
    }
}

fn record_tapo_section_diff(
    before: &TapoReadState,
    plan: &mut TapoPlan,
    section: &'static str,
    requested: &Map<String, Value>,
) {
    let prev = before
        .snapshot
        .settings
        .get(section)
        .cloned()
        .unwrap_or(Value::Null);
    plan.diff_before.insert(section.to_owned(), prev);
    plan.diff_after
        .insert(section.to_owned(), Value::Object(requested.clone()));
    plan.sections.push(section.to_owned());
}

fn apply_tapo_plan(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    before: &TapoReadState,
    plan: &TapoPlan,
    deadline: Instant,
) -> Result<(), PartialWriteError> {
    let mut applied = Vec::new();
    apply_tapo_encoder(camera, client, child_id, plan, deadline, &mut applied)?;
    apply_tapo_imaging_and_lighting(
        camera,
        client,
        child_id,
        before,
        plan,
        deadline,
        &mut applied,
    )?;
    apply_tapo_motion_and_ptz(
        camera,
        client,
        child_id,
        before,
        plan,
        deadline,
        &mut applied,
    )
}

fn apply_tapo_encoder(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    plan: &TapoPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    if let Some(volume) = plan.speaker_volume {
        let sub = tapo_set_speaker_volume(volume)
            .map_err(|err| map_tapo_partial(camera, applied, "encoder", &err))?;
        send_tapo_write_sub(camera, client, child_id, sub, deadline, applied, "encoder")?;
    }
    if let Some(volume) = plan.mic_volume {
        let sub = tapo_set_microphone_volume(volume)
            .map_err(|err| map_tapo_partial(camera, applied, "encoder", &err))?;
        send_tapo_write_sub(camera, client, child_id, sub, deadline, applied, "encoder")?;
    }
    Ok(())
}

fn apply_tapo_imaging_and_lighting(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    before: &TapoReadState,
    plan: &TapoPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    if let Some(enabled) = plan.privacy_mode {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "imaging", err))?;
        let res = if child_id.is_some() {
            execute_tapo_subrequest(
                client,
                child_id,
                tapo_set_privacy_mode(enabled),
                RequestIdempotency::NonIdempotentWrite,
            )
            .map(|_| ())
        } else {
            client.set_privacy_mode(enabled)
        };
        res.map_err(|err| map_tapo_partial(camera, applied, "imaging", &err))?;
        record_applied_section(applied, "imaging");
    }
    if let Some(mode) = plan.night_vision_mode {
        let section = if plan.sections.iter().any(|s| s == "lighting") {
            "lighting"
        } else {
            "imaging"
        };
        let sub = tapo_set_night_vision_mode(mode, None);
        send_tapo_write_sub(camera, client, child_id, sub, deadline, applied, section)?;
    }
    if let Some((force_enabled, intensity)) = plan.white_lamp {
        let current = before.white_lamp.as_ref().ok_or_else(|| {
            PartialWriteError::at_section(
                applied.clone(),
                "lighting",
                unavailable("missing Tapo white lamp configuration"),
            )
        })?;
        let sub = tapo_set_white_lamp(current, force_enabled, intensity, None)
            .map_err(|err| map_tapo_partial(camera, applied, "lighting", &err))?;
        send_tapo_write_sub(camera, client, child_id, sub, deadline, applied, "lighting")?;
    }
    Ok(())
}

fn apply_tapo_motion_and_ptz(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    before: &TapoReadState,
    plan: &TapoPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    if let Some(enabled) = plan.motion_enabled {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        let current = before.motion.as_ref().ok_or_else(|| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable("missing Tapo motion configuration"),
            )
        })?;
        let res = if child_id.is_some() {
            let sub = tapo_set_motion_detection(current, enabled, None);
            execute_tapo_subrequest(
                client,
                child_id,
                sub,
                RequestIdempotency::NonIdempotentWrite,
            )
            .map(|_| ())
        } else {
            client.set_motion_enabled(current, enabled, None)
        };
        res.map_err(|err| map_tapo_partial(camera, applied, "motion", &err))?;
        record_applied_section(applied, "motion");
    }
    if let Some(alarm_enabled) = plan.alarm_enabled {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        let current = before.alarm.as_ref().ok_or_else(|| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable("missing Tapo alarm configuration"),
            )
        })?;
        let req = tapo_set_alarm_enabled(current, alarm_enabled, child_id.is_some())
            .map_err(|err| map_tapo_partial(camera, applied, "motion", &err))?;
        execute_tapo_json(
            client,
            child_id,
            req,
            RequestIdempotency::NonIdempotentWrite,
        )
        .map_err(|err| map_tapo_partial(camera, applied, "motion", &err))?;
        record_applied_section(applied, "motion");
    }
    apply_tapo_ai_detectors(camera, client, child_id, before, plan, deadline, applied)?;
    apply_tapo_ptz(camera, client, child_id, plan, deadline, applied)
}

fn apply_tapo_ai_detectors(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    before: &TapoReadState,
    plan: &TapoPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    for (kind, enabled, sensitivity) in &plan.ai_detectors {
        let _ = remaining_timeout(deadline)
            .map_err(|err| PartialWriteError::at_section(applied.clone(), "motion", err))?;
        let current = before.ai_detectors.get(kind).ok_or_else(|| {
            PartialWriteError::at_section(
                applied.clone(),
                "motion",
                unavailable(&format!(
                    "missing Tapo {} detection configuration",
                    kind.key()
                )),
            )
        })?;
        let sub = tapo_set_ai_detector(*kind, current, *enabled, sensitivity.as_deref(), None)
            .map_err(|err| map_tapo_partial(camera, applied, "motion", &err))?;
        send_tapo_write_sub(camera, client, child_id, sub, deadline, applied, "motion")?;
    }
    Ok(())
}

fn apply_tapo_ptz(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    plan: &TapoPlan,
    deadline: Instant,
    applied: &mut Vec<String>,
) -> Result<(), PartialWriteError> {
    let Some(preset_id) = &plan.goto_preset else {
        return Ok(());
    };
    let _ = remaining_timeout(deadline)
        .map_err(|err| PartialWriteError::at_section(applied.clone(), "ptz", err))?;
    let res = if child_id.is_some() {
        let sub = tapo_goto_preset_req(preset_id)
            .map_err(|err| map_tapo_partial(camera, applied, "ptz", &err))?;
        execute_tapo_subrequest(
            client,
            child_id,
            sub,
            RequestIdempotency::NonIdempotentWrite,
        )
        .map(|_| ())
    } else {
        client.goto_preset(preset_id)
    };
    res.map_err(|err| map_tapo_partial(camera, applied, "ptz", &err))?;
    record_applied_section(applied, "ptz");
    Ok(())
}

fn send_tapo_write_sub(
    camera: &CameraEntry,
    client: &ControlClient,
    child_id: Option<&str>,
    sub: tapo::legacy::BatchSubRequest,
    deadline: Instant,
    applied: &mut Vec<String>,
    section: &'static str,
) -> Result<(), PartialWriteError> {
    let _ = remaining_timeout(deadline)
        .map_err(|err| PartialWriteError::at_section(applied.clone(), section, err))?;
    execute_tapo_subrequest(
        client,
        child_id,
        sub,
        RequestIdempotency::NonIdempotentWrite,
    )
    .map_err(|err| map_tapo_partial(camera, applied, section, &err))?;
    record_applied_section(applied, section);
    Ok(())
}

fn map_tapo_partial(
    camera: &CameraEntry,
    applied: &[String],
    section: &'static str,
    err: &TapoError,
) -> PartialWriteError {
    PartialWriteError::at_section(
        applied.to_vec(),
        section,
        map_tapo_control_error(camera, err),
    )
}

fn optional_f64(map: &Map<String, Value>, key: &str) -> Result<Option<f64>, ControlCommandError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(|| invalid(&format!("{key} must be a finite number")))?;
    Ok(Some(raw))
}

fn optional_u32_range(
    map: &Map<String, Value>,
    key: &str,
    min: u32,
    max: u32,
) -> Result<Option<u32>, ControlCommandError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = value
        .as_u64()
        .ok_or_else(|| invalid(&format!("{key} must be an unsigned integer")))?;
    let parsed = u32::try_from(raw)
        .ok()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| invalid(&format!("{key} must be between {min} and {max}")))?;
    Ok(Some(parsed))
}

fn optional_i32(map: &Map<String, Value>, key: &str) -> Result<Option<i32>, ControlCommandError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = value
        .as_i64()
        .ok_or_else(|| invalid(&format!("{key} must be an integer")))?;
    let parsed = i32::try_from(raw)
        .map_err(|_| invalid(&format!("{key} is outside valid integer range")))?;
    Ok(Some(parsed))
}

fn optional_printable_str(
    map: &Map<String, Value>,
    key: &str,
    max_chars: usize,
) -> Result<Option<String>, ControlCommandError> {
    let Some(value) = map.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .map(str::trim)
        .filter(|text| {
            !text.is_empty()
                && text.chars().count() <= max_chars
                && !text.chars().any(char::is_control)
        })
        .ok_or_else(|| {
            invalid(&format!(
                "{key} must contain 1 to {max_chars} printable characters"
            ))
        })?;
    Ok(Some(text.to_owned()))
}

fn optional_enum_str(
    map: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
) -> Result<Option<String>, ControlCommandError> {
    let Some(value) = optional_printable_str(map, key, 32)? else {
        return Ok(None);
    };
    if allowed.contains(&value.as_str()) {
        return Ok(Some(value));
    }
    Err(invalid(&format!(
        "{key} must be one of: {}",
        allowed.join(", ")
    )))
}

fn scrub_sensitive_map(map: &mut Map<String, Value>) {
    map.retain(|key, _| !is_sensitive_key(key));
    for value in map.values_mut() {
        scrub_sensitive_value(value, 0);
    }
}

fn scrub_sensitive_value(value: &mut Value, depth: usize) {
    if depth > MAX_SETTINGS_DEPTH {
        return;
    }
    match value {
        Value::Object(map) => {
            map.retain(|key, _| !is_sensitive_key(key));
            for child in map.values_mut() {
                scrub_sensitive_value(child, depth + 1);
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_sensitive_value(item, depth + 1);
            }
        }
        _ => {}
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "password"
            | "passwd"
            | "secret"
            | "auth_token"
            | "access_token"
            | "session_token"
            | "access_key"
            | "authorization"
    )
}

fn audit_device_update(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    camera_id: &str,
    outcome: &'static str,
) {
    record_access_audit(
        state,
        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
        Some(&principal.id()),
        Some(principal.role),
        "mcp_camera_device_settings_update",
        Some(camera_id),
        outcome,
        classification,
    );
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

fn unavailable(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::Unavailable, 503, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::CameraAccess,
        cameras::{
            Camera, CameraCapabilities, CameraConfig, CameraPorts, CameraRecordingMode, DeviceInfo,
        },
        config::Config,
        storage::{RecordingDemand, StorageConfig},
        webrtc::WebRtc,
    };
    use std::{
        collections::HashMap,
        io::{Read, Write},
        net::{IpAddr, Ipv4Addr, TcpListener},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };
    use test_hikvision::FakeHikvision;

    const SENTINEL_SECRET: &str = "KEEPPEEK-SENTINEL-CAMERA-PASS-9941";

    fn admin_principal() -> ApiPrincipal {
        ApiPrincipal::local(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }

    fn user_principal(state: &ServerState) -> ApiPrincipal {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let issued = state
            .access_manager
            .create_credential("dev-viewer", None, AccessRole::User, None, now_ms)
            .unwrap();
        state
            .access_manager
            .set_camera_access(
                issued.metadata.id,
                issued.metadata.revision,
                CameraAccess::unrestricted(),
            )
            .unwrap();
        let header = format!("Bearer {}", issued.access_key.canonical());
        let auth = state
            .access_manager
            .authenticate(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                &[header.as_str()],
                now_ms,
                Instant::now(),
            )
            .unwrap();
        ApiPrincipal::credential(auth)
    }

    fn base_camera_config(ip: Ipv4Addr, name: &str) -> CameraConfig {
        CameraConfig {
            ip: IpAddr::V4(ip),
            name: Some(name.to_owned()),
            display_name: None,
            manufacturer: None,
            username: "operator".to_owned(),
            password: SENTINEL_SECRET.to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Auto,
            transport: crate::cameras::CameraTransport::Tcp,
            events: Default::default(),
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Off,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        }
    }

    fn build_state(
        camera_config: CameraConfig,
        runtime_camera: Option<Camera>,
    ) -> (ServerState, FacadeSender<RouterMessage>, String) {
        let mut camera_configs = HashMap::new();
        let ip = camera_config.ip;
        camera_configs.insert("default".to_owned(), vec![camera_config]);
        let mut cameras = HashMap::new();
        if let Some(camera) = runtime_camera {
            cameras.insert(ip, camera);
        }
        let config = Config::default();
        let storage = StorageConfig::default();
        let state = ServerState::new(
            &config,
            &camera_configs,
            &cameras,
            &storage,
            RecordingDemand::new(Duration::ZERO),
            WebRtc::new(),
        );
        let camera_id = state.camera_entries()[0].info.id.clone();
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        (state, router_tx, camera_id)
    }

    fn future_deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    fn hikvision_fixture() -> (
        FakeHikvision,
        ServerState,
        FacadeSender<RouterMessage>,
        String,
    ) {
        let fake = FakeHikvision::builder()
            .credentials("operator", SENTINEL_SECRET)
            .start()
            .unwrap();
        let port = Url::parse(&fake.origin()).unwrap().port().unwrap();
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "hik-front");
        cfg.manufacturer = Some("Hikvision".to_owned());
        cfg.http_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        (fake, state, router_tx, camera_id)
    }

    #[test]
    fn mcp_device_hikvision_isapi_read_dry_run_and_policy_gates() {
        let (_fake, state, router_tx, camera_id) = hikvision_fixture();
        let admin = admin_principal();
        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(read["protocol"], "isapi");
        assert!(!read.to_string().contains(SENTINEL_SECRET));
        assert!(
            read["supported_sections"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "motion")
        );
        assert!(
            read["unsupported_sections"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "osd")
        );

        let dry = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "settings": { "motion": { "enabled": false, "sensitivity": 42 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: false,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(dry["dry_run"], true);
        assert_eq!(dry["validated"], true);
        assert_eq!(dry["diff"]["after"]["motion"]["sensitivity"], 42);

        for (allow, ro) in [(false, false), (true, true)] {
            let denied = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": false, "settings": { "motion": { "sensitivity": 42 } } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: allow,
                },
                ro,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(denied._http_status, 403);
        }
    }

    #[test]
    fn mcp_device_hikvision_isapi_apply_readback_and_bounds() {
        let (_fake, state, router_tx, camera_id) = hikvision_fixture();
        let admin = admin_principal();
        let oob = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "motion": { "sensitivity": 101 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(oob._http_status, 400);

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({
                "dry_run": false,
                "settings": {
                    "motion": { "enabled": false, "sensitivity": 42 },
                    "encoder": { "stream_id": 101, "width": 640, "height": 360, "bitrate_kbps": 1024, "frame_rate_hundredths": 1500 },
                }
            }),
            McpDeviceWritePolicy { allow_camera_device_writes: true },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["restart_or_reconnect_expected"], true);
        assert_eq!(applied["verified_settings"]["motion"]["enabled"], false);
        assert_eq!(applied["verified_settings"]["motion"]["sensitivity"], 42);
        assert!(!applied.to_string().contains(SENTINEL_SECRET));
    }

    struct FakeReolinkState {
        bright: u32,
        ir_state: String,
        osd_name: String,
        md_enabled: u32,
        md_sens: u32,
        enc: Option<Value>,
        main_gop_range: Option<(u32, u32)>,
        sub_gop_range: Option<(u32, u32)>,
        set_enc_calls: usize,
    }

    fn spawn_fake_reolink() -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let state = Arc::new(Mutex::new(FakeReolinkState {
            bright: 128,
            ir_state: "Auto".to_owned(),
            osd_name: "FrontCam".to_owned(),
            md_enabled: 1,
            md_sens: 25,
            enc: Some(json!({
                "audio": 1,
                "channel": 0,
                "mainStream": {
                    "bitRate": 6144,
                    "frameRate": 25,
                    "gop": 2,
                    "height": 2160,
                    "profile": "High",
                    "size": "3840*2160",
                    "vType": "h265",
                    "width": 3840
                },
                "subStream": {
                    "bitRate": 256,
                    "frameRate": 10,
                    "gop": 4,
                    "height": 360,
                    "profile": "High",
                    "size": "640*360",
                    "vType": "h264",
                    "width": 640
                }
            })),
            main_gop_range: Some((1, 2)),
            sub_gop_range: Some((1, 4)),
            set_enc_calls: 0,
        }));
        spawn_fake_reolink_with_state(state)
    }

    fn spawn_fake_reolink_with_state(
        state: Arc<Mutex<FakeReolinkState>>,
    ) -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let req = read_http_request(&mut stream);
                let resp_json = handle_fake_reolink_cmd(&req, &state);
                let body = resp_json.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, stop, handle)
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        let mut content_len = 0usize;
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let headers = String::from_utf8_lossy(&buf[..pos]);
                for line in headers.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && buf.len() >= end + content_len
            {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn handle_fake_reolink_cmd(raw: &str, state: &Mutex<FakeReolinkState>) -> Value {
        let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let parsed: Value = serde_json::from_str(body).unwrap_or_default();
        let cmd = parsed[0]["cmd"].as_str().unwrap_or("");
        let action = parsed[0]["action"].as_u64().unwrap_or(0);
        let param = &parsed[0]["param"];
        let mut st = state.lock().unwrap();
        if cmd == "GetEnc" && action == 1 {
            let mut range_entry = Map::new();
            if let Some((min, max)) = st.main_gop_range {
                range_entry.insert(
                    "mainStream".to_owned(),
                    json!({ "size": "3840*2160", "vType": "h265", "gop": { "min": min, "max": max } }),
                );
            }
            if let Some((min, max)) = st.sub_gop_range {
                range_entry.insert(
                    "subStream".to_owned(),
                    json!({ "size": "640*360", "vType": "h264", "gop": { "min": min, "max": max } }),
                );
            }
            return json!([{
                "cmd": "GetEnc",
                "code": 0,
                "value": { "Enc": st.enc.clone().unwrap_or_else(|| json!({})) },
                "range": { "Enc": [Value::Object(range_entry)] },
            }]);
        }
        let value = match cmd {
            "Login" => json!({ "Token": { "name": "tok-123", "leaseTime": 3600 } }),
            "Logout" => json!({ "rspCode": 200 }),
            "GetEnc" => json!({ "Enc": st.enc.clone().unwrap_or_else(|| json!({})) }),
            "SetEnc" => {
                st.set_enc_calls += 1;
                if let Some(enc) = param.get("Enc").filter(|v| v.is_object()) {
                    st.enc = Some(enc.clone());
                }
                json!({ "rspCode": 200 })
            }
            "GetImage" => {
                json!({ "Image": { "bright": st.bright, "contrast": 128, "saturation": 128, "sharpen": 128 } })
            }
            "SetImage" => {
                if let Some(b) = param["Image"]["bright"].as_u64() {
                    st.bright = b as u32;
                }
                json!({ "rspCode": 200 })
            }
            "GetIrLights" => json!({ "IrLights": { "state": st.ir_state } }),
            "SetIrLights" => {
                if let Some(s) = param["IrLights"]["state"].as_str() {
                    st.ir_state = s.to_owned();
                }
                json!({ "rspCode": 200 })
            }
            "GetOsd" => json!({ "Osd": { "osdChannel": { "name": st.osd_name } } }),
            "SetOsd" => {
                if let Some(n) = param["Osd"]["osdChannel"]["name"].as_str() {
                    st.osd_name = n.to_owned();
                }
                json!({ "rspCode": 200 })
            }
            "GetAlarm" => {
                json!({ "Alarm": { "enable": st.md_enabled, "channel": 0, "type": "md" } })
            }
            "SetAlarm" => {
                if let Some(e) = param["Alarm"]["enable"].as_u64() {
                    st.md_enabled = e as u32;
                }
                json!({ "rspCode": 200 })
            }
            "GetMdAlarm" => json!({ "MdAlarm": { "newSens": { "sensDef": st.md_sens } } }),
            "SetMdAlarm" => {
                if let Some(s) = param["MdAlarm"]["newSens"]["sensDef"].as_u64() {
                    st.md_sens = s as u32;
                }
                json!({ "rspCode": 200 })
            }
            _ => json!({}),
        };
        json!([{ "cmd": cmd, "code": 0, "value": value }])
    }

    fn reolink_fixture(port: u16) -> (ServerState, FacadeSender<RouterMessage>, String) {
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "reo-yard");
        cfg.http_port = Some(port);
        let runtime = Camera {
            config: cfg.clone(),
            device: DeviceInfo::default(),
            reported_manufacturer: Some("Reolink".to_owned()),
            hostname: None,
            mac_address: None,
            ports: CameraPorts {
                http: Some(port),
                ..Default::default()
            },
            capabilities: CameraCapabilities::default(),
            event_service: None,
            profiles: Vec::new(),
            is_reolink: true,
            ptz: None,
            imaging: None,
        };
        build_state(cfg, Some(runtime))
    }

    #[test]
    fn mcp_device_reolink_read_dry_run_apply_and_zero_leak() {
        let (port, stop, handle) = spawn_fake_reolink();
        let (state, router_tx, camera_id) = reolink_fixture(port);
        let admin = admin_principal();
        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(read["protocol"], "reolink");
        assert_eq!(read["settings"]["osd"]["channel_name"], "FrontCam");
        assert!(!read.to_string().contains(SENTINEL_SECRET));

        let oob = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "imaging": { "brightness": 300 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(oob._http_status, 400);

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({
                "dry_run": false,
                "settings": {
                    "imaging": { "brightness": 190 },
                    "lighting": { "ir_mode": "off" },
                    "osd": { "channel_name": "Backyard" },
                }
            }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(
            applied["verified_settings"]["osd"]["channel_name"],
            "Backyard"
        );
        assert_eq!(
            applied["verified_settings"]["imaging"]["image"]["brightness"],
            190.0
        );
        assert_eq!(applied["verified_settings"]["lighting"]["ir_mode"], "off");
        assert!(!applied.to_string().contains(SENTINEL_SECRET));
        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    fn spawn_fake_onvif() -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let state = Arc::new(Mutex::new((20i32, 30i32)));
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let req = read_http_request(&mut stream);
                let body = handle_fake_onvif_soap(&req, port, &state);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, stop, handle)
    }

    fn handle_fake_onvif_soap(raw: &str, port: u16, state: &Mutex<(i32, i32)>) -> String {
        let inner = if raw.contains("GetServices") {
            format!(
                r#"<tds:GetServicesResponse xmlns:tds="http://www.onvif.org/ver10/device/wsdl">
                    <tds:Service>
                        <tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace>
                        <tds:XAddr>http://127.0.0.1:{port}/onvif/media_service</tds:XAddr>
                        <tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version>
                    </tds:Service>
                </tds:GetServicesResponse>"#
            )
        } else if raw.contains("GetVideoEncoderConfigurationOptions") {
            r#"<trt:GetVideoEncoderConfigurationOptionsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl">
                <trt:Options>
                    <tt:QualityRange><tt:Min>1</tt:Min><tt:Max>6</tt:Max></tt:QualityRange>
                    <tt:H264>
                        <tt:ResolutionsAvailable><tt:Width>1920</tt:Width><tt:Height>1080</tt:Height></tt:ResolutionsAvailable>
                        <tt:GovLengthRange><tt:Min>15</tt:Min><tt:Max>120</tt:Max></tt:GovLengthRange>
                        <tt:FrameRateRange><tt:Min>5</tt:Min><tt:Max>30</tt:Max></tt:FrameRateRange>
                        <tt:EncodingIntervalRange><tt:Min>1</tt:Min><tt:Max>1</tt:Max></tt:EncodingIntervalRange>
                        <tt:H264ProfilesSupported>Main</tt:H264ProfilesSupported>
                    </tt:H264>
                </trt:Options>
            </trt:GetVideoEncoderConfigurationOptionsResponse>"#
                .to_owned()
        } else if raw.contains("SetVideoEncoderConfiguration") {
            let mut guard = state.lock().unwrap();
            if let Some(start) = raw.find("FrameRateLimit>")
                && let Some(end) = raw[start + 15..].find('<')
                && let Ok(parsed) = raw[start + 15..start + 15 + end].trim().parse::<i32>()
            {
                guard.0 = parsed;
            }
            if let Some(start) = raw.find("GovLength>")
                && let Some(end) = raw[start + 10..].find('<')
                && let Ok(parsed) = raw[start + 10..start + 10 + end].trim().parse::<i32>()
            {
                guard.1 = parsed;
            }
            r#"<trt:SetVideoEncoderConfigurationResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"/>"#
                .to_owned()
        } else if raw.contains("GetVideoEncoderConfigurations") {
            let (current_fps, current_gov) = *state.lock().unwrap();
            format!(
                r#"<trt:GetVideoEncoderConfigurationsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl">
                    <trt:Configurations token="enc-main">
                        <tt:Name>Main</tt:Name>
                        <tt:UseCount>1</tt:UseCount>
                        <tt:Encoding>H264</tt:Encoding>
                        <tt:Resolution><tt:Width>1920</tt:Width><tt:Height>1080</tt:Height></tt:Resolution>
                        <tt:Quality>4</tt:Quality>
                        <tt:RateControl>
                            <tt:FrameRateLimit>{current_fps}</tt:FrameRateLimit>
                            <tt:EncodingInterval>1</tt:EncodingInterval>
                            <tt:BitrateLimit>4096</tt:BitrateLimit>
                        </tt:RateControl>
                        <tt:H264><tt:GovLength>{current_gov}</tt:GovLength><tt:H264Profile>Main</tt:H264Profile></tt:H264>
                        <tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>1</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast>
                        <tt:SessionTimeout>PT60S</tt:SessionTimeout>
                    </trt:Configurations>
                </trt:GetVideoEncoderConfigurationsResponse>"#
            )
        } else {
            r#"<trt:GetOSDsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"/>"#.to_owned()
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body>{inner}</s:Body></s:Envelope>"#
        )
    }

    #[test]
    fn mcp_device_onvif_read_range_validation_and_apply() {
        let (port, stop, handle) = spawn_fake_onvif();
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "onvif-side");
        cfg.onvif_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();

        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(read["protocol"], "onvif");
        assert_eq!(
            read["settings"]["encoder"]["configurations"][0]["frame_rate_limit"],
            20
        );

        let oob = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "frame_rate_limit": 90 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(oob._http_status, 400);

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "frame_rate_limit": 25 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["restart_or_reconnect_expected"], true);
        assert_eq!(
            applied["verified_settings"]["encoder"]["configurations"][0]["frame_rate_limit"],
            25
        );

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn mcp_device_enforces_admin_exclusions_and_deadline() {
        let cfg = base_camera_config(Ipv4Addr::new(192, 0, 2, 55), "rtsp-only");
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();
        let viewer = user_principal(&state);

        assert_eq!(
            get_camera_device_settings(
                &state,
                &router_tx,
                &viewer,
                &camera_id,
                &json!({}),
                future_deadline()
            )
            .unwrap_err()
            ._http_status,
            403
        );
        assert_eq!(
            update_camera_device_settings(
                &state,
                &router_tx,
                &viewer,
                &camera_id,
                &json!({ "settings": { "osd": { "channel_name": "x" } } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true
                },
                false,
                future_deadline(),
            )
            .unwrap_err()
            ._http_status,
            403
        );
        for forbidden in [
            "factory_reset",
            "firmware",
            "password",
            "ip_address",
            "network",
        ] {
            let error = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": true, "settings": { forbidden: true } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true,
                },
                false,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(error._http_status, 403);
        }
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        assert_eq!(
            get_camera_device_settings(&state, &router_tx, &admin, &camera_id, &json!({}), expired)
                .unwrap_err()
                ._http_status,
            504
        );
    }

    #[test]
    fn mcp_device_rtsp_only_reports_unsupported_sections_honestly() {
        let cfg = base_camera_config(Ipv4Addr::new(192, 0, 2, 55), "rtsp-only");
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();

        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(read["protocol"], "rtsp_only");
        assert_eq!(read["supported_sections"].as_array().unwrap().len(), 0);
        assert_eq!(read["unsupported_sections"].as_array().unwrap().len(), 7);
        let dry = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "motion": { "enabled": false } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: false,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(dry["validated"], false);
        assert_eq!(dry["unsupported"], json!(["motion"]));
        let live = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "motion": { "enabled": false } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(live._http_status, 501);
    }

    #[test]
    fn mcp_device_rejects_nested_camelcase_exclusions_and_defaults_dry_run_true() {
        let (_fake, state, router_tx, camera_id) = hikvision_fixture();
        let admin = admin_principal();
        for nested in [
            json!({ "osd": { "password": "secret" } }),
            json!({ "imaging": { "factoryReset": true } }),
            json!({ "osd": { "firmware-update": "1.2.3" } }),
            json!({ "motion": { "items": [{ "newPassword": "pwn" }] } }),
            json!({ "time": { "ipAddress": "10.0.0.1" } }),
        ] {
            let err = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": true, "settings": nested }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true,
                },
                false,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(err._http_status, 403, "expected 403 for {nested}");
        }

        // Omitting dry_run with allow_camera_device_writes=true must NOT mutate the camera.
        let omitted = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "settings": { "motion": { "sensitivity": 15 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(omitted["dry_run"], true);
        let after = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_ne!(after["settings"]["motion"]["sensitivity"], 15);
    }

    #[test]
    fn mcp_device_onvif_rejects_foreign_xaddr_302_redirect_and_unbounded_missing_options() {
        let admin = admin_principal();

        // 1. 302 redirect on GetServices must return 403 without contacting redirect target.
        let sink = TcpListener::bind("127.0.0.1:0").unwrap();
        let sink_port = sink.local_addr().unwrap().port();
        sink.set_nonblocking(true).unwrap();
        let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_port = redir_listener.local_addr().unwrap().port();
        let redir_thread = thread::spawn(move || {
            let (mut stream, _) = redir_listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = read_http_request(&mut stream);
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{sink_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "onvif-redir");
        cfg.onvif_port = Some(redir_port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let redir_err = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap_err();
        let _ = redir_thread.join();
        assert_eq!(redir_err._http_status, 403);
        assert!(sink.accept().is_err());

        // 2. Foreign XAddr (169.254.169.254) must return 403.
        let foreign_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let foreign_port = foreign_listener.local_addr().unwrap().port();
        let foreign_thread = thread::spawn(move || {
            let (mut stream, _) = foreign_listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = read_http_request(&mut stream);
            let body = concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema">"#,
                r#"<s:Body><tds:GetServicesResponse xmlns:tds="http://www.onvif.org/ver10/device/wsdl">"#,
                r#"<tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace>"#,
                r#"<tds:XAddr>http://169.254.169.254/media</tds:XAddr>"#,
                r#"<tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>"#,
                r#"</tds:GetServicesResponse></s:Body></s:Envelope>"#,
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        });
        let mut cfg2 = base_camera_config(Ipv4Addr::LOCALHOST, "onvif-foreign");
        cfg2.onvif_port = Some(foreign_port);
        let (state2, router_tx2, camera_id2) = build_state(cfg2, None);
        let foreign_err = get_camera_device_settings(
            &state2,
            &router_tx2,
            &admin,
            &camera_id2,
            &json!({}),
            future_deadline(),
        )
        .unwrap_err();
        let _ = foreign_thread.join();
        assert_eq!(foreign_err._http_status, 403);

        // 3. Missing ONVIF options enforces static safe bounds (rejects negative/zero values).
        let mut enc = onvif_xsd::VideoEncoderConfiguration {
            encoding: onvif_xsd::VideoEncoding::__Unknown__("H265".to_owned()),
            resolution: onvif_xsd::VideoResolution {
                width: 1920,
                height: 1080,
            },
            quality: 4.0,
            ..Default::default()
        };
        for bad in [
            json!({ "quality": -1.0 }),
            json!({ "quality": "bad" }),
            json!({ "frame_rate_limit": 0 }),
            json!({ "frame_rate_limit": 240 }),
            json!({ "width": -10 }),
            json!({ "height": 99999 }),
            json!({ "gov_length": 0 }),
        ] {
            let err = apply_onvif_encoder_fields(bad.as_object().unwrap(), &mut enc, None)
                .expect_err("out-of-bounds value without options must fail");
            assert_eq!(err._http_status, 400, "for {bad}");
        }
    }

    #[test]
    fn mcp_device_partial_write_records_partial_failure_audit_and_reports_applied_sections() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = stop.clone();
        let state_ref = Arc::new(Mutex::new(FakeReolinkState {
            bright: 128,
            ir_state: "Auto".to_owned(),
            osd_name: "FrontCam".to_owned(),
            md_enabled: 1,
            md_sens: 25,
            enc: None,
            main_gop_range: None,
            sub_gop_range: None,
            set_enc_calls: 0,
        }));
        let handle = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_clone.load(Ordering::Acquire) {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let raw = read_http_request(&mut stream);
                    let body = if raw.contains("cmd=SetOsd") {
                        r#"[{"cmd":"SetOsd","code":1,"error":{"rspCode":-1}}]"#.to_owned()
                    } else {
                        handle_fake_reolink_cmd(&raw, &state_ref).to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let (state, router_tx, camera_id) = reolink_fixture(port);
        let admin = admin_principal();
        let err = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({
                "dry_run": false,
                "settings": {
                    "imaging": { "brightness": 190 },
                    "osd": { "channel_name": "WillFail" }
                }
            }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert!(
            err.message.contains("applied_sections=[imaging]"),
            "error must list applied sections: {}",
            err.message
        );
        assert!(
            err.message.contains("failed_section=osd"),
            "error must name failed section: {}",
            err.message
        );
        let audits = state.access_manager.list_audit(64);
        assert!(
            audits.iter().any(|event| {
                event.action == "mcp_camera_device_settings_update"
                    && event.result == "partial_failure"
                    && event
                        .target_id
                        .as_deref()
                        .is_some_and(|t| t.contains("applied=imaging"))
            }),
            "partial write must emit partial_failure audit with applied sections"
        );
        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn mcp_device_hanging_reolink_camera_aborts_within_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_secs(3));
        });
        let (state, router_tx, camera_id) = reolink_fixture(port);
        let admin = admin_principal();
        let started = Instant::now();
        let err = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            Instant::now() + Duration::from_millis(350),
        )
        .unwrap_err();
        let elapsed = started.elapsed();
        assert!(matches!(err._http_status, 503 | 504));
        assert!(
            elapsed < Duration::from_secs(2),
            "hanging camera must abort near deadline, took {elapsed:?}"
        );
        let _ = server.join();
    }

    #[test]
    fn mcp_device_isapi_stream_json_and_motion_2_0_mutations_populate_expected_fields() {
        let streams = Stream::list()
            .unwrap()
            .parse(
                "application/xml",
                br#"<StreamingChannelList version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                    <StreamingChannel>
                        <id>101</id>
                        <Video>
                            <videoCodecType>H.265</videoCodecType>
                            <videoResolutionWidth>3840</videoResolutionWidth>
                            <videoResolutionHeight>2160</videoResolutionHeight>
                            <constantBitRate>4096</constantBitRate>
                            <maxFrameRate>2000</maxFrameRate>
                        </Video>
                    </StreamingChannel>
                </StreamingChannelList>"#,
            )
            .unwrap();
        let encoded = isapi_stream_json(&streams[0], None);
        assert_eq!(encoded["id"], 101);
        assert_eq!(encoded["codec"], "H.265");
        assert_eq!(encoded["width"], 3840);
        assert_eq!(encoded["height"], 2160);
        assert_eq!(encoded["bitrate_kbps"], 4096);
        assert_eq!(encoded["frame_rate_hundredths"], 2000);

        let mut motion = Motion::query(1)
            .unwrap()
            .parse(
                "application/xml",
                br#"<MotionDetection version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                    <enabled>true</enabled>
                    <Grid><rowGranularity>15</rowGranularity><columnGranularity>22</columnGranularity></Grid>
                    <MotionDetectionLayout version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                        <sensitivityLevel>60</sensitivityLevel>
                        <layout><gridMap>fffffc000000000000000000000000000000000000000000000000000000000000000000000000000000000000</gridMap></layout>
                        <targetType>human</targetType>
                    </MotionDetectionLayout>
                </MotionDetection>"#,
            )
            .unwrap();
        let mut after = json!({
            "enabled": true,
            "sensitivity": 60,
            "target_types": ["human"],
        });
        let patch = IsapiMotionPatch {
            enabled: Some(true),
            sensitivity: Some(80),
            target_types: Some(vec!["human".to_owned(), "vehicle".to_owned()]),
            full_grid: true,
            notify_center: false,
            rules: None,
            detections: Vec::new(),
        };
        apply_motion_mutations(&mut motion, &patch, &mut after).unwrap();
        assert_eq!(after["sensitivity"], 80);
        assert_eq!(after["target_types"], json!(["human", "vehicle"]));
        assert_eq!(after["grid"]["active_cells"], 330);
        assert_eq!(after["grid"]["total_cells"], 330);
        assert_eq!(after["grid"]["coverage_percent"], 100.0);

        let mut trigger = EventTrigger::vmd(1)
            .unwrap()
            .parse(
                "application/xml",
                br#"<EventTrigger version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                    <id>VMD-1</id>
                    <EventTriggerNotificationList/>
                </EventTrigger>"#,
            )
            .unwrap();
        assert!(!trigger.notifies_center());
        assert!(trigger.ensure_notify_center().unwrap());
        assert!(trigger.notifies_center());
        assert!(!trigger.ensure_notify_center().unwrap());
    }

    #[test]
    fn mcp_device_isapi_rejects_unknown_motion_keys_and_full_grid_false_and_reads_encoder() {
        let (_fake, state, router_tx, camera_id) = hikvision_fixture();
        let admin = admin_principal();

        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        let streams = read["settings"]["encoder"]["streams"].as_array().unwrap();
        assert!(!streams.is_empty());
        assert_eq!(streams[0]["codec"], "H.264");
        assert_eq!(streams[0]["width"], 320);
        assert_eq!(streams[0]["height"], 180);

        for bad_motion in [
            json!({ "target_type": ["human"] }),
            json!({ "full_grid": false }),
            json!({ "notify_surveillance_center": false }),
            json!({ "enabled": true, "rules": "line" }),
            json!({ "enabled": true, "extra_bogus": 1 }),
        ] {
            let err = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": true, "settings": { "motion": bad_motion } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true,
                },
                false,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(err._http_status, 400);
        }
    }

    #[test]
    fn mcp_device_isapi_keyframe_interval_lowest_clamping_and_multi_stream_update() {
        let (fake, state, router_tx, camera_id) = hikvision_fixture();
        for (stream, fps, kfi, gov, min_gov) in [
            (101u32, 2000u32, 2500u32, 50u32, 1u32),
            (102u32, 1500u32, 3333u32, 50u32, 25u32),
        ] {
            fake.set_resource(
                &format!("/ISAPI/Streaming/channels/{stream}"),
                format!(
                    "<StreamingChannel><id>{stream}</id><Video><videoCodecType>H.265</videoCodecType><videoResolutionWidth>1280</videoResolutionWidth><videoResolutionHeight>720</videoResolutionHeight><constantBitRate>2048</constantBitRate><maxFrameRate>{fps}</maxFrameRate><keyFrameInterval>{kfi}</keyFrameInterval><GovLength>{gov}</GovLength></Video></StreamingChannel>"
                ),
            )
            .unwrap();
            fake.set_resource(
                &format!("/ISAPI/Streaming/channels/{stream}/capabilities"),
                format!(
                    "<StreamingChannel xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><id>{stream}</id><Video><GovLength min=\"{min_gov}\" max=\"400\">{gov}</GovLength></Video></StreamingChannel>"
                ),
            )
            .unwrap();
        }
        let admin = admin_principal();
        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        let streams = read["settings"]["encoder"]["streams"].as_array().unwrap();
        assert_eq!(streams[0]["gov_length"], 50);
        assert_eq!(streams[0]["gov_length_range"], json!([1, 400]));
        assert_eq!(streams[1]["gov_length_range"], json!([25, 400]));

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        let verified_streams = applied["verified_settings"]["encoder"]["streams"]
            .as_array()
            .unwrap();
        // 101 at 20fps clamps 20 within 1..=400; 102 at 15fps clamps up to capability min=25.
        assert_eq!(verified_streams[0]["gov_length"], 20);
        assert_eq!(verified_streams[0]["key_frame_interval_ms"], 1000);
        assert_eq!(verified_streams[1]["gov_length"], 25);
        assert_eq!(verified_streams[1]["key_frame_interval_ms"], 1666);

        for bad_encoder in [
            json!({ "gov_length": 5, "keyframe_interval": "lowest" }),
            json!({ "stream_id": 102, "gov_length": 10 }),
            json!({}),
        ] {
            let err = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": true, "settings": { "encoder": bad_encoder } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true,
                },
                false,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(err._http_status, 400);
        }
    }

    #[test]
    fn mcp_device_reolink_encoder_keyframe_lowest_preserves_fields_and_handles_legacy() {
        let (port, stop, handle) = spawn_fake_reolink();
        let (state, router_tx, camera_id) = reolink_fixture(port);
        let admin = admin_principal();

        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(
            read["settings"]["encoder"]["ranges"]["mainStream"]["gov_length"],
            json!([1, 2])
        );
        assert_eq!(
            read["settings"]["encoder"]["ranges"]["subStream"]["gov_length"],
            json!([1, 4])
        );

        // Bounds check: subStream max=4 rejects gov_length=8.
        let oob = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "stream": "sub", "gov_length": 8 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(oob._http_status, 400);

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        let streams = applied["verified_settings"]["encoder"]["streams"]
            .as_array()
            .unwrap();
        assert_eq!(streams[0]["video"]["gov_length"], 1);
        assert_eq!(streams[0]["video"]["bitrate_kbps"], 6144);
        assert_eq!(streams[1]["video"]["gov_length"], 1);
        assert_eq!(streams[1]["video"]["bitrate_kbps"], 256);

        stop.store(true, Ordering::Release);
        let _ = handle.join();

        // Legacy camera without gop or gop ranges skips SetEnc cleanly as unsupported.
        let legacy_state = Arc::new(Mutex::new(FakeReolinkState {
            bright: 128,
            ir_state: "Auto".to_owned(),
            osd_name: "LegacyCam".to_owned(),
            md_enabled: 1,
            md_sens: 25,
            enc: Some(json!({
                "audio": 0,
                "channel": 0,
                "mainStream": { "bitRate": 6144, "frameRate": 15, "size": "2560*1440" },
                "subStream": { "bitRate": 384, "frameRate": 15, "size": "640*360" }
            })),
            main_gop_range: None,
            sub_gop_range: None,
            set_enc_calls: 0,
        }));
        let (lport, lstop, lhandle) = spawn_fake_reolink_with_state(Arc::clone(&legacy_state));
        let (lstate, lrouter, lcam) = reolink_fixture(lport);
        let dry = update_camera_device_settings(
            &lstate,
            &lrouter,
            &admin,
            &lcam,
            &json!({ "dry_run": true, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(dry["validated"], false);
        assert_eq!(dry["unsupported"], json!(["encoder"]));
        let apply_err = update_camera_device_settings(
            &lstate,
            &lrouter,
            &admin,
            &lcam,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(apply_err._http_status, 501);
        assert_eq!(legacy_state.lock().unwrap().set_enc_calls, 0);
        lstop.store(true, Ordering::Release);
        let _ = lhandle.join();
    }

    #[test]
    fn mcp_device_https_first_falls_back_to_http_and_explicit_443_never_downgrades() {
        let admin = admin_principal();
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_https_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);

        // Reolink HTTPS probe fails transport -> falls back to HTTP working server.
        let (reo_port, reo_stop, reo_handle) = spawn_fake_reolink();
        let mut reo_cfg = base_camera_config(Ipv4Addr::LOCALHOST, "reo-fallback");
        reo_cfg.http_port = Some(reo_port);
        let reo_runtime = Camera {
            config: reo_cfg.clone(),
            device: DeviceInfo::default(),
            reported_manufacturer: Some("Reolink".to_owned()),
            hostname: None,
            mac_address: None,
            ports: CameraPorts {
                http: Some(reo_port),
                https: Some(dead_https_port),
                ..Default::default()
            },
            capabilities: CameraCapabilities::default(),
            event_service: None,
            profiles: Vec::new(),
            is_reolink: true,
            ptz: None,
            imaging: None,
        };
        let (reo_state, reo_router, reo_id) = build_state(reo_cfg, Some(reo_runtime));
        let reo_read = get_camera_device_settings(
            &reo_state,
            &reo_router,
            &admin,
            &reo_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(reo_read["protocol"], "reolink");
        reo_stop.store(true, Ordering::Release);
        let _ = reo_handle.join();

        // ISAPI HTTPS probe fails transport -> falls back to HTTP FakeHikvision.
        let fake = FakeHikvision::builder()
            .credentials("operator", SENTINEL_SECRET)
            .start()
            .unwrap();
        let http_port = Url::parse(&fake.origin()).unwrap().port().unwrap();
        let mut hik_cfg = base_camera_config(Ipv4Addr::LOCALHOST, "hik-fallback");
        hik_cfg.manufacturer = Some("Annke".to_owned());
        hik_cfg.http_port = Some(http_port);
        let hik_runtime = Camera {
            config: hik_cfg.clone(),
            device: DeviceInfo::default(),
            reported_manufacturer: Some("Annke".to_owned()),
            hostname: None,
            mac_address: None,
            ports: CameraPorts {
                http: Some(http_port),
                https: Some(dead_https_port),
                ..Default::default()
            },
            capabilities: CameraCapabilities::default(),
            event_service: None,
            profiles: Vec::new(),
            is_reolink: false,
            ptz: None,
            imaging: None,
        };
        let (hik_state, hik_router, hik_id) = build_state(hik_cfg, Some(hik_runtime));
        let hik_read = get_camera_device_settings(
            &hik_state,
            &hik_router,
            &admin,
            &hik_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(hik_read["protocol"], "isapi");

        // Explicit port 443 disables HTTP downgrade.
        assert_eq!(
            https_candidate_port(Some(443), Some(8443)),
            (Some(443), false)
        );
        assert_eq!(https_candidate_port(None, None), (Some(443), true));
        assert_eq!(
            https_candidate_port(Some(80), Some(8443)),
            (Some(8443), true)
        );
        assert_eq!(https_candidate_port(Some(80), Some(0)), (Some(443), true));
        assert_eq!(https_candidate_port(None, Some(0)), (Some(443), true));
        assert_eq!(https_candidate_port(Some(8080), Some(0)), (None, true));
        assert_eq!(https_candidate_port(Some(8080), None), (None, true));
    }

    #[test]
    fn mcp_device_onvif_keyframe_interval_lowest_computes_fps_gov_and_rejects_conflicts() {
        let (port, stop, handle) = spawn_fake_onvif();
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "onvif-keyframe");
        cfg.onvif_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        // Fake ONVIF fixture runs at 20 fps with GovLengthRange [15, 120] -> gov_length = 20.
        assert_eq!(
            applied["verified_settings"]["encoder"]["configurations"][0]["gov_length"],
            json!(20)
        );
        assert_eq!(applied["restart_or_reconnect_expected"], true);

        // No-op repeat must skip redundant SOAP writes.
        let noop = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(noop["restart_or_reconnect_expected"], false);

        for bad in [
            json!({}),
            json!({ "gov_length": null }),
            json!({ "bogus": 1 }),
            json!({ "gov_length": 30, "keyframe_interval": "lowest" }),
        ] {
            let err = update_camera_device_settings(
                &state,
                &router_tx,
                &admin,
                &camera_id,
                &json!({ "dry_run": true, "settings": { "encoder": bad } }),
                McpDeviceWritePolicy {
                    allow_camera_device_writes: true,
                },
                false,
                future_deadline(),
            )
            .unwrap_err();
            assert_eq!(err._http_status, 400);
        }

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn mcp_device_isapi_noop_max_cap_mjpeg_skip_and_nvr_channel_isolation() {
        let (fake, state, router_tx, camera_id) = hikvision_fixture();
        fake.set_resource(
            "/ISAPI/Streaming/channels/101",
            "<StreamingChannel><id>101</id><Video><videoCodecType>H.265</videoCodecType><videoResolutionWidth>1920</videoResolutionWidth><videoResolutionHeight>1080</videoResolutionHeight><constantBitRate>2048</constantBitRate><maxFrameRate>3000</maxFrameRate><keyFrameInterval>1000</keyFrameInterval><GovLength>30</GovLength></Video></StreamingChannel>",
        )
        .unwrap();
        fake.set_resource(
            "/ISAPI/Streaming/channels/101/capabilities",
            "<StreamingChannel><id>101</id><Video><GovLength min=\"1\" max=\"1800\">30</GovLength></Video></StreamingChannel>",
        )
        .unwrap();
        fake.set_resource(
            "/ISAPI/Streaming/channels/102",
            "<StreamingChannel><id>102</id><Video><videoCodecType>MJPEG</videoCodecType><videoResolutionWidth>640</videoResolutionWidth><videoResolutionHeight>360</videoResolutionHeight><constantBitRate>512</constantBitRate><maxFrameRate>1000</maxFrameRate></Video></StreamingChannel>",
        )
        .unwrap();
        let admin = admin_principal();

        // 1. max=1800 is capped to ISAPI_GOV_LENGTH_MAX=1000 so 60s*30fps clamps to 1000 and succeeds, skipping MJPEG 102.
        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval_secs": 60 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        let streams = applied["verified_settings"]["encoder"]["streams"]
            .as_array()
            .unwrap();
        assert_eq!(streams[0]["gov_length"], 1000);
        assert_eq!(streams[0]["gov_length_range"], json!([1, 1000]));

        // 2. Repeating the exact same setting must issue 0 PUT requests and report restart_or_reconnect_expected=false.
        let req_count_before_noop = fake.requests().len();
        let noop = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval_secs": 60 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(noop["restart_or_reconnect_expected"], false);
        assert!(
            fake.requests()[req_count_before_noop..]
                .iter()
                .all(|req| req.method() != "PUT"),
            "no-op encoder update must not issue PUT writes"
        );

        // 3. Offline NVR channel 2 must not fall back to channel 1's 101/102 streams.
        let http_port = Url::parse(&fake.origin()).unwrap().port().unwrap();
        let mut ch2_cfg = base_camera_config(Ipv4Addr::LOCALHOST, "nvr-ch2");
        ch2_cfg.manufacturer = Some("Hikvision".to_owned());
        ch2_cfg.http_port = Some(http_port);
        ch2_cfg.main_rtsp_url = Some("rtsp://127.0.0.1/Streaming/Channels/201".to_owned());
        let (ch2_state, ch2_router, ch2_id) = build_state(ch2_cfg, None);
        let ch2_err = update_camera_device_settings(
            &ch2_state,
            &ch2_router,
            &admin,
            &ch2_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(ch2_err._http_status, 503);
    }

    #[test]
    fn mcp_device_reolink_clamps_min_and_secs_preserves_single_stream_and_skips_noop() {
        let fake_state = Arc::new(Mutex::new(FakeReolinkState {
            bright: 128,
            ir_state: "Auto".to_owned(),
            osd_name: "ClampCam".to_owned(),
            md_enabled: 1,
            md_sens: 25,
            enc: Some(json!({
                "audio": 1,
                "channel": 0,
                "mainStream": { "bitRate": 6144, "frameRate": 25, "gop": 6, "size": "3840*2160", "vType": "h265" },
                "subStream": { "bitRate": 256, "frameRate": 10, "gop": 4, "size": "640*360", "vType": "h264" }
            })),
            main_gop_range: Some((3, 8)),
            sub_gop_range: Some((1, 4)),
            set_enc_calls: 0,
        }));
        let (port, stop, handle) = spawn_fake_reolink_with_state(Arc::clone(&fake_state));
        let (state, router_tx, camera_id) = reolink_fixture(port);
        let admin = admin_principal();

        // Single stream "main" with lowest clamps to min=3 and leaves subStream.gop=4 untouched.
        let main_only = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "stream": "main", "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(main_only["restart_or_reconnect_expected"], true);
        let streams = main_only["verified_settings"]["encoder"]["streams"]
            .as_array()
            .unwrap();
        assert_eq!(streams[0]["video"]["gov_length"], 3);
        assert_eq!(streams[1]["video"]["gov_length"], 4);
        assert_eq!(fake_state.lock().unwrap().set_enc_calls, 1);

        // No-op repeat must not invoke SetEnc.
        let noop = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "stream": "main", "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(noop["restart_or_reconnect_expected"], false);
        assert_eq!(fake_state.lock().unwrap().set_enc_calls, 1);

        // keyframe_interval_secs=2 on subStream clamps within [1, 4] -> 2.
        let sub_secs = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "stream": "sub", "keyframe_interval_secs": 2 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        let streams = sub_secs["verified_settings"]["encoder"]["streams"]
            .as_array()
            .unwrap();
        assert_eq!(streams[0]["video"]["gov_length"], 3);
        assert_eq!(streams[1]["video"]["gov_length"], 2);

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn mcp_device_onvif_multi_config_jpeg_and_malformed_bounds_are_safe() {
        // 1. Malformed GovLengthRange / FrameRateRange (min > max, 0..0) must never panic.
        let mut h264_cfg = onvif_xsd::VideoEncoderConfiguration {
            encoding: onvif_xsd::VideoEncoding::H264,
            resolution: onvif_xsd::VideoResolution {
                width: 1920,
                height: 1080,
            },
            rate_control: Some(onvif_xsd::VideoRateControl {
                frame_rate_limit: 20,
                encoding_interval: 1,
                bitrate_limit: 4096,
            }),
            h264: Some(onvif_xsd::H264Configuration {
                gov_length: 40,
                h264_profile: onvif_xsd::H264Profile::Main,
            }),
            ..Default::default()
        };
        for bad_range in [(100, 10), (0, 0), (-5, 0)] {
            let opts = onvif_xsd::VideoEncoderConfigurationOptions {
                quality_range: onvif_xsd::IntRange { min: 1, max: 6 },
                h264: Some(onvif_xsd::H264Options {
                    resolutions_available: Vec::new(),
                    gov_length_range: onvif_xsd::IntRange {
                        min: bad_range.0,
                        max: bad_range.1,
                    },
                    frame_rate_range: onvif_xsd::IntRange {
                        min: bad_range.0,
                        max: bad_range.1,
                    },
                    encoding_interval_range: onvif_xsd::IntRange { min: 1, max: 1 },
                    h264_profiles_supported: Vec::new(),
                }),
                ..Default::default()
            };
            let req = parse_onvif_encoder_request(
                json!({ "keyframe_interval": "lowest" })
                    .as_object()
                    .unwrap(),
            )
            .unwrap();
            let changed = apply_onvif_encoder_request(&req, &mut h264_cfg, Some(&opts)).unwrap();
            assert!(changed);
            assert_eq!(h264_cfg.h264.as_ref().unwrap().gov_length, 20);
            h264_cfg.h264.as_mut().unwrap().gov_length = 40;
        }

        // 2. Multi-config ONVIF endpoint with H264 main [min=25, max=120], H264 sub [min=1, max=10], JPEG:
        //    updates both H264 configs with clamping, skips JPEG, and sends 0 SOAP writes for invalid/empty inputs.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let soap_state = Arc::new(Mutex::new((50i32, 30i32, Vec::<String>::new())));
        let state_srv = Arc::clone(&soap_state);
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let raw = read_http_request(&mut stream);
                let inner = if raw.contains("GetServices") {
                    format!(
                        r#"<tds:GetServicesResponse xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{port}/onvif/media_service</tds:XAddr><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service></tds:GetServicesResponse>"#
                    )
                } else if raw.contains("GetVideoEncoderConfigurationOptions") {
                    if raw.contains("enc-sub") {
                        r#"<trt:GetVideoEncoderConfigurationOptionsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"><trt:Options><tt:QualityRange><tt:Min>1</tt:Min><tt:Max>6</tt:Max></tt:QualityRange><tt:H264><tt:GovLengthRange><tt:Min>1</tt:Min><tt:Max>10</tt:Max></tt:GovLengthRange><tt:FrameRateRange><tt:Min>5</tt:Min><tt:Max>30</tt:Max></tt:FrameRateRange><tt:EncodingIntervalRange><tt:Min>1</tt:Min><tt:Max>1</tt:Max></tt:EncodingIntervalRange><tt:H264ProfilesSupported>Main</tt:H264ProfilesSupported></tt:H264></trt:Options></trt:GetVideoEncoderConfigurationOptionsResponse>"#.to_owned()
                    } else if raw.contains("enc-jpeg") {
                        r#"<trt:GetVideoEncoderConfigurationOptionsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"><trt:Options><tt:QualityRange><tt:Min>1</tt:Min><tt:Max>6</tt:Max></tt:QualityRange><tt:JPEG><tt:FrameRateRange><tt:Min>1</tt:Min><tt:Max>15</tt:Max></tt:FrameRateRange><tt:EncodingIntervalRange><tt:Min>1</tt:Min><tt:Max>1</tt:Max></tt:EncodingIntervalRange></tt:JPEG></trt:Options></trt:GetVideoEncoderConfigurationOptionsResponse>"#.to_owned()
                    } else {
                        r#"<trt:GetVideoEncoderConfigurationOptionsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"><trt:Options><tt:QualityRange><tt:Min>1</tt:Min><tt:Max>6</tt:Max></tt:QualityRange><tt:H264><tt:GovLengthRange><tt:Min>25</tt:Min><tt:Max>120</tt:Max></tt:GovLengthRange><tt:FrameRateRange><tt:Min>5</tt:Min><tt:Max>30</tt:Max></tt:FrameRateRange><tt:EncodingIntervalRange><tt:Min>1</tt:Min><tt:Max>1</tt:Max></tt:EncodingIntervalRange><tt:H264ProfilesSupported>Main</tt:H264ProfilesSupported></tt:H264></trt:Options></trt:GetVideoEncoderConfigurationOptionsResponse>"#.to_owned()
                    }
                } else if raw.contains("SetVideoEncoderConfiguration") {
                    let mut guard = state_srv.lock().unwrap();
                    if let Some(gs) = raw.find("GovLength>")
                        && let Some(ge) = raw[gs + 10..].find('<')
                        && let Ok(g) = raw[gs + 10..gs + 10 + ge].trim().parse::<i32>()
                    {
                        if raw.contains("enc-main") {
                            guard.0 = g;
                            guard.2.push("enc-main".to_owned());
                        } else if raw.contains("enc-sub") {
                            guard.1 = g;
                            guard.2.push("enc-sub".to_owned());
                        } else if raw.contains("enc-jpeg") {
                            guard.2.push("enc-jpeg".to_owned());
                        }
                    }
                    r#"<trt:SetVideoEncoderConfigurationResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"/>"#.to_owned()
                } else if raw.contains("GetVideoEncoderConfigurations") {
                    let (main_g, sub_g, _) = &*state_srv.lock().unwrap();
                    format!(
                        r#"<trt:GetVideoEncoderConfigurationsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl">
                            <trt:Configurations token="enc-main"><tt:Name>Main</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>H264</tt:Encoding><tt:Resolution><tt:Width>1920</tt:Width><tt:Height>1080</tt:Height></tt:Resolution><tt:Quality>4</tt:Quality><tt:RateControl><tt:FrameRateLimit>20</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval><tt:BitrateLimit>4096</tt:BitrateLimit></tt:RateControl><tt:H264><tt:GovLength>{main_g}</tt:GovLength><tt:H264Profile>Main</tt:H264Profile></tt:H264><tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>1</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT60S</tt:SessionTimeout></trt:Configurations>
                            <trt:Configurations token="enc-sub"><tt:Name>Sub</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>H264</tt:Encoding><tt:Resolution><tt:Width>640</tt:Width><tt:Height>360</tt:Height></tt:Resolution><tt:Quality>4</tt:Quality><tt:RateControl><tt:FrameRateLimit>15</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval><tt:BitrateLimit>512</tt:BitrateLimit></tt:RateControl><tt:H264><tt:GovLength>{sub_g}</tt:GovLength><tt:H264Profile>Main</tt:H264Profile></tt:H264><tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>1</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT60S</tt:SessionTimeout></trt:Configurations>
                            <trt:Configurations token="enc-jpeg"><tt:Name>Snap</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>JPEG</tt:Encoding><tt:Resolution><tt:Width>640</tt:Width><tt:Height>360</tt:Height></tt:Resolution><tt:Quality>4</tt:Quality><tt:RateControl><tt:FrameRateLimit>5</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval><tt:BitrateLimit>512</tt:BitrateLimit></tt:RateControl><tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>1</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT60S</tt:SessionTimeout></trt:Configurations>
                        </trt:GetVideoEncoderConfigurationsResponse>"#
                    )
                } else {
                    r#"<trt:GetOSDsResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"/>"#
                        .to_owned()
                };
                let body = format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body>{inner}</s:Body></s:Envelope>"#
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "onvif-multi");
        cfg.onvif_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();

        // Multi-config keyframe_interval="lowest" clamps enc-main to min=25 and enc-sub to max=10, skipping enc-jpeg.
        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "encoder": { "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        let configs = applied["verified_settings"]["encoder"]["configurations"]
            .as_array()
            .unwrap();
        assert_eq!(configs[0]["gov_length"], 25);
        assert_eq!(configs[1]["gov_length"], 10);
        assert_eq!(
            soap_state.lock().unwrap().2,
            vec!["enc-main".to_owned(), "enc-sub".to_owned()]
        );

        // Targeting JPEG with only keyframe_interval must report unsupported instead of claiming success.
        let jpeg_dry = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "token": "enc-jpeg", "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(jpeg_dry["validated"], false);
        assert_eq!(jpeg_dry["unsupported"], json!(["encoder"]));

        // Targeting JPEG with quality + gov_length must reject with 400.
        let jpeg_bad = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "token": "enc-jpeg", "quality": 4.0, "gov_length": 10 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(jpeg_bad._http_status, 400);

        stop.store(true, Ordering::Release);
        let _ = handle.join();
    }

    #[test]
    fn mcp_device_isapi_targeted_mjpeg_keyframe_matches_onvif_semantics() {
        let fake = FakeHikvision::builder()
            .credentials("operator", SENTINEL_SECRET)
            .start()
            .unwrap();
        fake.set_resource(
            "/ISAPI/Streaming/channels/103",
            "<StreamingChannel><id>103</id><Video><videoCodecType>MJPEG</videoCodecType><videoResolutionWidth>640</videoResolutionWidth><videoResolutionHeight>360</videoResolutionHeight><constantBitRate>512</constantBitRate><maxFrameRate>500</maxFrameRate></Video></StreamingChannel>",
        )
        .unwrap();
        let port = Url::parse(&fake.origin()).unwrap().port().unwrap();
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "isapi-mjpeg");
        cfg.manufacturer = Some("Hikvision".to_owned());
        cfg.http_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        let admin = admin_principal();

        // Keyframe-only update targeting MJPEG reports unsupported rather than fabricating GovLength.
        let mjpeg_dry = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "stream_id": 103, "keyframe_interval": "lowest" } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(mjpeg_dry["validated"], false);
        assert_eq!(mjpeg_dry["unsupported"], json!(["encoder"]));

        // Mixing video fields with gov_length on an MJPEG stream rejects with 400.
        let mjpeg_bad = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": true, "settings": { "encoder": { "stream_id": 103, "width": 640, "gov_length": 10 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(mjpeg_bad._http_status, 400);
    }

    fn dahua_fixture() -> (
        test_dahua::FakeDahua,
        ServerState,
        FacadeSender<RouterMessage>,
        String,
    ) {
        let fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ptz())
            .credentials("operator", SENTINEL_SECRET)
            .start()
            .unwrap();
        let port = Url::parse(&fake.origin()).unwrap().port().unwrap();
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "dahua-ptz");
        cfg.manufacturer = Some("Dahua".to_owned());
        cfg.http_port = Some(port);
        let (state, router_tx, camera_id) = build_state(cfg, None);
        (fake, state, router_tx, camera_id)
    }

    #[test]
    fn mcp_device_dahua_read_dry_run_policy_and_write_readback() {
        let (fake, state, router_tx, camera_id) = dahua_fixture();
        let admin = admin_principal();
        let viewer = user_principal(&state);

        let read = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(read["protocol"], "dahua");
        assert!(!read.to_string().contains(SENTINEL_SECRET));
        let sections = read["supported_sections"].as_array().unwrap();
        for expected in ["encoder", "imaging", "motion", "ptz"] {
            assert!(sections.iter().any(|s| s == expected), "missing {expected}");
        }
        assert_eq!(read["settings"]["motion"]["enabled"], true);
        assert_eq!(read["settings"]["encoder"]["streams"][0]["fps"], 30);
        assert!(
            !read["settings"]["encoder"]["capabilities"]["video_codecs"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            !read["settings"]["encoder"]["capabilities"]["resolutions"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        let dry_run = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({
                "dry_run": true,
                "settings": {
                    "motion": { "enabled": false, "sensitivity": 72 },
                    "imaging": { "brightness": 55, "contrast": 60 },
                    "encoder": { "stream": "main", "width": 1280, "height": 720, "fps": 25, "bitrate_kbps": 2048, "gov_length": 50 }
                }
            }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(dry_run["dry_run"], true);
        assert_eq!(dry_run["validated"], true);
        assert!(fake.config_writes().is_empty());

        let policy_denied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "motion": { "enabled": false } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: false,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(policy_denied._http_status, 403);

        let viewer_denied = update_camera_device_settings(
            &state,
            &router_tx,
            &viewer,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "motion": { "enabled": false } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(viewer_denied._http_status, 403);

        let excluded = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "dry_run": false, "settings": { "password": "secret" } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(excluded._http_status, 403);

        let applied = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({
                "dry_run": false,
                "settings": {
                    "motion": { "enabled": false, "sensitivity": 72 },
                    "imaging": { "brightness": 55, "contrast": 60 },
                    "encoder": { "stream": "main", "width": 1280, "height": 720, "fps": 25, "bitrate_kbps": 2048, "gov_length": 50 }
                }
            }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap();
        assert_eq!(applied["applied"], true);
        assert!(applied["verified_settings"].is_object());
        assert!(!fake.config_writes().is_empty());

        let after = get_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({}),
            future_deadline(),
        )
        .unwrap();
        assert_eq!(after["settings"]["motion"]["enabled"], false);
        assert_eq!(after["settings"]["motion"]["sensitivity"], 72);
        assert_eq!(after["settings"]["imaging"]["brightness"], 55);
        assert_eq!(after["settings"]["encoder"]["streams"][0]["width"], 1280);
        assert_eq!(after["settings"]["encoder"]["streams"][0]["height"], 720);
        assert_eq!(after["settings"]["encoder"]["streams"][0]["fps"], 25);

        let bad_fps = update_camera_device_settings(
            &state,
            &router_tx,
            &admin,
            &camera_id,
            &json!({ "settings": { "encoder": { "stream": "main", "fps": 240 } } }),
            McpDeviceWritePolicy {
                allow_camera_device_writes: true,
            },
            false,
            future_deadline(),
        )
        .unwrap_err();
        assert_eq!(bad_fps._http_status, 400);
    }

    #[test]
    fn bcudp_device_settings_snapshot_and_motion_patch_map_cleanly() {
        let mut settings = crate::reolink::BaichuanDeviceSettings::default();
        settings.pir.supported = true;
        settings.pir.enabled = Some(true);
        settings.pir.sensitivity = Some(80);
        settings.ai_people.supported = true;
        settings.ai_people.enabled = Some(true);
        settings.ai_people.sensitivity = Some(65);
        settings.email.smtp_server = Some("192.0.2.10".to_owned());
        settings.email.smtp_port = Some(2525);
        settings.email.ssl = Some(false);
        settings.ftp.server = Some("192.0.2.10".to_owned());
        settings.ftp.port = Some(2121);
        settings.ftp.only_ftps = Some(false);
        settings.email_task.enabled = Some(true);
        settings.ftp_task.enabled = Some(true);
        settings.battery.supported = true;
        settings.battery.percent = Some(98);

        let snap = bcudp_settings_to_snapshot(&settings);
        assert_eq!(snap.supported_sections, vec!["motion"]);
        assert_eq!(snap.settings["motion"]["enabled"], true);
        assert_eq!(snap.settings["motion"]["sensitivity"], 80);
        assert_eq!(
            snap.settings["motion"]["ai_alarm"]["people"]["sensitivity"],
            65
        );
        assert_eq!(snap.settings["motion"]["battery"]["percent"], 98);
        assert_eq!(
            snap.settings["motion"]["notifications"]["smtp_server"],
            "192.0.2.10"
        );
        assert_eq!(
            snap.settings["motion"]["notifications"]["ftp_server"],
            "192.0.2.10"
        );
        assert_eq!(snap.settings["motion"]["notifications"]["ftp_port"], 2121);
        assert_eq!(
            snap.settings["motion"]["notifications"]["ftp_only_ftps"],
            false
        );
        assert_eq!(
            snap.settings["motion"]["ranges"]["sensitivity"],
            json!([0, 100])
        );

        let requested = json!({
            "motion": {
                "enabled": true,
                "sensitivity": 75,
                "ai_people_sensitivity": 85
            }
        });
        let plan = validate_reolink_plan(requested.as_object().unwrap(), 100).unwrap();
        let patch = baichuan_motion_patch_from_plan(&plan);
        assert_eq!(patch.pir_enabled, Some(true));
        assert_eq!(patch.pir_sensitivity, Some(75));
        assert_eq!(patch.ai_people_sensitivity, Some(85));
        assert_eq!(patch.ai_vehicle_sensitivity, None);

        let before_snap = bcudp_settings_to_snapshot(&settings);
        let mut after_settings = settings;
        after_settings.pir.sensitivity = Some(75);
        after_settings.ai_people.sensitivity = Some(85);
        let after_snap = bcudp_settings_to_snapshot(&after_settings);
        let diff_before = bcudp_section_diff_map(&before_snap, &plan.sections);
        let diff_after = bcudp_section_diff_map(&after_snap, &plan.sections);
        assert_eq!(diff_before["motion"]["sensitivity"], 80);
        assert_eq!(diff_after["motion"]["sensitivity"], 75);
        assert_eq!(
            diff_after["motion"]["ai_alarm"]["people"]["sensitivity"],
            85
        );

        let partial = bcudp_partial_write_error(crate::reolink::BaichuanMotionUpdateError {
            applied_steps: vec!["pir".to_owned()],
            source: anyhow::anyhow!("ai write timed out"),
        })
        .into_control_error();
        assert_eq!(partial._http_status, 503);
        assert!(partial.message.contains("applied_sections=[pir]"));
        assert!(partial.message.contains("failed_section=motion"));
    }

    #[test]
    fn canonical_detections_map_and_patch_cover_all_8_kinds() {
        let map = canonical_detections_map(&[
            ("motion", (true, true, Some(true))),
            ("person", (true, false, None)),
        ]);
        for kind in crate::api::CANONICAL_DETECTION_TYPES {
            assert!(map.get(kind).is_some(), "missing canonical key {kind}");
        }
        assert_eq!(map["motion"]["enabled"], true);
        assert_eq!(map["person"]["supported"], true);
        assert_eq!(map["person"]["controllable"], false);
        assert_eq!(map["intrusion"]["supported"], false);
        assert_eq!(map["intrusion"]["controllable"], false);

        let patch_obj = json!({
            "detections": {
                "motion": false,
                "line_crossing": { "enabled": true }
            }
        });
        let parsed = parse_canonical_detections_patch(patch_obj.as_object().unwrap()).unwrap();
        assert_eq!(parsed, vec![("line_crossing", true), ("motion", false)]);

        let bad_obj = json!({ "detections": { "bogus": true } });
        assert!(parse_canonical_detections_patch(bad_obj.as_object().unwrap()).is_err());
    }

    #[test]
    fn read_camera_ptz_section_reports_onvif_ptz_and_omits_fixed_cameras() {
        let mut cfg = base_camera_config(Ipv4Addr::LOCALHOST, "tapo-c225");
        cfg.manufacturer = Some("TP-Link".to_owned());
        let fixed_entry = super::super::camera_entry(&cfg, None);
        assert!(read_camera_ptz_section(&fixed_entry).is_none());

        let runtime = Camera {
            config: cfg.clone(),
            device: DeviceInfo {
                manufacturer: Some("TP-Link".to_owned()),
                model: Some("Tapo C225".to_owned()),
                ..Default::default()
            },
            reported_manufacturer: Some("TP-Link".to_owned()),
            hostname: None,
            mac_address: None,
            ports: CameraPorts {
                onvif: Some(2020),
                ..Default::default()
            },
            capabilities: CameraCapabilities {
                ptz: true,
                ..Default::default()
            },
            event_service: None,
            profiles: Vec::new(),
            is_reolink: false,
            ptz: Some(crate::cameras::PtzInfo {
                continuous_move: true,
                onvif: Some(crate::cameras::OnvifPtzInfo {
                    service_url: "http://127.0.0.1:2020/onvif/ptz_service".to_owned(),
                    profile_token: "profile_1".to_owned(),
                    node_token: Some("node_1".to_owned()),
                }),
                ..Default::default()
            }),
            imaging: None,
        };
        let ptz_entry = super::super::camera_entry(&cfg, Some(&runtime));
        let section = read_camera_ptz_section(&ptz_entry).expect("onvif ptz section");
        assert_eq!(section["supported"], true);
        assert_eq!(section["continuous_supported"], true);
        assert_eq!(section["presets_supported"], true);
        assert_eq!(section["zoom_supported"], false);
        assert_eq!(section["transport"], "onvif");
    }
}
