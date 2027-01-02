use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use onvif::soap::client::{AuthType, ClientBuilder, Credentials as OnvifCredentials};
use schema::onvif as onvif_xsd;
use serde_json::Value;
use tapo::blocking::{ControlClient, RequestIdempotency};
use tapo::control::{
    goto_preset as tapo_goto_preset_req, motor_move_step, motor_stop, probe_motion_detection,
    probe_presets, set_motion_detection, set_privacy_mode as tapo_set_privacy_mode_req,
};
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::legacy::BatchSubRequest;
use tapo::model::{MotionConfig as TapoMotionConfig, Preset as TapoPreset};

use super::{CameraEntry, ControlCommandError, MotionDetection, ReolinkClient, ServerState, proto};
use crate::cameras::tapo::{
    TapoControlPool, TapoControlProtocol, camera_account_credentials, is_tapo_identity,
};
use crate::cameras::{CameraConfig, OnvifPtzInfo, validate_pinned_onvif_endpoint};

const ONVIF_PTZ_TIMEOUT: Duration = Duration::from_secs(5);
const ONVIF_PTZ_CLIENT_CACHE_MAX: usize = 64;
const TAPO_PTZ_STEP_MS_DEFAULT: u64 = 120;
const TAPO_PTZ_STEP_MS_MIN: u64 = 50;
const TAPO_PTZ_STEP_MS_MAX: u64 = 10_000;
const TAPO_PRIVACY_SYNC_MAX: usize = 128;
const TAPO_PRIVACY_SYNC_LOOPS_MAX: usize = 8;

mod capabilities;
mod detections;
mod doorbell;
mod ptz;
pub(super) use capabilities::{DahuaReport, Report, minimal_runtime_camera, ptz_capability};
pub(super) use detections::{discovered_kinds_for_camera, parse_reolink_ai_state};
pub(super) use doorbell::{
    handle_get_chime_settings, handle_get_doorbell_settings, handle_set_chime_settings,
    handle_set_doorbell_settings,
};
pub(super) use ptz::{
    Owner, PtzTimerSlot, close_session, handle_ptz, handle_ptz_authorized, mcp_force_stop,
    mcp_force_stop_if_generation, mcp_schedule_stop_generation, stop_for_privacy,
};

pub(super) enum VendorControl {
    Reolink,
    Hikvision(crate::isapi::Route),
    Dahua(crate::dahua::Route),
    Tapo,
    OnvifPtz(OnvifPtzInfo),
}

pub(super) fn has_tapo_control_credentials(config: &CameraConfig) -> bool {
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

pub(super) fn is_tapo_camera_entry(camera: &CameraEntry) -> bool {
    !camera.info.is_reolink
        && (camera.configuration.tapo.is_some()
            || is_tapo_identity(
                camera.info.manufacturer.as_deref(),
                camera.info.model.as_deref(),
                &[],
                Some(&camera.configuration),
            ))
}

pub(super) fn onvif_ptz_info(camera: &CameraEntry) -> Option<OnvifPtzInfo> {
    camera
        .runtime_camera
        .as_ref()
        .and_then(|runtime| runtime.ptz.as_ref())
        .and_then(|ptz| ptz.onvif.clone())
}

pub(super) fn vendor_control(camera: &CameraEntry) -> Option<VendorControl> {
    if camera.control.is_some() {
        return Some(VendorControl::Reolink);
    }
    if let Some(route) = hikvision_route(camera) {
        return Some(VendorControl::Hikvision(route));
    }
    if let Some(route) = dahua_route(camera) {
        return Some(VendorControl::Dahua(route));
    }
    if has_tapo_control_credentials(&camera.configuration) {
        return Some(VendorControl::Tapo);
    }
    onvif_ptz_info(camera).map(VendorControl::OnvifPtz)
}

pub(in crate::server) fn ptz_transport_label(camera: &CameraEntry) -> &'static str {
    match vendor_control(camera) {
        Some(VendorControl::Reolink) => "reolink",
        Some(VendorControl::Hikvision(_)) => "hikvision",
        Some(VendorControl::Dahua(_)) => "dahua",
        Some(VendorControl::Tapo) => "tapo",
        Some(VendorControl::OnvifPtz(_)) => "onvif",
        None => "none",
    }
}

pub(super) fn available(camera: &CameraEntry) -> bool {
    vendor_control(camera).is_some()
}

pub(super) enum Movement {
    Hikvision(::isapi::Ptz),
    Dahua {
        code: ::dahua::PtzCode,
        arg1: u32,
        arg2: u32,
        arg3: u32,
    },
    Reolink(super::PtzOp, u32),
    Tapo {
        angle_deg: u16,
        step_ms: u64,
        child_id: Option<String>,
    },
    OnvifPtz {
        info: OnvifPtzInfo,
        pan: f32,
        tilt: f32,
        zoom: f32,
    },
}

impl Movement {
    pub const fn dahua_code(&self) -> Option<::dahua::PtzCode> {
        match self {
            Self::Dahua { code, .. } => Some(*code),
            Self::Hikvision(_) | Self::Reolink(..) | Self::Tapo { .. } | Self::OnvifPtz { .. } => {
                None
            }
        }
    }

    pub const fn tapo_step(&self) -> Option<(u16, u64)> {
        match self {
            Self::Tapo {
                angle_deg, step_ms, ..
            } => Some((*angle_deg, *step_ms)),
            _ => None,
        }
    }

    pub fn send(self, camera: &CameraEntry) -> anyhow::Result<()> {
        self.send_with_previous_dahua_code(camera, None)
    }

    pub fn send_with_previous_dahua_code(
        self,
        camera: &CameraEntry,
        previous_dahua_code: Option<::dahua::PtzCode>,
    ) -> anyhow::Result<()> {
        match self {
            Self::Hikvision(velocity) => send_hikvision_move(camera, velocity),
            Self::Dahua {
                code,
                arg1,
                arg2,
                arg3,
            } => send_dahua_move(camera, previous_dahua_code, code, arg1, arg2, arg3),
            Self::Reolink(operation, speed) => super::reolink_ptz(
                camera
                    .control
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Reolink control is unavailable"))?,
                operation,
                speed,
            ),
            Self::Tapo {
                angle_deg,
                child_id,
                ..
            } => tapo_move_step(camera, angle_deg, child_id.as_deref())
                .map_err(|err| anyhow::anyhow!("{}", err.message)),
            Self::OnvifPtz {
                info,
                pan,
                tilt,
                zoom,
            } => send_onvif_continuous_move(camera, &info, pan, tilt, zoom),
        }
    }
}

fn send_hikvision_move(camera: &CameraEntry, velocity: ::isapi::Ptz) -> anyhow::Result<()> {
    let route = hikvision_route(camera)
        .ok_or_else(|| anyhow::anyhow!("Hikvision control is unavailable"))?;
    let response =
        hikvision_client(camera, &route)?.command(&velocity.continuous(route.channel)?)?;
    anyhow::ensure!(
        !response.reboot_required(),
        "camera did not confirm immediate PTZ operation"
    );
    Ok(())
}

fn send_dahua_move(
    camera: &CameraEntry,
    previous_dahua_code: Option<::dahua::PtzCode>,
    code: ::dahua::PtzCode,
    arg1: u32,
    arg2: u32,
    arg3: u32,
) -> anyhow::Result<()> {
    let route =
        dahua_route(camera).ok_or_else(|| anyhow::anyhow!("Dahua control is unavailable"))?;
    let mut client = dahua_client(camera, &route)?;
    if let Some(previous) = previous_dahua_code
        && previous != code
    {
        let _ = client.ptz_stop(route.channel, previous);
    }
    client.ptz_start(route.channel, code, arg1, arg2, arg3)?;
    Ok(())
}

fn prefer_onvif_continuous_for_tapo(camera: &CameraEntry) -> Option<OnvifPtzInfo> {
    if tapo_child_id(camera).is_some() {
        return None;
    }
    let ptz = camera.runtime_camera.as_ref()?.ptz.as_ref()?;
    if !ptz.continuous_move {
        return None;
    }
    ptz.onvif.clone()
}

pub(super) fn movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(_)) => hikvision_movement(camera, movement),
        Some(VendorControl::Dahua(_)) => dahua_movement(camera, movement),
        Some(VendorControl::Tapo) => {
            if let Some(info) = prefer_onvif_continuous_for_tapo(camera) {
                if movement.zoom != 0.0 {
                    return Err(unsupported("Tapo PTZ does not support zoom"));
                }
                return onvif_movement(movement, info);
            }
            tapo_movement(camera, movement)
        }
        Some(VendorControl::OnvifPtz(info)) => onvif_movement(movement, info),
        Some(VendorControl::Reolink) | None => {
            let (operation, speed) = super::ptz_continuous_operation(movement)?;
            Ok(Movement::Reolink(operation, speed))
        }
    }
}

fn tapo_movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    if movement.zoom != 0.0 {
        return Err(unsupported("Tapo 443 PTZ does not support zoom"));
    }
    if movement.pan == 0.0 && movement.tilt == 0.0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "Tapo PTZ requires pan or tilt movement",
        ));
    }
    let deg = movement.tilt.atan2(movement.pan).to_degrees().round() as i32;
    let angle_deg = u16::try_from(deg.rem_euclid(360)).unwrap_or(0);
    let step_ms = camera
        .configuration
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.ptz_step_ms)
        .unwrap_or(TAPO_PTZ_STEP_MS_DEFAULT)
        .clamp(TAPO_PTZ_STEP_MS_MIN, TAPO_PTZ_STEP_MS_MAX);
    let child_id = tapo_child_id(camera).map(str::to_owned);
    Ok(Movement::Tapo {
        angle_deg,
        step_ms,
        child_id,
    })
}

fn onvif_movement(
    movement: &proto::PtzContinuous,
    info: OnvifPtzInfo,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    Ok(Movement::OnvifPtz {
        info,
        pan: movement.pan,
        tilt: movement.tilt,
        zoom: movement.zoom,
    })
}

fn validate_ptz_axes(movement: &proto::PtzContinuous) -> Result<(), ControlCommandError> {
    let axes = [movement.pan, movement.tilt, movement.zoom];
    if axes
        .iter()
        .any(|axis| !axis.is_finite() || !(-1.0..=1.0).contains(axis))
        || axes.iter().all(|axis| *axis == 0.0)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "PTZ axes must be finite, normalized, and not all zero",
        ));
    }
    Ok(())
}

fn hikvision_movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    let capabilities = camera
        .hikvision
        .as_ref()
        .and_then(|report| report.ptz.as_ref())
        .ok_or_else(|| unsupported("camera PTZ capabilities are not verified"))?;
    let pan = axis_speed(movement.pan, capabilities.pan_range())?;
    let tilt = axis_speed(movement.tilt, capabilities.tilt_range())?;
    let zoom = axis_speed(movement.zoom, capabilities.zoom_range())?;
    let velocity = ::isapi::Ptz::new(pan, tilt, zoom).map_err(|_| {
        ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, "invalid PTZ speed")
    })?;
    Ok(Movement::Hikvision(velocity))
}

fn dahua_movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    let capabilities = camera
        .dahua
        .as_ref()
        .and_then(|report| report.ptz.as_ref())
        .filter(|ptz| ptz.supported)
        .ok_or_else(|| unsupported("camera PTZ capabilities are not verified"))?;
    let has_pan_tilt = movement.pan != 0.0 || movement.tilt != 0.0;
    if has_pan_tilt && movement.zoom != 0.0 {
        return Err(unsupported(
            "simultaneous PTZ steering and zoom is unavailable",
        ));
    }
    if has_pan_tilt && !capabilities.supports_pan_tilt {
        return Err(unsupported("camera does not report pan/tilt support"));
    }
    if movement.zoom != 0.0 && !capabilities.supports_zoom {
        return Err(unsupported("camera does not report zoom support"));
    }
    let (code, arg1, arg2, arg3) = map_dahua_ptz(movement)?;
    Ok(Movement::Dahua {
        code,
        arg1,
        arg2,
        arg3,
    })
}

fn map_dahua_ptz(
    movement: &proto::PtzContinuous,
) -> Result<(::dahua::PtzCode, u32, u32, u32), ControlCommandError> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let pan_cmp = movement
        .pan
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid pan axis"))?;
    let tilt_cmp = movement
        .tilt
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid tilt axis"))?;
    let zoom_cmp = movement
        .zoom
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid zoom axis"))?;
    let pan = dahua_speed(movement.pan);
    let tilt = dahua_speed(movement.tilt);
    let zoom = dahua_speed(movement.zoom);
    let mapped = match (pan_cmp, tilt_cmp, zoom_cmp) {
        (Less, Greater, _) => (::dahua::PtzCode::LeftUp, tilt, pan, 0),
        (Less, Less, _) => (::dahua::PtzCode::LeftDown, tilt, pan, 0),
        (Greater, Greater, _) => (::dahua::PtzCode::RightUp, tilt, pan, 0),
        (Greater, Less, _) => (::dahua::PtzCode::RightDown, tilt, pan, 0),
        (Less, Equal, _) => (::dahua::PtzCode::Left, 0, pan, 0),
        (Greater, Equal, _) => (::dahua::PtzCode::Right, 0, pan, 0),
        (Equal, Greater, _) => (::dahua::PtzCode::Up, 0, tilt, 0),
        (Equal, Less, _) => (::dahua::PtzCode::Down, 0, tilt, 0),
        (_, _, Greater) => (::dahua::PtzCode::ZoomTele, 0, zoom, 0),
        (_, _, Less) => (::dahua::PtzCode::ZoomWide, 0, zoom, 0),
        _ => return Err(unsupported("PTZ movement must include a nonzero axis")),
    };
    Ok(mapped)
}

fn dahua_speed(axis: f32) -> u32 {
    let steps = (axis.abs() * 8.0).round();
    if steps <= 1.0 {
        1
    } else if steps >= 8.0 {
        8
    } else {
        steps as u32
    }
}

fn unsupported(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::UnsupportedRequest, 501, message)
}

fn axis_speed(axis: f32, range: Option<[i8; 2]>) -> Result<i8, ControlCommandError> {
    if axis == 0.0 {
        return Ok(0);
    }
    let [min, max] =
        range.ok_or_else(|| unsupported("camera does not report support for this PTZ axis"))?;
    let limit = if axis < 0.0 {
        f32::from(min).abs()
    } else {
        f32::from(max)
    };
    if limit == 0.0 {
        return Err(unsupported(
            "camera does not report support for this PTZ direction",
        ));
    }
    Ok((axis.signum() * (axis.abs() * limit).round().max(1.0)) as i8)
}

#[cfg(test)]
pub(super) fn stop(camera: &CameraEntry) -> anyhow::Result<()> {
    stop_with_dahua_code(camera, None)
}

pub(super) fn stop_with_dahua_code(
    camera: &CameraEntry,
    dahua_code: Option<::dahua::PtzCode>,
) -> anyhow::Result<()> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(_)) => {
            Movement::Hikvision(::isapi::Ptz::new(0, 0, 0)?).send(camera)
        }
        Some(VendorControl::Dahua(route)) => {
            let code = dahua_code.unwrap_or(::dahua::PtzCode::Up);
            dahua_client(camera, &route)?.ptz_stop(route.channel, code)?;
            Ok(())
        }
        Some(VendorControl::Tapo) => {
            if let Some(info) = prefer_onvif_continuous_for_tapo(camera)
                && onvif_stop(camera, &info).is_ok()
            {
                return Ok(());
            }
            tapo_motor_stop(camera, tapo_child_id(camera))
                .map_err(|err| anyhow::anyhow!("{}", err.message))
        }
        Some(VendorControl::OnvifPtz(info)) => onvif_stop(camera, &info),
        Some(VendorControl::Reolink) | None => {
            Movement::Reolink(super::PtzOp::Stop, super::PTZ_STOP_SPEED).send(camera)
        }
    }
}

pub(in crate::server) fn presets(
    camera: &CameraEntry,
) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    if !ptz_capability(camera).presets {
        return Err(unsupported("camera does not report preset support"));
    }
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => hikvision_presets(camera, &route),
        Some(VendorControl::Dahua(route)) => dahua_presets(camera, &route),
        Some(VendorControl::Tapo) => tapo_presets(camera),
        Some(VendorControl::OnvifPtz(info)) => onvif_presets(camera, &info),
        Some(VendorControl::Reolink) | None => reolink_presets(camera),
    }
}

fn hikvision_presets(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    let result = (|| -> anyhow::Result<_> {
        let mut client = hikvision_client(camera, route)?;
        Ok(client
            .query(&::isapi::management::Preset::list(route.channel)?)?
            .into_iter()
            .map(|preset| proto::PtzPreset {
                preset_id: preset.id(),
                name: preset.name().to_owned(),
            })
            .collect())
    })();
    result.map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera PTZ preset query failed",
        )
    })
}

fn dahua_presets(
    camera: &CameraEntry,
    route: &crate::dahua::Route,
) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    let result = (|| -> anyhow::Result<_> {
        let mut client = dahua_client(camera, route)?;
        Ok(client
            .ptz_presets(route.channel)?
            .into_iter()
            .map(|preset| proto::PtzPreset {
                preset_id: preset.index,
                name: preset.name,
            })
            .collect())
    })();
    result.map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera PTZ preset query failed",
        )
    })
}

fn reolink_presets(camera: &CameraEntry) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    let control = camera.control.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "camera PTZ transport is unavailable",
        )
    })?;
    super::reolink_ptz_presets(control)
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                "camera PTZ preset query failed",
            )
        })?
        .into_iter()
        .map(super::proto_ptz_preset)
        .collect()
}

pub(super) fn goto_preset(camera: &CameraEntry, preset: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        ptz_capability(camera).presets,
        "camera does not report preset support"
    );
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => {
            let response = hikvision_client(camera, &route)?
                .command(&::isapi::Ptz::goto_preset(route.channel, preset)?)?;
            anyhow::ensure!(
                !response.reboot_required(),
                "camera did not confirm immediate preset operation"
            );
            Ok(())
        }
        Some(VendorControl::Dahua(route)) => {
            dahua_client(camera, &route)?.ptz_goto_preset(route.channel, preset)?;
            Ok(())
        }
        Some(VendorControl::Tapo) => tapo_goto_preset(camera, preset),
        Some(VendorControl::OnvifPtz(info)) => onvif_goto_preset(camera, &info, preset),
        Some(VendorControl::Reolink) | None => super::reolink_goto_preset(
            camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Reolink control is unavailable"))?,
            preset,
        ),
    }
}

pub(super) fn tapo_child_id(camera: &CameraEntry) -> Option<&str> {
    camera
        .configuration
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.child_device_id.as_deref())
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

pub(super) fn tapo_client(
    camera: &CameraEntry,
) -> Result<(bool, Arc<ControlClient>), ControlCommandError> {
    let (_, is_klap, client) = TapoControlPool::global()
        .get_or_create_for_camera(&camera.configuration)
        .map_err(|error| {
            let redacted = redact_tapo_text(camera, error.to_string());
            ControlCommandError::new(proto::ErrorCode::Unavailable, 503, redacted)
        })?;
    Ok((is_klap, client))
}

pub(super) fn execute_tapo_subrequest(
    client: &ControlClient,
    child_id: Option<&str>,
    sub: BatchSubRequest,
    idempotency: RequestIdempotency,
) -> Result<Value, TapoError> {
    crate::tapo::execute_control_subrequest(client, child_id, sub, idempotency)
}

pub(super) fn execute_tapo_json(
    client: &ControlClient,
    child_id: Option<&str>,
    request: Value,
    idempotency: RequestIdempotency,
) -> Result<Value, TapoError> {
    let resp = if let Some(id) = child_id {
        client.execute_child(id, request, idempotency)?
    } else {
        client.execute_json(request, idempotency)?
    };
    unwrap_tapo_result(resp)
}

fn unwrap_tapo_result(val: Value) -> Result<Value, TapoError> {
    if let Some(code) = val.get("error_code").and_then(Value::as_i64)
        && code != 0
    {
        let retry = crate::tapo::suspension_secs_from_value(&val);
        return Err(TapoError::from_vendor_code(code, retry));
    }
    Ok(val.get("result").cloned().unwrap_or(val))
}

pub(super) fn redact_tapo_text(camera: &CameraEntry, text: String) -> String {
    let mut scrubbed = text;
    if !camera.configuration.password.is_empty() {
        scrubbed = scrubbed.replace(&camera.configuration.password, "[REDACTED]");
    }
    if let Some(tapo_cfg) = &camera.configuration.tapo {
        for secret in tapo_cfg.redaction_values() {
            scrubbed = scrubbed.replace(&secret, "[REDACTED]");
        }
    }
    scrubbed
}

pub(super) fn map_tapo_control_error(
    camera: &CameraEntry,
    error: &TapoError,
) -> ControlCommandError {
    match error.kind() {
        TapoErrorKind::PrivacyModeActive => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "Tapo privacy mode is active",
        ),
        TapoErrorKind::MotorBusy => {
            ControlCommandError::new(proto::ErrorCode::Rejected, 409, "Tapo motor is busy")
        }
        TapoErrorKind::MotorLocked => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "Tapo motor reached range limit or private area",
        ),
        TapoErrorKind::PresetMissing => ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "Tapo PTZ preset was not found",
        ),
        TapoErrorKind::Suspended { retry_after_secs } => ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!(
                "Tapo device temporarily suspended authentication (retry after {retry_after_secs}s)"
            ),
        ),
        TapoErrorKind::UnsupportedMethod => ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "Tapo device does not support this method",
        ),
        TapoErrorKind::InvalidInput => ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            redact_tapo_text(camera, error.to_string()),
        ),
        TapoErrorKind::InvalidCameraAccount
        | TapoErrorKind::InvalidAccountSecret
        | TapoErrorKind::InvalidMediaSecret => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            401,
            "Tapo camera rejected control credentials",
        ),
        TapoErrorKind::TlsMismatch => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            502,
            "Tapo TLS certificate or fingerprint mismatch",
        ),
        TapoErrorKind::Timeout => ControlCommandError::new(
            proto::ErrorCode::Timeout,
            504,
            "Tapo control request timed out",
        ),
        TapoErrorKind::AsleepOrOffline => ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "Tapo device is asleep or offline",
        ),
        TapoErrorKind::TooManyClients => ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "Tapo device client or request limit reached",
        ),
        _ => ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            redact_tapo_text(camera, error.to_string()),
        ),
    }
}

fn tapo_move_step(
    camera: &CameraEntry,
    angle_deg: u16,
    child_id: Option<&str>,
) -> Result<(), ControlCommandError> {
    let (_, client) = tapo_client(camera)?;
    let req = motor_move_step(angle_deg).map_err(|err| map_tapo_control_error(camera, &err))?;
    execute_tapo_json(
        &client,
        child_id,
        req,
        RequestIdempotency::NonIdempotentWrite,
    )
    .map(|_| ())
    .map_err(|err| map_tapo_control_error(camera, &err))
}

fn tapo_motor_stop(
    camera: &CameraEntry,
    child_id: Option<&str>,
) -> Result<(), ControlCommandError> {
    let (_, client) = tapo_client(camera)?;
    execute_tapo_json(
        &client,
        child_id,
        motor_stop(),
        RequestIdempotency::NonIdempotentWrite,
    )
    .map(|_| ())
    .map_err(|err| map_tapo_control_error(camera, &err))
}

struct TapoPrivacySyncSlot {
    desired_enabled: bool,
    camera: CameraEntry,
    in_flight: bool,
}

fn tapo_privacy_sync_slots() -> &'static Mutex<HashMap<String, TapoPrivacySyncSlot>> {
    static SLOTS: OnceLock<Mutex<HashMap<String, TapoPrivacySyncSlot>>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn tapo_set_privacy_mask(camera: &CameraEntry, enabled: bool) -> Result<(), ControlCommandError> {
    let (_, client) = tapo_client(camera)?;
    let result = tapo_child_id(camera).map_or_else(
        || client.set_privacy_mode(enabled),
        |child_id| {
            execute_tapo_subrequest(
                &client,
                Some(child_id),
                tapo_set_privacy_mode_req(enabled),
                RequestIdempotency::NonIdempotentWrite,
            )
            .map(|_| ())
        },
    );
    result.map_err(|err| map_tapo_control_error(camera, &err))
}

/// Applies the Tapo hardware privacy lens mask on a background thread with per-camera coalescing.
pub(super) fn sync_tapo_privacy_mask(camera: &CameraEntry, enabled: bool) {
    if !has_tapo_control_credentials(&camera.configuration) {
        return;
    }
    let source_id = camera.info.id.clone();
    {
        let mut slots = tapo_privacy_sync_slots()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !slots.contains_key(&source_id) && slots.len() >= TAPO_PRIVACY_SYNC_MAX {
            slots.retain(|_, slot| slot.in_flight);
        }
        if let Some(slot) = slots.get_mut(&source_id) {
            slot.desired_enabled = enabled;
            slot.camera = camera.clone();
            if slot.in_flight {
                return;
            }
            slot.in_flight = true;
        } else {
            slots.insert(
                source_id.clone(),
                TapoPrivacySyncSlot {
                    desired_enabled: enabled,
                    camera: camera.clone(),
                    in_flight: true,
                },
            );
        }
    }
    let thread_source_id = source_id.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("tapo-privacy-sync".to_owned())
        .spawn(move || {
            for _ in 0..TAPO_PRIVACY_SYNC_LOOPS_MAX {
                let (cam, target) = {
                    let slots = tapo_privacy_sync_slots()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(slot) = slots.get(&thread_source_id) else {
                        return;
                    };
                    (slot.camera.clone(), slot.desired_enabled)
                };
                match tapo_set_privacy_mask(&cam, target) {
                    Ok(()) => {
                        tracing::info!(
                            source_id = %cam.info.id,
                            enabled = target,
                            "synced Tapo hardware privacy lens mask"
                        );
                    }
                    Err(err) if err.code == proto::ErrorCode::UnsupportedRequest => {
                        tracing::debug!(
                            source_id = %cam.info.id,
                            enabled = target,
                            reason = %err.message,
                            "Tapo device does not support hardware privacy lens mask"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            source_id = %cam.info.id,
                            enabled = target,
                            reason = %err.message,
                            "failed to sync Tapo hardware privacy lens mask"
                        );
                    }
                }
                let mut slots = tapo_privacy_sync_slots()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(slot) = slots.get_mut(&thread_source_id) {
                    if slot.desired_enabled == target {
                        slot.in_flight = false;
                        return;
                    }
                } else {
                    return;
                }
            }
            let mut slots = tapo_privacy_sync_slots()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot) = slots.get_mut(&thread_source_id) {
                slot.in_flight = false;
            }
        })
    {
        tracing::warn!(%source_id, %error, "unable to start Tapo privacy sync thread");
        let mut slots = tapo_privacy_sync_slots()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(&source_id) {
            slot.in_flight = false;
        }
    }
}

fn tapo_list_raw_presets(
    camera: &CameraEntry,
    client: &ControlClient,
) -> Result<Vec<TapoPreset>, TapoError> {
    if let Some(child_id) = tapo_child_id(camera) {
        let val = execute_tapo_subrequest(
            client,
            Some(child_id),
            probe_presets(),
            RequestIdempotency::IdempotentRead,
        )?;
        TapoPreset::list_from_json(&val)
    } else {
        client.presets()
    }
}

fn tapo_presets(camera: &CameraEntry) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    let (_, client) = tapo_client(camera)?;
    let presets = tapo_list_raw_presets(camera, &client)
        .map_err(|err| map_tapo_control_error(camera, &err))?;
    Ok(presets
        .into_iter()
        .enumerate()
        .map(|(idx, preset)| proto::PtzPreset {
            preset_id: preset_numeric_id(&preset.id, idx),
            name: preset.name,
        })
        .collect())
}

fn tapo_goto_preset(camera: &CameraEntry, preset: u32) -> anyhow::Result<()> {
    let (_, client) = tapo_client(camera).map_err(|err| anyhow::anyhow!(err.message))?;
    let target_id = tapo_list_raw_presets(camera, &client)
        .ok()
        .and_then(|list| {
            list.into_iter()
                .enumerate()
                .find(|(idx, item)| preset_numeric_id(&item.id, *idx) == preset)
                .map(|(_, item)| item.id)
        })
        .unwrap_or_else(|| preset.to_string());
    if let Some(child_id) = tapo_child_id(camera) {
        let sub = tapo_goto_preset_req(&target_id)?;
        execute_tapo_subrequest(
            &client,
            Some(child_id),
            sub,
            RequestIdempotency::NonIdempotentWrite,
        )?;
    } else {
        client.goto_preset(&target_id)?;
    }
    Ok(())
}

fn preset_numeric_id(raw: &str, index: usize) -> u32 {
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|id| *id > 0)
        .unwrap_or_else(|| u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX))
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct OnvifPtzClientKey {
    service_url: String,
    username: Option<String>,
    password: Option<String>,
}

fn onvif_ptz_client_cache()
-> &'static Mutex<HashMap<OnvifPtzClientKey, onvif::soap::client::Client>> {
    static CACHE: OnceLock<Mutex<HashMap<OnvifPtzClientKey, onvif::soap::client::Client>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn onvif_ptz_client(
    camera: &CameraEntry,
    info: &OnvifPtzInfo,
) -> anyhow::Result<onvif::soap::client::Client> {
    let url = validate_pinned_onvif_endpoint(&info.service_url, camera.configuration.ip)?;
    let creds = if is_tapo_camera_entry(camera) {
        let account = camera_account_credentials(&camera.configuration)?;
        Some(OnvifCredentials {
            username: account.username().to_owned(),
            password: account.password().to_owned(),
        })
    } else if !camera.configuration.username.is_empty() {
        Some(OnvifCredentials {
            username: camera.configuration.username.clone(),
            password: camera.configuration.password.clone(),
        })
    } else {
        None
    };
    let key = OnvifPtzClientKey {
        service_url: url.as_str().to_owned(),
        username: creds.as_ref().map(|c| c.username.clone()),
        password: creds.as_ref().map(|c| c.password.clone()),
    };
    let mut cache = onvif_ptz_client_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(client) = cache.get(&key) {
        return Ok(client.clone());
    }
    let client = ClientBuilder::new(&url)
        .credentials(creds)
        .auth_type(AuthType::Any)
        .reuse_digest_auth_headers(true)
        .timeout(ONVIF_PTZ_TIMEOUT)
        .follow_redirects(false)
        .build();
    // ponytail: bounded clear-on-full cache; swap to LRU if deployments exceed 64 PTZ endpoints.
    if cache.len() >= ONVIF_PTZ_CLIENT_CACHE_MAX {
        cache.clear();
    }
    cache.insert(key, client.clone());
    Ok(client)
}

fn round_onvif_axis(axis: f32) -> f64 {
    if axis == 0.0 {
        return 0.0;
    }
    let rounded = (f64::from(axis) * 100.0).round() / 100.0;
    if rounded == 0.0 {
        0.01 * f64::from(axis.signum())
    } else {
        rounded.clamp(-1.0, 1.0)
    }
}

fn normalize_onvif_velocity(is_tapo: bool, pan: f32, tilt: f32) -> (f64, f64) {
    // Tapo ONVIF firmware ignores tilt when pan is nonzero in the same ContinuousMove vector.
    let (pan, tilt) = if is_tapo && pan != 0.0 && tilt != 0.0 {
        if tilt.abs() > pan.abs() {
            (0.0, tilt)
        } else {
            (pan, 0.0)
        }
    } else {
        (pan, tilt)
    };
    (round_onvif_axis(pan), round_onvif_axis(tilt))
}

fn send_onvif_continuous_move(
    camera: &CameraEntry,
    info: &OnvifPtzInfo,
    pan: f32,
    tilt: f32,
    zoom: f32,
) -> anyhow::Result<()> {
    let client = onvif_ptz_client(camera, info)?;
    let (x, y) = normalize_onvif_velocity(is_tapo_camera_entry(camera), pan, tilt);
    let pan_tilt = (x != 0.0 || y != 0.0).then_some(onvif_xsd::Vector2D { x, y, space: None });
    let zoom_x = round_onvif_axis(zoom);
    let zoom_vec = (zoom_x != 0.0).then_some(onvif_xsd::Vector1D {
        x: zoom_x,
        space: None,
    });
    schema::ptz::continuous_move(
        &client,
        &schema::ptz::ContinuousMove {
            profile_token: onvif_xsd::ReferenceToken(info.profile_token.clone()),
            velocity: onvif_xsd::Ptzspeed {
                pan_tilt,
                zoom: zoom_vec,
            },
            timeout: None,
        },
    )
    .map_err(|err| anyhow::anyhow!("ONVIF ContinuousMove failed: {err:?}"))?;
    Ok(())
}

fn onvif_stop(camera: &CameraEntry, info: &OnvifPtzInfo) -> anyhow::Result<()> {
    let client = onvif_ptz_client(camera, info)?;
    schema::ptz::stop(
        &client,
        &schema::ptz::Stop {
            profile_token: onvif_xsd::ReferenceToken(info.profile_token.clone()),
            pan_tilt: Some(true),
            zoom: Some(true),
        },
    )
    .map_err(|err| anyhow::anyhow!("ONVIF Stop failed: {err:?}"))?;
    Ok(())
}

fn onvif_presets(
    camera: &CameraEntry,
    info: &OnvifPtzInfo,
) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    let result = (|| -> anyhow::Result<Vec<proto::PtzPreset>> {
        let client = onvif_ptz_client(camera, info)?;
        let resp = schema::ptz::get_presets(
            &client,
            &schema::ptz::GetPresets {
                profile_token: onvif_xsd::ReferenceToken(info.profile_token.clone()),
            },
        )
        .map_err(|err| anyhow::anyhow!("ONVIF GetPresets failed: {err:?}"))?;
        Ok(resp
            .preset
            .into_iter()
            .enumerate()
            .map(|(idx, preset)| {
                let raw_token = preset.token.map(|t| t.0).unwrap_or_default();
                let preset_id = preset_numeric_id(&raw_token, idx);
                let name = preset
                    .name
                    .map(|n| n.0)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if raw_token.is_empty() {
                            format!("Preset {preset_id}")
                        } else {
                            raw_token
                        }
                    });
                proto::PtzPreset { preset_id, name }
            })
            .collect())
    })();
    result.map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "ONVIF PTZ preset query failed",
        )
    })
}

fn onvif_goto_preset(camera: &CameraEntry, info: &OnvifPtzInfo, preset: u32) -> anyhow::Result<()> {
    let client = onvif_ptz_client(camera, info)?;
    let token = schema::ptz::get_presets(
        &client,
        &schema::ptz::GetPresets {
            profile_token: onvif_xsd::ReferenceToken(info.profile_token.clone()),
        },
    )
    .ok()
    .and_then(|resp| {
        resp.preset.into_iter().enumerate().find_map(|(idx, item)| {
            let tok = item.token.map(|t| t.0).unwrap_or_default();
            (!tok.is_empty() && preset_numeric_id(&tok, idx) == preset).then_some(tok)
        })
    })
    .unwrap_or_else(|| preset.to_string());
    schema::ptz::goto_preset(
        &client,
        &schema::ptz::GotoPreset {
            profile_token: onvif_xsd::ReferenceToken(info.profile_token.clone()),
            preset_token: onvif_xsd::ReferenceToken(token),
            speed: None,
        },
    )
    .map_err(|err| anyhow::anyhow!("ONVIF GotoPreset failed: {err:?}"))?;
    Ok(())
}

pub(super) fn hikvision_route(camera: &CameraEntry) -> Option<crate::isapi::Route> {
    if camera.info.is_reolink {
        return None;
    }
    let manufacturer = camera
        .info
        .manufacturer
        .as_deref()
        .or(camera.reported_manufacturer.as_deref());
    crate::isapi::Route::for_control(&camera.configuration, camera.info.ports.http, manufacturer)
        .or_else(|| {
            camera
                .runtime_camera
                .as_ref()
                .filter(|_| camera.configuration.manufacturer_override().is_none())
                .and_then(crate::isapi::Route::for_camera)
        })
}

pub(super) fn dahua_route(camera: &CameraEntry) -> Option<crate::dahua::Route> {
    if camera.info.is_reolink {
        return None;
    }
    crate::dahua::Route::for_control_with_model(
        &camera.configuration,
        camera.info.ports.http,
        camera.info.manufacturer.as_deref(),
        camera.info.model.as_deref(),
    )
    .or_else(|| {
        camera
            .runtime_camera
            .as_ref()
            .filter(|_| camera.configuration.manufacturer_override().is_none())
            .and_then(crate::dahua::Route::for_camera)
    })
}

pub(super) fn hikvision_client(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
) -> anyhow::Result<::isapi::blocking::Client> {
    Ok(::isapi::blocking::Client::new(
        &route.origin,
        ::isapi::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )?)
}

fn dahua_client(
    camera: &CameraEntry,
    route: &crate::dahua::Route,
) -> anyhow::Result<::dahua::blocking::Client> {
    Ok(::dahua::blocking::Client::new(
        &route.origin,
        ::dahua::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )?)
}

pub(super) const fn is_reolink_bcudp(camera: &CameraEntry) -> bool {
    camera.sleep_when_idle
        || (camera.info.is_reolink
            && matches!(
                camera.configuration.backend,
                crate::cameras::CameraBackend::ReoProto
            )
            && matches!(
                camera.configuration.transport,
                crate::cameras::CameraTransport::Udp
            ))
}

fn read_tapo_motion_config(
    camera: &CameraEntry,
    client: &ControlClient,
) -> Result<TapoMotionConfig, TapoError> {
    let val = execute_tapo_subrequest(
        client,
        tapo_child_id(camera),
        probe_motion_detection(None),
        RequestIdempotency::IdempotentRead,
    )?;
    TapoMotionConfig::from_json(&val, None)
}

fn motion_enable_state(camera: &CameraEntry) -> anyhow::Result<Option<bool>> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => Ok(Some(
            hikvision_client(camera, &route)?
                .query(&::isapi::management::Motion::query(route.channel)?)?
                .enabled(),
        )),
        Some(VendorControl::Dahua(route)) => Ok(dahua_client(camera, &route)?
            .motion_detect_config()?
            .channel(route.channel)
            .map(|channel| channel.enabled)),
        Some(VendorControl::Tapo) => {
            let (_, client) = tapo_client(camera).map_err(|err| anyhow::anyhow!(err.message))?;
            Ok(Some(read_tapo_motion_config(camera, &client)?.enabled))
        }
        Some(VendorControl::OnvifPtz(_)) => Ok(None),
        Some(VendorControl::Reolink) | None => {
            let control = camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("motion detection control is unavailable"))?;
            let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
            client.login(&control.username, &control.password)?;
            client.motion_enable_state(0)
        }
    }
}

fn motion_enabled(camera: &CameraEntry) -> anyhow::Result<bool> {
    motion_enable_state(camera)?
        .ok_or_else(|| anyhow::anyhow!("camera does not expose a boolean motion enable toggle"))
}

pub(super) fn status(camera: &CameraEntry, discovered_kinds: &[String]) -> MotionDetection {
    let mut base = if is_reolink_bcudp(camera) || !available(camera) {
        MotionDetection {
            supported: camera.info.capabilities.events,
            controllable: false,
            enabled: None,
            error: None,
            detections: Vec::new(),
        }
    } else {
        match motion_enable_state(camera) {
            Ok(Some(enabled)) => MotionDetection {
                supported: true,
                controllable: true,
                enabled: Some(enabled),
                error: None,
                detections: Vec::new(),
            },
            Ok(None) => MotionDetection {
                supported: camera.info.capabilities.events,
                controllable: false,
                enabled: None,
                error: None,
                detections: Vec::new(),
            },
            Err(error) => {
                tracing::debug!(
                    camera_id = %camera.info.id,
                    %error,
                    "camera motion detection status read failed",
                );
                MotionDetection {
                    supported: camera.info.capabilities.events,
                    controllable: false,
                    enabled: None,
                    error: Some("camera motion configuration could not be read".to_owned()),
                    detections: Vec::new(),
                }
            }
        }
    };
    base.detections = detections::build_detections(camera, &base, discovered_kinds);
    base
}

pub(super) fn set_motion(
    state: &ServerState,
    camera_id: &str,
    enabled: bool,
    detection_type: Option<&str>,
) -> Result<MotionDetection, ControlCommandError> {
    let camera = state.camera(camera_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    let target_kind = match detection_type.map(str::trim).filter(|s| !s.is_empty()) {
        None => "motion",
        Some(raw) => detections::normalize_detection_type(raw).ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("unsupported detection_type '{raw}'"),
            )
        })?,
    };
    let discovered = discovered_kinds_for_camera(state, &camera);
    if target_kind != "motion" {
        detections::set_specific_detection(&camera, target_kind, enabled)?;
        return Ok(status(&camera, &discovered));
    }
    let motion_unavailable = is_reolink_bcudp(&camera)
        || !available(&camera)
        || matches!(vendor_control(&camera), Some(VendorControl::OnvifPtz(_)));
    if motion_unavailable {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "motion detection control is unavailable for this camera",
        ));
    }
    update_motion(&camera, enabled).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera motion update failed; its outcome may be unknown",
        )
    })?;
    let actual = motion_enabled(&camera).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera motion verification failed",
        )
    })?;
    if actual != enabled {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            502,
            format!("camera motion state was {actual} after requesting {enabled}"),
        ));
    }
    let mut updated = status(&camera, &discovered);
    updated.supported = true;
    updated.controllable = true;
    updated.enabled = Some(actual);
    updated.error = None;
    if let Some(motion_row) = updated
        .detections
        .iter_mut()
        .find(|item| item.detection_type == "motion")
    {
        motion_row.supported = true;
        motion_row.controllable = true;
        motion_row.enabled = Some(actual);
        motion_row.error = None;
    }
    Ok(updated)
}

fn update_motion(camera: &CameraEntry, enabled: bool) -> anyhow::Result<()> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => {
            let mut client = hikvision_client(camera, &route)?;
            let mut motion = client.query(&::isapi::management::Motion::query(route.channel)?)?;
            motion.set_enabled(enabled)?;
            let result = client.command(&motion.update(route.channel)?)?;
            anyhow::ensure!(
                !result.reboot_required(),
                "camera accepted motion change but requires a reboot"
            );
            Ok(())
        }
        Some(VendorControl::Dahua(route)) => {
            dahua_client(camera, &route)?.set_motion_detect_enable(route.channel, enabled)?;
            Ok(())
        }
        Some(VendorControl::Tapo) => {
            let (_, client) = tapo_client(camera).map_err(|err| anyhow::anyhow!(err.message))?;
            let current = read_tapo_motion_config(camera, &client)?;
            if let Some(child_id) = tapo_child_id(camera) {
                let sub = set_motion_detection(&current, enabled, None);
                execute_tapo_subrequest(
                    &client,
                    Some(child_id),
                    sub,
                    RequestIdempotency::NonIdempotentWrite,
                )?;
            } else {
                client.set_motion_enabled(&current, enabled, None)?;
            }
            Ok(())
        }
        Some(VendorControl::OnvifPtz(_)) => {
            anyhow::bail!("motion detection control is unavailable for ONVIF PTZ")
        }
        Some(VendorControl::Reolink) | None => {
            let control = camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("motion detection control is unavailable"))?;
            let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
            client.login(&control.username, &control.password)?;
            client.set_alarm(0, enabled)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn reolink_udp_battery_motion_status_skips_http_without_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nbackend='reo-proto'\ntransport='udp'\nusername='admin'\npassword='secret'\nhttp_port={port}\n"
        ))
        .unwrap();
        let state = ServerState::empty();
        let mut camera = crate::server::camera_entry(&config, None);
        camera.info.capabilities.events = true;
        state.upsert_camera(camera.clone());

        let battery_status = status(&camera, &[]);
        assert!(battery_status.supported);
        assert!(!battery_status.controllable);
        assert_eq!(battery_status.enabled, None);
        assert_eq!(battery_status.error, None);

        camera.info.capabilities.events = false;
        let disabled_status = status(&camera, &[]);
        assert!(!disabled_status.supported);
        assert!(!disabled_status.controllable);

        let err = set_motion(&state, "127.0.0.1", false, None).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Unavailable);

        assert!(
            matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "UDP battery camera must not open HTTP connections during motion status or control"
        );
    }

    #[test]
    fn retina_udp_reolink_uses_http_cgi_instead_of_bcudp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nbackend='retina'\ntransport='udp'\nusername='admin'\npassword='secret'\nhttp_port={port}\n"
        ))
        .unwrap();
        let mut reolink_retina_udp = crate::server::camera_entry(&config, None);
        reolink_retina_udp.info.is_reolink = true;
        reolink_retina_udp.info.capabilities.events = true;
        reolink_retina_udp.control = Some(crate::server::CameraControl {
            ip: config.ip,
            username: config.username.clone(),
            password: config.password,
            http_port: Some(port),
        });
        assert!(!is_reolink_bcudp(&reolink_retina_udp));

        let tcp_config: CameraConfig = toml::from_str(
            "ip='192.0.2.2'\nbackend='retina'\ntransport='tcp'\nusername='admin'\npassword='secret'\n",
        )
        .unwrap();
        let mut sleep_idle = crate::server::camera_entry(&tcp_config, None);
        assert!(!is_reolink_bcudp(&sleep_idle));
        sleep_idle.sleep_when_idle = true;
        assert!(is_reolink_bcudp(&sleep_idle));

        let accept_thread = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if let Ok((stream, _)) = listener.accept() {
                    drop(stream);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        });

        let retina_status = status(&reolink_retina_udp, &[]);
        assert!(
            retina_status.error.is_some(),
            "Retina UDP Reolink camera must attempt HTTP CGI rather than short-circuiting as BCUDP"
        );
        assert!(
            accept_thread.join().unwrap(),
            "Retina UDP Reolink camera must open an HTTP CGI connection instead of skipping HTTP as BCUDP"
        );
    }

    #[test]
    fn tapo_movement_prefers_onvif_continuous_except_for_hub_children() {
        let onvif_info = crate::cameras::OnvifPtzInfo {
            service_url: "http://192.0.2.90:2020/onvif/ptz_service".to_owned(),
            profile_token: "profile_1".to_owned(),
            node_token: Some("node_1".to_owned()),
        };
        let make_tapo = |extra_toml: &str| {
            let cfg: CameraConfig = toml::from_str(&format!(
                "ip='192.0.2.90'\nmanufacturer='TP-Link'\nmodel='Tapo C225'\nusername='admin'\npassword='pw'\n[tapo]\ncloud_email='user@example.invalid'\ncloud_password='secret'\n{extra_toml}"
            ))
            .unwrap();
            let runtime = crate::cameras::Camera {
                config: cfg.clone(),
                device: Default::default(),
                reported_manufacturer: None,
                hostname: None,
                mac_address: None,
                ports: Default::default(),
                capabilities: crate::cameras::CameraCapabilities {
                    ptz: true,
                    ..Default::default()
                },
                event_service: None,
                profiles: Vec::new(),
                is_reolink: false,
                ptz: Some(crate::cameras::PtzInfo {
                    continuous_move: true,
                    onvif: Some(onvif_info.clone()),
                    ..Default::default()
                }),
                imaging: None,
            };
            crate::server::camera_entry(&cfg, Some(&runtime))
        };
        let req = proto::PtzContinuous {
            pan: 0.4,
            tilt: -0.2,
            zoom: 0.0,
        };
        let direct_cam = make_tapo("");
        assert!(matches!(
            movement(&direct_cam, &req).unwrap(),
            Movement::OnvifPtz { .. }
        ));
        let zoom_req = proto::PtzContinuous {
            pan: 0.0,
            tilt: 0.0,
            zoom: 0.5,
        };
        assert_eq!(
            movement(&direct_cam, &zoom_req).err().unwrap()._http_status,
            501
        );
        let child_cam = make_tapo("child_device_id='CHILD1'\n");
        assert!(matches!(
            movement(&child_cam, &req).unwrap(),
            Movement::Tapo { .. }
        ));
    }

    #[test]
    fn normalize_onvif_velocity_enforces_single_axis_for_tapo_and_rounds() {
        assert_eq!(normalize_onvif_velocity(true, 0.15, 0.92), (0.0, 0.92));
        assert_eq!(normalize_onvif_velocity(true, -0.85, 0.25), (-0.85, 0.0));
        assert_eq!(normalize_onvif_velocity(true, 0.5, 0.5), (0.5, 0.0));
        assert_eq!(normalize_onvif_velocity(false, 0.5, -0.75), (0.5, -0.75));
        assert_eq!(round_onvif_axis(0.0001), 0.01);
        assert_eq!(round_onvif_axis(-0.0001), -0.01);
        assert_eq!(round_onvif_axis(0.0), 0.0);
    }

    #[test]
    fn tapo_privacy_mask_toggles_lens_mask_and_skips_unconfigured_cameras() {
        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::ptz())
            .credentials("admin", "test")
            .start()
            .unwrap();
        let port = fake.legacy_address().port();
        let sha256 = fake.tls_cert().sha256_hex.clone();
        let cfg: CameraConfig = toml::from_str(&format!(
            concat!(
                "ip = '127.0.0.1'\n",
                "username = 'cam'\n",
                "password = 'secret'\n",
                "[tapo]\n",
                "protocol = 'legacy_https'\n",
                "control_port = {port}\n",
                "cloud_password = 'test'\n",
                "tls_mode = 'pinned_sha256'\n",
                "tls_sha256 = '{sha256}'\n",
            ),
            port = port,
            sha256 = sha256
        ))
        .unwrap();
        let entry = crate::server::camera_entry(&cfg, None);

        tapo_set_privacy_mask(&entry, true).unwrap();
        let (_, client) = tapo_client(&entry).unwrap();
        let on = execute_tapo_subrequest(
            &client,
            None,
            tapo::control::probe_lens_mask(),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap();
        assert_eq!(
            on.pointer("/lens_mask/lens_mask_info/enabled")
                .and_then(Value::as_str),
            Some("on")
        );

        tapo_set_privacy_mask(&entry, false).unwrap();
        let off = execute_tapo_subrequest(
            &client,
            None,
            tapo::control::probe_lens_mask(),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap();
        assert_eq!(
            off.pointer("/lens_mask/lens_mask_info/enabled")
                .and_then(Value::as_str),
            Some("off")
        );

        let plain_cfg: CameraConfig = toml::from_str(
            "ip = '127.0.0.1'\nusername = 'cam'\npassword = 'secret'\nonvif_port = 2020\n",
        )
        .unwrap();
        let plain_entry = crate::server::camera_entry(&plain_cfg, None);
        sync_tapo_privacy_mask(&plain_entry, true);
        assert!(
            !tapo_privacy_sync_slots()
                .lock()
                .unwrap()
                .contains_key(&plain_entry.info.id)
        );
    }
}
