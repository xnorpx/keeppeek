//! Bounded Administrator handlers for inspecting and updating on-camera hardware settings.
//!
//! Supports Reolink HTTP API, Hikvision ISAPI, and ONVIF Media adapters with
//! fail-closed policy enforcement, dry-run validation, read-back verification,
//! hard security exclusions, and non-sensitive audit logging.

use super::{
    ApiPrincipal, CameraEntry, ControlCommandError, ReolinkClient, ServerState,
    record_access_audit, unix_time_ms,
};
use crate::{
    access::{AccessRole, ClientClassificationReason},
    api::proto,
    cameras::{CameraBackend, IrCutMode, validate_pinned_onvif_endpoint},
    runtime::{FacadeSender, RouterMessage},
};
use ::isapi::management::{
    EventTrigger, Motion, MotionGrid, Preset, PtzCapabilities, Rule, RuleKind, Stream, Time,
    TimeMode,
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
const REOLINK_OSD_CHARS_MAX: usize = 32;
const REOLINK_IMAGE_VALUE_MAX: u32 = 255;
const REOLINK_MD_SENSITIVITY_MAX: u32 = 50;
const REOLINK_AI_SENSITIVITY_MAX: u32 = 100;
const ISAPI_SENSITIVITY_MAX: u32 = 100;
const ISAPI_DIMENSION_MAX: u32 = 8_192;
const ISAPI_BITRATE_KBPS_MAX: u32 = 100_000;
const ISAPI_FRAME_RATE_HUNDREDTHS_MAX: u32 = 12_000;
const ISAPI_PRESET_ID_MAX: u32 = 300;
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
    Onvif,
    RtspOnly,
}

impl CameraProtocol {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Reolink => "reolink",
            Self::Isapi => "isapi",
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
    let mut snapshot = read_camera_settings(&camera, deadline)?;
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
    let mut outcome = match execute_protocol_update(&camera, protocol, requested, dry_run, deadline)
    {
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
    if camera.configuration.onvif_port.is_some() || camera.info.ports.onvif.is_some() {
        return CameraProtocol::Onvif;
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
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    match detect_protocol(camera) {
        CameraProtocol::Reolink => read_reolink_settings(camera, deadline),
        CameraProtocol::Isapi => read_isapi_settings(camera, deadline),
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
        CameraProtocol::Reolink => update_reolink_settings(camera, requested, dry_run, deadline),
        CameraProtocol::Isapi => update_isapi_settings(camera, requested, dry_run, deadline),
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

fn open_reolink_client(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<ReolinkClient, ControlCommandError> {
    let _ = remaining_timeout(deadline)?;
    let (ip, http_port, username, password) = camera.control.as_ref().map_or_else(
        || {
            (
                camera.configuration.ip,
                camera.configuration.http_port.or(camera.info.ports.http),
                camera.configuration.username.as_str(),
                camera.configuration.password.as_str(),
            )
        },
        |control| {
            (
                control.ip,
                control.http_port,
                control.username.as_str(),
                control.password.as_str(),
            )
        },
    );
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
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let mut client = open_reolink_client(camera, deadline)?;
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let _ = remaining_timeout(deadline)?;
    if let Some(encoder) = read_reolink_encoder(&client) {
        supported.push("encoder");
        settings.insert("encoder".to_owned(), encoder);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(imaging) = read_reolink_imaging(&client) {
        supported.push("imaging");
        settings.insert("imaging".to_owned(), imaging);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(lighting) = read_reolink_lighting(&client) {
        supported.push("lighting");
        settings.insert("lighting".to_owned(), lighting);
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(motion) = read_reolink_motion(&client) {
        supported.push("motion");
        settings.insert("motion".to_owned(), motion);
    }
    read_reolink_tail_sections(&client, deadline, &mut supported, &mut settings)?;
    let _ = client.logout();
    Ok(DeviceSnapshot {
        protocol: CameraProtocol::Reolink,
        supported_sections: supported,
        settings,
    })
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

fn read_reolink_encoder(client: &ReolinkClient) -> Option<Value> {
    let profiles = client.get_enc(0).ok();
    let audio = client.get_audio_cfg(0).ok();
    if profiles.is_none() && audio.is_none() {
        return None;
    }
    let streams = profiles.unwrap_or_default().into_iter().map(|profile| {
        json!({
            "name": profile.name,
            "video": profile.video,
            "audio": profile.audio,
        })
    });
    Some(json!({
        "streams": streams.collect::<Vec<_>>(),
        "audio": audio,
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
    Some(json!({
        "enabled": enabled,
        "md_alarm": md_alarm,
        "ai_alarm": { "people": ai_people, "vehicle": ai_vehicle },
        "ranges": { "sensitivity": [0, REOLINK_MD_SENSITIVITY_MAX], "ai_sensitivity": [0, REOLINK_AI_SENSITIVITY_MAX] },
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

#[derive(Default)]
struct ReolinkPlan {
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
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
    let mut plan = validate_reolink_plan(requested).map_err(PartialWriteError::from_error)?;
    let before = read_reolink_settings(camera, deadline).map_err(PartialWriteError::from_error)?;
    filter_reolink_unsupported_sections(&mut plan, &before.supported_sections);
    let mut diff_before = Map::new();
    for section in &plan.sections {
        if let Some(value) = before.settings.get(section) {
            diff_before.insert(section.clone(), value.clone());
        }
    }
    if dry_run {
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
            "none of the requested sections are writable on this Reolink camera",
        )));
    }
    let mut client =
        open_reolink_client(camera, deadline).map_err(PartialWriteError::from_error)?;
    apply_reolink_plan(&client, &plan, deadline)?;
    let _ = client.logout();
    let (verified, warnings) = readback_reolink_verified(camera, &plan.sections, deadline);
    Ok(UpdateOutcome {
        validated: true,
        diff_before,
        diff_after: plan.diff_after,
        unsupported: plan.unsupported,
        applied_sections: plan.sections,
        verified_settings: verified,
        warnings,
        restart_or_reconnect_expected: false,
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

fn readback_reolink_verified(
    camera: &CameraEntry,
    sections: &[String],
    deadline: Instant,
) -> (Map<String, Value>, Vec<String>) {
    let mut verified = Map::new();
    let mut warnings = Vec::new();
    match read_reolink_settings(camera, deadline) {
        Ok(after) => {
            for section in sections {
                if let Some(value) = after.settings.get(section).filter(|v| !v.is_null()) {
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

fn validate_reolink_plan(
    requested: &Map<String, Value>,
) -> Result<ReolinkPlan, ControlCommandError> {
    let mut plan = ReolinkPlan::default();
    for (section, value) in requested {
        let obj = value
            .as_object()
            .ok_or_else(|| invalid(&format!("section '{section}' must be a JSON object")))?;
        match section.as_str() {
            "imaging" => parse_reolink_imaging_update(obj, &mut plan)?,
            "lighting" => parse_reolink_lighting_update(obj, &mut plan)?,
            "motion" => parse_reolink_motion_update(obj, &mut plan)?,
            "osd" => parse_reolink_osd_update(obj, &mut plan)?,
            "time" => parse_reolink_time_update(obj, &mut plan)?,
            "ptz" => parse_reolink_ptz_update(obj, &mut plan)?,
            "encoder" => plan.unsupported.push("encoder".to_owned()),
            _ => plan.unsupported.push(section.clone()),
        }
    }
    Ok(plan)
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
    plan: &mut ReolinkPlan,
) -> Result<(), ControlCommandError> {
    reject_unknown_keys(
        obj,
        &[
            "enabled",
            "sensitivity",
            "ai_people_sensitivity",
            "ai_vehicle_sensitivity",
        ],
        "motion",
    )?;
    plan.motion_enabled = optional_bool(obj, "enabled")?;
    plan.motion_sensitivity =
        optional_u32_range(obj, "sensitivity", 0, REOLINK_MD_SENSITIVITY_MAX)?;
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
    let mut supported = Vec::new();
    let mut settings = empty_sections_map();
    let _ = remaining_timeout(deadline)?;
    if let Ok(query) = Stream::list()
        && let Ok(streams) = client.query_until(&query, deadline)
    {
        supported.push("encoder");
        let items = streams.iter().map(isapi_stream_json).collect::<Vec<_>>();
        settings.insert(
            "encoder".to_owned(),
            json!({
                "streams": items,
                "ranges": {
                    "width": [1, ISAPI_DIMENSION_MAX],
                    "height": [1, ISAPI_DIMENSION_MAX],
                    "bitrate_kbps": [1, ISAPI_BITRATE_KBPS_MAX],
                    "frame_rate_hundredths": [1, ISAPI_FRAME_RATE_HUNDREDTHS_MAX],
                },
            }),
        );
    }
    let _ = remaining_timeout(deadline)?;
    if let Some(motion) = read_isapi_motion(&mut client, route.channel, deadline) {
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
    if let Some(ptz) = read_isapi_ptz(&mut client, route.channel, deadline) {
        supported.push("ptz");
        settings.insert("ptz".to_owned(), ptz);
    }
    Ok(DeviceSnapshot {
        protocol: CameraProtocol::Isapi,
        supported_sections: supported,
        settings,
    })
}

fn isapi_stream_json(stream: &Stream) -> Value {
    let doc = stream.document();
    json!({
        "id": stream.id(),
        "codec": isapi_doc_field(doc, &["Video", "videoCodecType"]),
        "width": isapi_doc_u32(doc, &["Video", "videoResolutionWidth"]),
        "height": isapi_doc_u32(doc, &["Video", "videoResolutionHeight"]),
        "bitrate_kbps": isapi_doc_u32(doc, &["Video", "constantBitRate"]),
        "frame_rate_hundredths": isapi_doc_u32(doc, &["Video", "maxFrameRate"]),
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
    Some(json!({
        "enabled": motion.as_ref().map(Motion::enabled),
        "sensitivity": motion.as_ref().and_then(Motion::sensitivity),
        "target_types": motion.as_ref().and_then(Motion::target_types),
        "grid": motion.as_ref().and_then(Motion::grid).map(isapi_motion_grid_json),
        "notify_surveillance_center": trigger.as_ref().map(EventTrigger::notifies_center),
        "rules": Value::Object(rules),
        "ranges": { "sensitivity": [0, ISAPI_SENSITIVITY_MAX] },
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
    stream: Option<(u32, Stream)>,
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
    let mut verified_map = Map::new();
    let mut warnings = Vec::new();
    match read_isapi_settings(camera, deadline) {
        Ok(verified) => {
            for section in &plan.sections {
                if let Some(value) = verified.settings.get(section).filter(|v| !v.is_null()) {
                    verified_map.insert(section.clone(), value.clone());
                } else {
                    warnings.push(format!(
                        "read-back verification did not return updated section '{section}'"
                    ));
                }
            }
        }
        Err(_) => warnings.push("post-write read-back verification failed".to_owned()),
    }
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

fn plan_isapi_encoder(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let default_stream = channel.saturating_mul(100).saturating_add(1);
    let stream_id = optional_u32_range(obj, "stream_id", 1, 99_999)?.unwrap_or(default_stream);
    let query = Stream::query(stream_id).map_err(|_| invalid("encoder.stream_id is invalid"))?;
    let mut current = client
        .query_until(&query, deadline)
        .map_err(|_| unavailable("ISAPI stream query failed"))?;
    let before = isapi_stream_json(&current);
    let width = optional_u32_range(obj, "width", 1, ISAPI_DIMENSION_MAX)?
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "videoResolutionWidth"]))
        .ok_or_else(|| invalid("encoder.width is required"))?;
    let height = optional_u32_range(obj, "height", 1, ISAPI_DIMENSION_MAX)?
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "videoResolutionHeight"]))
        .ok_or_else(|| invalid("encoder.height is required"))?;
    let bitrate = optional_u32_range(obj, "bitrate_kbps", 1, ISAPI_BITRATE_KBPS_MAX)?
        .or_else(|| isapi_doc_u32(current.document(), &["Video", "constantBitRate"]))
        .ok_or_else(|| invalid("encoder.bitrate_kbps is required"))?;
    let fps = optional_u32_range(
        obj,
        "frame_rate_hundredths",
        1,
        ISAPI_FRAME_RATE_HUNDREDTHS_MAX,
    )?
    .or_else(|| isapi_doc_u32(current.document(), &["Video", "maxFrameRate"]))
    .ok_or_else(|| invalid("encoder.frame_rate_hundredths is required"))?;
    current
        .set_video(width, height, bitrate, fps)
        .map_err(|_| invalid("encoder parameters are out of ISAPI range"))?;
    plan.diff_before.insert("encoder".to_owned(), before);
    plan.diff_after
        .insert("encoder".to_owned(), isapi_stream_json(&current));
    plan.stream = Some((stream_id, current));
    plan.sections.push("encoder".to_owned());
    plan.restart_expected = true;
    Ok(())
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
    if enabled.is_none()
        && sensitivity.is_none()
        && target_types.is_none()
        && full_grid != Some(true)
        && notify_center != Some(true)
        && rules.is_none()
    {
        return Err(invalid(
            "motion update must specify enabled, sensitivity, target_types, full_grid, notify_surveillance_center, or rules",
        ));
    }
    Ok(IsapiMotionPatch {
        enabled,
        sensitivity,
        target_types,
        full_grid: full_grid == Some(true),
        notify_center: notify_center == Some(true),
        rules,
    })
}

fn plan_isapi_motion(
    client: &mut ::isapi::blocking::Client,
    channel: u32,
    obj: &Map<String, Value>,
    plan: &mut IsapiPlan,
    deadline: Instant,
) -> Result<(), ControlCommandError> {
    let patch = parse_isapi_motion_patch(obj)?;
    let before = read_isapi_motion(client, channel, deadline).unwrap_or(Value::Null);
    let mut after = before.clone();
    if patch.enabled.is_some()
        || patch.sensitivity.is_some()
        || patch.target_types.is_some()
        || patch.full_grid
    {
        let query = Motion::query(channel).map_err(|_| invalid("invalid camera channel"))?;
        let mut motion = client
            .query_until(&query, deadline)
            .map_err(|_| unavailable("ISAPI motion query failed"))?;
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
    if let Some((_, stream)) = &plan.stream {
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

fn read_onvif_settings(
    camera: &CameraEntry,
    deadline: Instant,
) -> Result<DeviceSnapshot, ControlCommandError> {
    let endpoint = resolve_onvif_media_endpoint(camera, deadline)?;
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
        "gov_length": config.h264.as_ref().map(|h| h.gov_length),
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

fn update_onvif_settings(
    camera: &CameraEntry,
    requested: &Map<String, Value>,
    dry_run: bool,
    deadline: Instant,
) -> Result<UpdateOutcome, PartialWriteError> {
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
    let mut pending_encoder = None;
    let mut pending_osd = None;
    for (section, value) in requested {
        let obj = value.as_object().ok_or_else(|| {
            PartialWriteError::from_error(invalid(&format!(
                "section '{section}' must be a JSON object"
            )))
        })?;
        match section.as_str() {
            "encoder" => {
                let (before, config) = plan_onvif_encoder(&endpoint, obj, deadline)
                    .map_err(PartialWriteError::from_error)?;
                outcome.diff_before.insert("encoder".to_owned(), before);
                outcome
                    .diff_after
                    .insert("encoder".to_owned(), onvif_encoder_json(&config, None));
                outcome.applied_sections.push("encoder".to_owned());
                outcome.restart_or_reconnect_expected = true;
                pending_encoder = Some(config);
            }
            "osd" => {
                let (before, osd) = plan_onvif_osd(&endpoint, obj, deadline)
                    .map_err(PartialWriteError::from_error)?;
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
    apply_onvif_updates(&endpoint, pending_encoder, pending_osd, deadline)?;
    match read_onvif_settings(camera, deadline) {
        Ok(verified) => {
            for section in &outcome.applied_sections {
                if let Some(value) = verified.settings.get(section).filter(|v| !v.is_null()) {
                    outcome
                        .verified_settings
                        .insert(section.clone(), value.clone());
                } else {
                    outcome.warnings.push(format!(
                        "read-back verification did not return updated section '{section}'"
                    ));
                }
            }
        }
        Err(_) => outcome
            .warnings
            .push("post-write read-back verification failed".to_owned()),
    }
    Ok(outcome)
}

fn plan_onvif_encoder(
    endpoint: &OnvifMediaEndpoint,
    obj: &Map<String, Value>,
    deadline: Instant,
) -> Result<(Value, onvif_xsd::VideoEncoderConfiguration), ControlCommandError> {
    let client = endpoint.client(deadline)?;
    let configs = onvif_media::get_video_encoder_configurations(
        &client,
        &onvif_media::GetVideoEncoderConfigurations {},
    )
    .map_err(|_| unavailable("ONVIF GetVideoEncoderConfigurations failed"))?
    .configurations;
    let token_filter = optional_printable_str(obj, "token", 64)?;
    let mut config = configs
        .into_iter()
        .find(|cfg| {
            token_filter
                .as_deref()
                .is_none_or(|token| cfg.token.0 == token)
        })
        .ok_or_else(|| invalid("matching ONVIF video encoder configuration was not found"))?;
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
    let before = onvif_encoder_json(&config, options.as_ref().map(onvif_encoder_options_json));
    apply_onvif_encoder_fields(obj, &mut config, options.as_ref())?;
    Ok((before, config))
}

struct OnvifEncodingBounds<'a> {
    resolutions: &'a [onvif_xsd::VideoResolution],
    fps_range: Option<(i32, i32)>,
    gov_range: Option<(i32, i32)>,
}

fn select_onvif_encoding_bounds<'a>(
    encoding: &onvif_xsd::VideoEncoding,
    options: Option<&'a onvif_xsd::VideoEncoderConfigurationOptions>,
) -> OnvifEncodingBounds<'a> {
    let Some(opts) = options else {
        return OnvifEncodingBounds {
            resolutions: &[],
            fps_range: None,
            gov_range: None,
        };
    };
    match encoding {
        onvif_xsd::VideoEncoding::H264 => opts.h264.as_ref().map_or(
            OnvifEncodingBounds {
                resolutions: &[],
                fps_range: None,
                gov_range: None,
            },
            |h| OnvifEncodingBounds {
                resolutions: &h.resolutions_available,
                fps_range: Some((h.frame_rate_range.min, h.frame_rate_range.max)),
                gov_range: Some((h.gov_length_range.min, h.gov_length_range.max)),
            },
        ),
        onvif_xsd::VideoEncoding::Jpeg => opts.jpeg.as_ref().map_or(
            OnvifEncodingBounds {
                resolutions: &[],
                fps_range: None,
                gov_range: None,
            },
            |j| OnvifEncodingBounds {
                resolutions: &j.resolutions_available,
                fps_range: Some((j.frame_rate_range.min, j.frame_rate_range.max)),
                gov_range: None,
            },
        ),
        onvif_xsd::VideoEncoding::Mpeg4 => opts.mpeg4.as_ref().map_or(
            OnvifEncodingBounds {
                resolutions: &[],
                fps_range: None,
                gov_range: None,
            },
            |m| OnvifEncodingBounds {
                resolutions: &m.resolutions_available,
                fps_range: Some((m.frame_rate_range.min, m.frame_rate_range.max)),
                gov_range: Some((m.gov_length_range.min, m.gov_length_range.max)),
            },
        ),
        onvif_xsd::VideoEncoding::__Unknown__(_) => OnvifEncodingBounds {
            resolutions: &[],
            fps_range: None,
            gov_range: None,
        },
    }
}

fn apply_onvif_encoder_fields(
    obj: &Map<String, Value>,
    config: &mut onvif_xsd::VideoEncoderConfiguration,
    options: Option<&onvif_xsd::VideoEncoderConfigurationOptions>,
) -> Result<(), ControlCommandError> {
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
        ],
        "encoder",
    )?;
    let bounds = select_onvif_encoding_bounds(&config.encoding, options);
    if let Some(quality) = optional_f64(obj, "quality")? {
        let (min, max) = options.map_or((ONVIF_QUALITY_MIN, ONVIF_QUALITY_MAX), |opts| {
            (
                f64::from(opts.quality_range.min).max(ONVIF_QUALITY_MIN),
                f64::from(opts.quality_range.max),
            )
        });
        if quality < min || quality > max {
            return Err(invalid(&format!(
                "encoder.quality must be within range {min}..={max}"
            )));
        }
        config.quality = quality;
    }
    if let Some(fps) = optional_i32(obj, "frame_rate_limit")? {
        let (min, max) = bounds.fps_range.unwrap_or((ONVIF_FPS_MIN, ONVIF_FPS_MAX));
        if fps < min || fps > max {
            return Err(invalid(&format!(
                "encoder.frame_rate_limit must be within range {min}..={max}"
            )));
        }
        let rc = config.rate_control.get_or_insert_with(Default::default);
        rc.frame_rate_limit = fps;
    }
    if let Some(bitrate) = optional_i32(obj, "bitrate_limit")? {
        if !(1..=100_000).contains(&bitrate) {
            return Err(invalid(
                "encoder.bitrate_limit must be between 1 and 100000",
            ));
        }
        let rc = config.rate_control.get_or_insert_with(Default::default);
        rc.bitrate_limit = bitrate;
    }
    apply_onvif_resolution_and_gov(obj, config, &bounds)
}

fn apply_onvif_resolution_and_gov(
    obj: &Map<String, Value>,
    config: &mut onvif_xsd::VideoEncoderConfiguration,
    bounds: &OnvifEncodingBounds<'_>,
) -> Result<(), ControlCommandError> {
    let width = optional_i32(obj, "width")?;
    let height = optional_i32(obj, "height")?;
    if width.is_some() || height.is_some() {
        let next_w = width.unwrap_or(config.resolution.width);
        let next_h = height.unwrap_or(config.resolution.height);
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
        config.resolution.width = next_w;
        config.resolution.height = next_h;
    }
    if let Some(gov) = optional_i32(obj, "gov_length")? {
        let (min, max) = bounds.gov_range.unwrap_or((ONVIF_GOV_MIN, ONVIF_GOV_MAX));
        if gov < min || gov > max {
            return Err(invalid(&format!(
                "encoder.gov_length must be within range {min}..={max}"
            )));
        }
        if let Some(h264) = config.h264.as_mut() {
            h264.gov_length = gov;
        }
    }
    Ok(())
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
    encoder: Option<onvif_xsd::VideoEncoderConfiguration>,
    osd: Option<onvif_xsd::Osdconfiguration>,
    deadline: Instant,
) -> Result<(), PartialWriteError> {
    let mut applied = Vec::new();
    if let Some(configuration) = encoder {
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
    }

    fn spawn_fake_reolink() -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let state = Arc::new(Mutex::new(FakeReolinkState {
            bright: 128,
            ir_state: "Auto".to_owned(),
            osd_name: "FrontCam".to_owned(),
            md_enabled: 1,
            md_sens: 25,
        }));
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
        let param = &parsed[0]["param"];
        let mut st = state.lock().unwrap();
        let value = match cmd {
            "Login" => json!({ "Token": { "name": "tok-123", "leaseTime": 3600 } }),
            "Logout" => json!({ "rspCode": 200 }),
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
        let fps = Arc::new(Mutex::new(20i32));
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let req = read_http_request(&mut stream);
                let body = handle_fake_onvif_soap(&req, port, &fps);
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

    fn handle_fake_onvif_soap(raw: &str, port: u16, fps: &Mutex<i32>) -> String {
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
            if let Some(start) = raw.find("FrameRateLimit>")
                && let Some(end) = raw[start + 15..].find('<')
                && let Ok(parsed) = raw[start + 15..start + 15 + end].trim().parse::<i32>()
            {
                *fps.lock().unwrap() = parsed;
            }
            r#"<trt:SetVideoEncoderConfigurationResponse xmlns:trt="http://www.onvif.org/ver10/media/wsdl"/>"#
                .to_owned()
        } else if raw.contains("GetVideoEncoderConfigurations") {
            let current_fps = *fps.lock().unwrap();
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
                        <tt:H264><tt:GovLength>30</tt:GovLength><tt:H264Profile>Main</tt:H264Profile></tt:H264>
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
        let encoded = isapi_stream_json(&streams[0]);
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
}
