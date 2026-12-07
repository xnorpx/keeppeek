//! UNTESTED ON HARDWARE: Server handlers for Reolink doorbell and chime settings
//! control RPCs (`GetDoorbellSettings`, `SetDoorbellSettings`, `GetChimeSettings`,
//! `SetChimeSettings`). Verified only against fake-camera HTTP fixtures due to lack
//! of physical Reolink doorbell/chime hardware.

use super::super::{CameraEntry, ControlCommandError, ServerState, control_ok, logged_in_reolink};
use crate::api::proto;
use crate::cameras::reolink::{
    AUTO_REPLY_TIMEOUT_MAX_SECS, CHIME_EVENT_KIND_BYTES_MAX, CHIME_EVENT_RULES_MAX,
    CHIME_SILENT_MAX_SECS, CHIME_VOLUME_MAX, DOORBELL_VOLUME_MAX, ReolinkAutoReply,
    ReolinkChimeEventRule, ReolinkChimeSettings, ReolinkChimeUpdate, ReolinkDoorbellSettings,
    ReolinkHardwiredChimeType, parse_id_value,
};

pub(in crate::server) fn handle_get_doorbell_settings(
    state: &ServerState,
    request: &proto::GetDoorbellSettings,
) -> Result<control_ok::Result, ControlCommandError> {
    let camera = find_reolink_camera(state, &request.source_id)?;
    let control = camera_control(&camera)?;
    let mut client = login_client(control)?;
    let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
    let result = client.get_doorbell_settings(channel);
    let _ = client.logout();
    let settings = result.map_err(|error| unavailable("doorbell settings read failed", error))?;
    Ok(control_ok::Result::DoorbellSettingsResult(
        proto_doorbell_settings(request.source_id.clone(), settings),
    ))
}

pub(in crate::server) fn handle_set_doorbell_settings(
    state: &ServerState,
    request: &proto::SetDoorbellSettings,
) -> Result<control_ok::Result, ControlCommandError> {
    let update = validate_doorbell_update(request)?;
    let camera = find_reolink_camera(state, &request.source_id)?;
    ensure_talkback_idle(state, &request.source_id)?;
    let control = camera_control(&camera)?;
    let mut client = login_client(control)?;
    let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
    let result = client.set_doorbell_settings(channel, &update);
    let _ = client.logout();
    let settings = result.map_err(|error| unavailable("doorbell settings update failed", error))?;
    Ok(control_ok::Result::DoorbellSettingsResult(
        proto_doorbell_settings(request.source_id.clone(), settings),
    ))
}

pub(in crate::server) fn handle_get_chime_settings(
    state: &ServerState,
    request: &proto::GetChimeSettings,
) -> Result<control_ok::Result, ControlCommandError> {
    if let Some(chime_id) = request.chime_id.as_deref() {
        parse_id_value(chime_id).map_err(|error| invalid(error.to_string()))?;
    }
    let camera = find_reolink_camera(state, &request.source_id)?;
    let control = camera_control(&camera)?;
    let mut client = login_client(control)?;
    let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
    let result = client.get_chime_settings(channel, request.chime_id.as_deref());
    let _ = client.logout();
    let settings = result.map_err(|error| unavailable("chime settings read failed", error))?;
    Ok(control_ok::Result::ChimeSettingsResult(
        proto_chime_settings(request.source_id.clone(), settings),
    ))
}

pub(in crate::server) fn handle_set_chime_settings(
    state: &ServerState,
    request: &proto::SetChimeSettings,
) -> Result<control_ok::Result, ControlCommandError> {
    let rules = validate_chime_request(request)?;
    let hardwired = parse_hardwired_type(request.hardwired_chime_type)?;
    let camera = find_reolink_camera(state, &request.source_id)?;
    ensure_talkback_idle(state, &request.source_id)?;
    let control = camera_control(&camera)?;
    let mut client = login_client(control)?;
    let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
    let update = ReolinkChimeUpdate {
        chime_id: request.chime_id.as_deref(),
        volume: request.volume.map(|v| v as u8),
        led_enabled: request.led_enabled,
        silent_secs: request.silent_secs,
        event_rules: &rules,
        hardwired_chime_type: hardwired,
    };
    let result = client.set_chime_settings(channel, &update);
    let _ = client.logout();
    let settings = result.map_err(|error| unavailable("chime settings update failed", error))?;
    Ok(control_ok::Result::ChimeSettingsResult(
        proto_chime_settings(request.source_id.clone(), settings),
    ))
}

fn find_reolink_camera(
    state: &ServerState,
    source_id: &str,
) -> Result<CameraEntry, ControlCommandError> {
    let camera = state.camera(source_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    if super::is_reolink_bcudp(&camera) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "doorbell settings are unsupported for sleeping or BCUDP cameras",
        ));
    }
    Ok(camera)
}

fn camera_control(
    camera: &CameraEntry,
) -> Result<&super::super::CameraControl, ControlCommandError> {
    camera.control.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "doorbell settings are unsupported for this camera",
        )
    })
}

fn ensure_talkback_idle(state: &ServerState, source_id: &str) -> Result<(), ControlCommandError> {
    if state.webrtc.live().talkback_is_armed(source_id) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "cannot update doorbell settings while talkback is active on this camera",
        ));
    }
    Ok(())
}

fn login_client(
    control: &super::super::CameraControl,
) -> Result<super::ReolinkClient, ControlCommandError> {
    logged_in_reolink(control).map_err(|error| unavailable("camera control login failed", error))
}

fn unavailable(context: &str, error: anyhow::Error) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        502,
        format!("{context}: {error}"),
    )
}

fn invalid(message: impl Into<String>) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

fn validate_volume(name: &str, value: Option<u32>) -> Result<Option<u8>, ControlCommandError> {
    let Some(level) = value else {
        return Ok(None);
    };
    let max_volume = u32::from(DOORBELL_VOLUME_MAX);
    if level > max_volume {
        return Err(invalid(format!(
            "{name} must be between 0 and {max_volume}"
        )));
    }
    Ok(Some(level as u8))
}

fn validate_doorbell_update(
    request: &proto::SetDoorbellSettings,
) -> Result<ReolinkDoorbellSettings, ControlCommandError> {
    let auto_reply = request
        .auto_reply
        .as_ref()
        .map(|cfg| {
            if cfg.timeout_secs > AUTO_REPLY_TIMEOUT_MAX_SECS {
                return Err(invalid(format!(
                    "auto_reply.timeout_secs must be <= {AUTO_REPLY_TIMEOUT_MAX_SECS}"
                )));
            }
            parse_id_value(&cfg.file_id).map_err(|error| invalid(error.to_string()))?;
            Ok(ReolinkAutoReply {
                enabled: cfg.enabled,
                file_id: cfg.file_id.clone(),
                timeout_secs: cfg.timeout_secs,
            })
        })
        .transpose()?;
    let update = ReolinkDoorbellSettings {
        auto_reply,
        talk_and_reply_volume: validate_volume(
            "talk_and_reply_volume",
            request.talk_and_reply_volume,
        )?,
        visitor_volume: validate_volume("visitor_volume", request.visitor_volume)?,
        speaker_volume: validate_volume("speaker_volume", request.speaker_volume)?,
        button_sound_enabled: request.button_sound_enabled,
        indicator_led_enabled: request.indicator_led_enabled,
    };
    if update == ReolinkDoorbellSettings::default() {
        return Err(invalid("at least one doorbell setting must be specified"));
    }
    Ok(update)
}

fn validate_chime_request(
    request: &proto::SetChimeSettings,
) -> Result<Vec<ReolinkChimeEventRule>, ControlCommandError> {
    if let Some(chime_id) = request.chime_id.as_deref() {
        parse_id_value(chime_id).map_err(|error| invalid(error.to_string()))?;
    }
    let max_chime_volume = u32::from(CHIME_VOLUME_MAX);
    if request.volume.is_some_and(|v| v > max_chime_volume) {
        return Err(invalid(format!(
            "chime volume must be between 0 and {max_chime_volume}"
        )));
    }
    if request
        .silent_secs
        .is_some_and(|secs| secs > CHIME_SILENT_MAX_SECS)
    {
        return Err(invalid(format!(
            "chime silent_secs must be between 0 and {CHIME_SILENT_MAX_SECS}"
        )));
    }
    if request.event_rules.len() > CHIME_EVENT_RULES_MAX {
        return Err(invalid(format!(
            "chime event_rules must have at most {CHIME_EVENT_RULES_MAX} entries"
        )));
    }
    if request.volume.is_none()
        && request.led_enabled.is_none()
        && request.silent_secs.is_none()
        && request.event_rules.is_empty()
        && request.hardwired_chime_type.is_none()
    {
        return Err(invalid("at least one chime setting must be specified"));
    }
    request
        .event_rules
        .iter()
        .map(|rule| {
            let trimmed = rule.event_kind.trim();
            if trimmed.is_empty() || trimmed.len() > CHIME_EVENT_KIND_BYTES_MAX {
                return Err(invalid("invalid chime event_kind"));
            }
            Ok(ReolinkChimeEventRule {
                event_kind: trimmed.to_owned(),
                enabled: rule.enabled,
                music_id: rule.music_id,
            })
        })
        .collect()
}

fn parse_hardwired_type(
    raw: Option<i32>,
) -> Result<Option<ReolinkHardwiredChimeType>, ControlCommandError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let parsed = proto::HardwiredChimeType::try_from(value)
        .map_err(|_| invalid("invalid hardwired_chime_type"))?;
    let converted = match parsed {
        proto::HardwiredChimeType::Unspecified => {
            return Err(invalid("hardwired_chime_type cannot be unspecified"));
        }
        proto::HardwiredChimeType::None => ReolinkHardwiredChimeType::None,
        proto::HardwiredChimeType::Mechanical => ReolinkHardwiredChimeType::Mechanical,
        proto::HardwiredChimeType::DigitalNegative => ReolinkHardwiredChimeType::DigitalNegative,
        proto::HardwiredChimeType::DigitalPositive => ReolinkHardwiredChimeType::DigitalPositive,
    };
    Ok(Some(converted))
}

fn proto_doorbell_settings(
    source_id: String,
    settings: ReolinkDoorbellSettings,
) -> proto::DoorbellSettingsResult {
    proto::DoorbellSettingsResult {
        source_id,
        auto_reply: settings.auto_reply.map(|ar| proto::DoorbellAutoReply {
            enabled: ar.enabled,
            file_id: ar.file_id,
            timeout_secs: ar.timeout_secs,
        }),
        talk_and_reply_volume: settings.talk_and_reply_volume.map(u32::from),
        visitor_volume: settings.visitor_volume.map(u32::from),
        speaker_volume: settings.speaker_volume.map(u32::from),
        button_sound_enabled: settings.button_sound_enabled,
        indicator_led_enabled: settings.indicator_led_enabled,
    }
}

fn proto_chime_settings(
    source_id: String,
    settings: ReolinkChimeSettings,
) -> proto::ChimeSettingsResult {
    let hardwired = match settings.hardwired_chime_type {
        ReolinkHardwiredChimeType::Unknown => proto::HardwiredChimeType::Unspecified,
        ReolinkHardwiredChimeType::None => proto::HardwiredChimeType::None,
        ReolinkHardwiredChimeType::Mechanical => proto::HardwiredChimeType::Mechanical,
        ReolinkHardwiredChimeType::DigitalNegative => proto::HardwiredChimeType::DigitalNegative,
        ReolinkHardwiredChimeType::DigitalPositive => proto::HardwiredChimeType::DigitalPositive,
    } as i32;
    proto::ChimeSettingsResult {
        source_id,
        chime_id: settings.chime_id,
        display_name: settings.display_name,
        volume: settings.volume.map(u32::from),
        led_enabled: settings.led_enabled,
        silent_secs: settings.silent_secs,
        event_rules: settings
            .event_rules
            .into_iter()
            .map(|rule| proto::ChimeEventRule {
                event_kind: rule.event_kind,
                enabled: rule.enabled,
                music_id: rule.music_id,
            })
            .collect(),
        hardwired_chime_type: hardwired,
    }
}
