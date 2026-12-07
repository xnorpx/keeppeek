//! Runtime workers for Tapo events, UDP doorbell alerts, talkback, media, and sdvod.
//!
//! Each subsystem reuses [`crate::cameras::tapo::TapoControlPool`] for serialized device
//! control and [`crate::cameras::tapo::camera_account_credentials`] for RTSP and port 8800
//! media authentication.

pub mod doorbell;
pub mod events;
pub mod media;
pub mod recordings;
pub mod talkback;

use crate::cameras::tapo::{TapoMediaBackend, camera_account_credentials, is_tapo_identity};
use crate::cameras::{Camera, CameraBackend};

/// Reports whether `camera` identifies as a TP-Link Tapo device.
#[must_use]
pub fn is_tapo_camera(camera: &Camera) -> bool {
    if camera.is_reolink || camera.config.backend == CameraBackend::ReoProto {
        return false;
    }
    let manufacturer = camera
        .config
        .manufacturer_override()
        .or(camera.device.manufacturer.as_deref())
        .or(camera.reported_manufacturer.as_deref());
    is_tapo_identity(
        manufacturer,
        camera.device.model.as_deref(),
        &[],
        Some(&camera.config),
    )
}

/// Reports whether `camera` configures or discovers at least one RTSP stream URI.
#[must_use]
pub fn has_any_rtsp_url(camera: &Camera) -> bool {
    camera.config.has_manual_rtsp_urls()
        || camera.profiles.iter().any(|profile| {
            profile
                .stream_uri
                .as_deref()
                .is_some_and(|uri| !uri.trim().is_empty())
        })
}

/// Reports whether KeepPeek should ingest live media for `camera` via TCP 8800.
///
/// TCP 8800 media ingest activates only when `tapo.media_backend` is `tapo-8800` or when
/// a Tapo camera has no RTSP URL. RTSP-capable Tapo cameras remain on Retina RTSP by default.
#[must_use]
pub fn uses_tapo_8800_media(camera: &Camera) -> bool {
    if !is_tapo_camera(camera) {
        return false;
    }
    let explicit_8800 = camera
        .config
        .tapo
        .as_ref()
        .is_some_and(|cfg| cfg.media_backend == Some(TapoMediaBackend::Tapo8800));
    explicit_8800 || !has_any_rtsp_url(camera)
}

pub(crate) fn media_credentials(
    camera_config: &crate::cameras::CameraConfig,
) -> anyhow::Result<::tapo::credentials::MediaCredentials> {
    let creds = camera_account_credentials(camera_config)?;
    let secret = ::tapo::credentials::MediaSecret::raw(creds.password())?;
    Ok(::tapo::credentials::MediaCredentials::new(
        creds.username(),
        secret,
    )?)
}

pub(crate) fn effective_media_port(camera: &Camera) -> u16 {
    camera.config.tapo.as_ref().map_or_else(
        || camera.ports.media.unwrap_or(8800),
        crate::cameras::tapo::TapoCameraConfig::effective_media_port,
    )
}

pub(crate) fn random_cnonce_hex() -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes: [u8; 16] = rand::random();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

pub(crate) fn execute_control_subrequest(
    client: &::tapo::blocking::ControlClient,
    child_device_id: Option<&str>,
    sub: ::tapo::legacy::BatchSubRequest,
    idempotency: ::tapo::blocking::RequestIdempotency,
) -> Result<serde_json::Value, ::tapo::error::Error> {
    if let Some(child_id) = child_device_id {
        let req = serde_json::json!({
            "method": sub.method,
            "params": sub.params.unwrap_or(serde_json::Value::Null),
        });
        let inner = client.execute_child(child_id, req, idempotency)?;
        let code = inner
            .get("error_code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if code != 0 {
            return Err(::tapo::error::Error::from_vendor_code(
                code,
                suspension_secs_from_value(&inner),
            ));
        }
        return Ok(inner.get("result").cloned().unwrap_or(inner));
    }
    let mut list = client.execute_batch(&[sub], idempotency)?;
    let item = list
        .pop()
        .flatten()
        .ok_or_else(|| ::tapo::error::Error::new(::tapo::error::ErrorKind::MalformedResponse))?;
    if item.error_code != 0 {
        return Err(::tapo::error::Error::from_vendor_code(
            item.error_code,
            None,
        ));
    }
    item.result
        .ok_or_else(|| ::tapo::error::Error::new(::tapo::error::ErrorKind::MalformedResponse))
}

fn suspension_secs_from_value(value: &serde_json::Value) -> Option<u64> {
    [
        "/result/data/sec_left",
        "/result/data/retry_after",
        "/data/sec_left",
        "/data/retry_after",
    ]
    .into_iter()
    .find_map(|ptr| value.pointer(ptr).and_then(serde_json::Value::as_u64))
    .filter(|&secs| secs > 0)
}

pub(crate) fn query_clock_calibration(
    client: &::tapo::blocking::ControlClient,
    child_id: Option<&str>,
    local_now_secs: i64,
) -> Result<::tapo::events::ClockCalibration, ::tapo::error::Error> {
    let resp = match execute_control_subrequest(
        client,
        child_id,
        ::tapo::control::probe_clock_status(),
        ::tapo::blocking::RequestIdempotency::IdempotentRead,
    ) {
        Ok(val) => val,
        Err(err) if err.is_unsupported() => {
            return Ok(::tapo::events::ClockCalibration {
                camera_now_secs: local_now_secs,
                local_now_secs,
                timezone_offset_secs: None,
            });
        }
        Err(err) => return Err(err),
    };
    let status = resp.pointer("/system/clock_status").unwrap_or(&resp);
    let camera_now_secs = status
        .get("seconds_from_1970")
        .and_then(::tapo::legacy::parse_i64_flexible)
        .unwrap_or(local_now_secs);
    let timezone_offset_secs = status
        .get("timezone_offset")
        .and_then(::tapo::legacy::parse_i64_flexible)
        .and_then(|secs| i32::try_from(secs).ok());
    Ok(::tapo::events::ClockCalibration {
        camera_now_secs,
        local_now_secs,
        timezone_offset_secs,
    })
}
