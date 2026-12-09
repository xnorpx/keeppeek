use serde_json::{Value, json};

use crate::profile::{BatchAnomaly, DeviceKind};
use crate::state::{RecordedMutation, State};

/// Result of dispatching a decrypted Tapo JSON control request.
pub enum DispatchOutcome {
    Json(Value),
    RawText(String),
}

pub fn dispatch_json(
    req: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<DispatchOutcome> {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if method == "multipleRequest" {
        return handle_multiple_request(req, state, child_id);
    }
    if method == "controlChild" && child_id.is_none() {
        return handle_control_child(req, state);
    }
    if let Some(reply) = state.endpoint_replies.get(method) {
        let body = String::from_utf8_lossy(
            reply
                .fragments
                .first()
                .map_or(&[][..], |(_, bytes)| bytes.as_slice()),
        )
        .into_owned();
        if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
            return Ok(DispatchOutcome::Json(parsed));
        }
        return Ok(DispatchOutcome::RawText(body));
    }

    if let Some((norm_method, norm_params)) = normalize_tapo_module_call(req, method) {
        return Ok(DispatchOutcome::Json(dispatch_single(
            &norm_method,
            &norm_params,
            state,
            child_id,
        )?));
    }
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    Ok(DispatchOutcome::Json(dispatch_single(
        method, &params, state, child_id,
    )?))
}

fn normalize_tapo_module_call(req: &Value, method: &str) -> Option<(String, Value)> {
    let obj = req.as_object()?;
    if method == "do" {
        if let Some(motor) = obj.get("motor").and_then(Value::as_object) {
            if let Some(mv) = motor.get("move") {
                return Some(("motor.move".to_owned(), mv.clone()));
            }
            if motor.contains_key("stop") {
                return Some(("motor.stop".to_owned(), Value::Null));
            }
            if motor.contains_key("cruise_stop") {
                return Some(("cruiseStop".to_owned(), Value::Null));
            }
        }
        if let Some(preset) = obj.get("preset").and_then(Value::as_object)
            && let Some(goto) = preset.get("goto_preset")
        {
            return Some(("goto_preset".to_owned(), goto.clone()));
        }
    }
    if method == "set" {
        if let Some(mask) = obj.get("lens_mask") {
            return Some(("setLensMaskConfig".to_owned(), mask.clone()));
        }
        if let Some(det) = obj.get("motion_detection") {
            return Some((
                "setDetectionConfig".to_owned(),
                json!({"motion_detection": det}),
            ));
        }
        if let Some(alarm) = obj.get("msg_alarm") {
            return Some(("setAlarmConfig".to_owned(), alarm.clone()));
        }
        if let Some(img) = obj.get("image") {
            return Some(("setNightVisionModeConfig".to_owned(), img.clone()));
        }
        if let Some(lamp) = obj.get("floodlight").or_else(|| obj.get("white_lamp")) {
            return Some(("setWhiteLampConfig".to_owned(), lamp.clone()));
        }
    }
    None
}

fn handle_multiple_request(
    req: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<DispatchOutcome> {
    let requests = req
        .get("params")
        .and_then(|p| p.get("requests"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let has_audio_cfg = requests.iter().any(|item| {
        item.get("method")
            .and_then(Value::as_str)
            .is_some_and(|m| m == "getAudioConfig")
    });
    if has_audio_cfg && state.batch_anomaly == BatchAnomaly::EncryptedHubMalformedAudioConfig {
        return Ok(DispatchOutcome::RawText(
            "{\"error_code\":0,\"result\":{\"responses\":[{\"method\":\"getAudioConfig\",\"result\":{\"broken\":".to_owned(),
        ));
    }

    let mut responses = Vec::with_capacity(requests.len());
    for sub in &requests {
        let sub_method = sub
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut resp = match dispatch_json(sub, state, child_id)? {
            DispatchOutcome::Json(val) => val,
            DispatchOutcome::RawText(raw) => return Ok(DispatchOutcome::RawText(raw)),
        };
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("method".to_owned(), Value::String(sub_method.to_owned()));
        }
        responses.push(resp);
    }

    apply_batch_anomaly(state.batch_anomaly, &mut responses);
    Ok(DispatchOutcome::Json(json!({
        "error_code": 0,
        "result": { "responses": responses }
    })))
}

fn apply_batch_anomaly(anomaly: BatchAnomaly, responses: &mut Vec<Value>) {
    match anomaly {
        BatchAnomaly::Normal | BatchAnomaly::EncryptedHubMalformedAudioConfig => {}
        BatchAnomaly::OutOfOrder => responses.reverse(),
        BatchAnomaly::MissingResponse => {
            responses.pop();
        }
        BatchAnomaly::DuplicateResponse => {
            if let Some(first) = responses.first().cloned() {
                responses.insert(0, first);
            }
        }
    }
}

fn handle_control_child(req: &Value, state: &mut State) -> anyhow::Result<DispatchOutcome> {
    let params = req.get("params").unwrap_or(&Value::Null);
    let child_ctrl = params.get("childControl");
    let container = child_ctrl.unwrap_or(params);
    let Some(device_id) = container.get("device_id").and_then(Value::as_str) else {
        return Ok(DispatchOutcome::Json(err_json(-40210, "missing device_id")));
    };
    if !state
        .profile
        .children
        .iter()
        .any(|c| c.device_id == device_id)
    {
        return Ok(DispatchOutcome::Json(err_json(
            -40211,
            "unknown child device_id",
        )));
    }
    let Some(request_data) = container
        .get("request_data")
        .or_else(|| container.get("requestData"))
    else {
        return Ok(DispatchOutcome::Json(err_json(
            -40210,
            "missing requestData",
        )));
    };
    let response_key = if child_ctrl.is_some() {
        "response_data"
    } else {
        "responseData"
    };
    match dispatch_json(request_data, state, Some(device_id))? {
        DispatchOutcome::Json(inner) => Ok(DispatchOutcome::Json(json!({
            "error_code": 0,
            "result": { response_key: inner }
        }))),
        DispatchOutcome::RawText(raw) => Ok(DispatchOutcome::RawText(raw)),
    }
}

fn dispatch_single(
    method: &str,
    params: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<Value> {
    if state.device.sleeping && method != "wakeUp" && method != "getDeviceInfo" {
        return Ok(err_json(-64301, "device is sleeping"));
    }
    match method {
        "getDeviceInfo" | "get_device_info" => Ok(handle_get_device_info(state, child_id)),
        "getAppComponentList" | "module_spec" => Ok(handle_module_spec(state)),
        "getChildDeviceList" => Ok(handle_get_child_list(state)),
        "getChildDeviceComponentList" => Ok(handle_get_child_components(state)),
        "getAllChnInfo" => Ok(handle_get_all_chn_info(state)),
        "getDualCamCapability" => Ok(handle_dual_cam_capability(state)),
        "getVideoQualities" | "getVideoCapability" => Ok(handle_video_info(method, state)),
        "getAudioSpec" | "getAudioConfig" => Ok(handle_audio_info(method, state)),
        "getMotorCapability" | "getPresetConfig" => Ok(handle_ptz_read(method, state)),
        "getLensMaskConfig"
        | "getNightVisionModeConfig"
        | "getWhiteLampConfig"
        | "getDetectionConfig"
        | "getMsgPushConfig" => Ok(handle_state_read(method, state, child_id)),
        "getSdCardStatus"
        | "getClockStatus"
        | "getUserID"
        | "searchDateWithVideo"
        | "searchVideoOfDay"
        | "searchDetectionList" => Ok(handle_storage_and_events(method, params, state, child_id)),
        "wakeUp" => {
            state.device.sleeping = false;
            Ok(ok_json(json!({"awake": true})))
        }
        _ => dispatch_mutation(method, params, state, child_id),
    }
}

fn dispatch_mutation(
    method: &str,
    params: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<Value> {
    match method {
        "motor.move" | "motor.stop" | "cruiseStop" | "goto_preset" => {
            handle_ptz_mutation(method, params, state, child_id)
        }
        "setDetectionConfig" => handle_set_detection(params, state, child_id),
        "setLensMaskConfig" => {
            let enabled = extract_enabled_flag(params).unwrap_or(true);
            set_privacy_state(state, child_id, enabled);
            record_mutation(state, child_id, method, params)?;
            Ok(ok_json(json!({})))
        }
        "setWhiteLampConfig" => {
            if let Some(enabled) = extract_enabled_flag(params) {
                state.device.spotlight_enabled = enabled;
            }
            if let Some(intensity) = extract_u8_field(params, "intensity") {
                state.device.spotlight_intensity = intensity;
            }
            record_mutation(state, child_id, method, params)?;
            Ok(ok_json(json!({})))
        }
        "setNightVisionModeConfig" => {
            if let Some(mode) = extract_str_field(params, "night_vision_mode")
                .or_else(|| extract_str_field(params, "mode"))
            {
                state.device.night_vision_mode = mode;
            }
            record_mutation(state, child_id, method, params)?;
            Ok(ok_json(json!({})))
        }
        "setAlarmConfig" | "startManualAlarm" | "stopManualAlarm" => {
            state.device.alarm_enabled = match method {
                "startManualAlarm" => true,
                "stopManualAlarm" => false,
                _ => extract_enabled_flag(params).unwrap_or(state.device.alarm_enabled),
            };
            record_mutation(state, child_id, method, params)?;
            Ok(ok_json(json!({})))
        }
        "setSpeakerVolume" | "setMicrophoneVolume" => {
            let vol = extract_u8_field(params, "volume").unwrap_or(80);
            if method == "setSpeakerVolume" {
                state.device.speaker_volume = vol;
            } else {
                state.device.mic_volume = vol;
            }
            record_mutation(state, child_id, method, params)?;
            Ok(ok_json(json!({})))
        }
        _ => Ok(err_json(-40106, "unsupported method")),
    }
}

fn handle_ptz_mutation(
    method: &str,
    params: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<Value> {
    if !state.profile.ptz {
        return Ok(err_json(-40106, "ptz unsupported"));
    }
    if method == "goto_preset" {
        let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
        if !state.profile.presets.iter().any(|p| p.id == id) {
            return Ok(err_json(-64303, "preset not found"));
        }
    }
    record_mutation(state, child_id, method, params)?;
    Ok(ok_json(json!({})))
}

fn handle_set_detection(
    params: &Value,
    state: &mut State,
    child_id: Option<&str>,
) -> anyhow::Result<Value> {
    let det = params
        .get("motion_detection")
        .and_then(|m| m.get("motion_det"))
        .unwrap_or(params);
    let enabled = det
        .get("enabled")
        .and_then(Value::as_str)
        .map_or(state.device.motion_enabled, |v| v == "on");
    let sensitivity = det.get("digital_sensitivity").and_then(Value::as_str);

    if let Some(cid) = child_id {
        let Some(sens) = sensitivity.filter(|s| !s.is_empty()) else {
            return Ok(err_json(-40210, "missing required digital_sensitivity"));
        };
        if let Some(child) = state
            .profile
            .children
            .iter_mut()
            .find(|c| c.device_id == cid)
        {
            child.motion_enabled = enabled;
            child.digital_sensitivity = sens.to_owned();
        }
    } else {
        state.device.motion_enabled = enabled;
        if let Some(sens) = sensitivity.filter(|s| !s.is_empty()) {
            state.device.digital_sensitivity = sens.to_owned();
        }
    }
    record_mutation(state, child_id, "setDetectionConfig", params)?;
    Ok(ok_json(json!({})))
}

fn handle_get_device_info(state: &State, child_id: Option<&str>) -> Value {
    if let Some(cid) = child_id
        && let Some(child) = state.profile.children.iter().find(|c| c.device_id == cid)
    {
        return ok_json(json!({
            "device_info": {
                "basic_info": {
                    "device_id": child.device_id,
                    "device_alias": child.alias,
                    "device_model": child.model,
                    "sw_version": child.firmware,
                    "category": child.category,
                    "battery_percent": child.battery_percent,
                }
            }
        }));
    }
    let p = &state.profile;
    ok_json(json!({
        "device_info": {
            "basic_info": {
                "device_type": "SMART.IPCAMERA",
                "device_model": p.model,
                "device_name": p.alias,
                "device_alias": p.alias,
                "hw_version": p.hardware_version,
                "sw_version": p.firmware,
                "device_id": p.device_id,
                "mac": p.mac,
                "battery_percent": p.battery_percent,
                "is_klap": matches!(p.kind, DeviceKind::KlapChime),
            }
        }
    }))
}

fn handle_module_spec(state: &State) -> Value {
    let mut components = vec![json!({"name": "deviceInfo", "version": 1})];
    if state.profile.ptz {
        components.push(json!({"name": "ptz", "version": 1}));
    }
    if state.profile.spotlight {
        components.push(json!({"name": "whiteLamp", "version": 1}));
    }
    if state.profile.kind == DeviceKind::H200Hub {
        components.push(json!({"name": "childDevice", "version": 1}));
    }
    ok_json(json!({
        "app_component_list": components
    }))
}

fn handle_get_child_list(state: &State) -> Value {
    let list: Vec<Value> = state
        .profile
        .children
        .iter()
        .map(|c| {
            json!({
                "device_id": c.device_id,
                "alias": c.alias,
                "model": c.model,
                "category": c.category,
                "fw_ver": c.firmware,
                "status": if c.sleeping { "sleep" } else { "online" },
                "battery_percent": c.battery_percent,
            })
        })
        .collect();
    ok_json(json!({
        "child_device_list": list,
        "sum": list.len(),
    }))
}

fn handle_get_child_components(state: &State) -> Value {
    let list: Vec<Value> = state
        .profile
        .children
        .iter()
        .map(|c| {
            json!({
                "device_id": c.device_id,
                "component_list": [
                    {"name": "motionDetection", "version": 1},
                    {"name": "lensMask", "version": 1},
                    {"name": "audio", "version": 1},
                ]
            })
        })
        .collect();
    ok_json(json!({ "child_component_list": list }))
}

fn handle_get_all_chn_info(state: &State) -> Value {
    let channels: Vec<Value> = if state.profile.kind == DeviceKind::DualLens {
        vec![
            json!({"channel": 0, "stream_path": "stream1", "sub_path": "stream2"}),
            json!({"channel": 1, "stream_path": "stream6", "sub_path": "stream7"}),
        ]
    } else {
        vec![json!({"channel": 0, "stream_path": "stream1", "sub_path": "stream2"})]
    };
    ok_json(json!({ "chn_info": channels }))
}

fn handle_dual_cam_capability(state: &State) -> Value {
    let supported = state.profile.kind == DeviceKind::DualLens;
    ok_json(json!({
        "dual_cam_capability": {
            "supported": supported,
            "lens_count": if supported { 2 } else { 1 },
        }
    }))
}

fn handle_video_info(method: &str, state: &State) -> Value {
    if state.profile.kind == DeviceKind::KlapChime {
        return err_json(-40106, "video unsupported on chime");
    }
    if method == "getVideoQualities" {
        ok_json(json!({
            "video": {
                "main": {"resolution": "2560x1440", "codec": "H264", "fps": 15},
                "minor": {"resolution": "640x360", "codec": "H264", "fps": 15}
            }
        }))
    } else {
        ok_json(json!({
            "video_capability": {
                "main": {"encode_types": ["H264", "H265"], "resolutions": ["2560x1440"]},
                "minor": {"encode_types": ["H264"], "resolutions": ["640x360"]}
            }
        }))
    }
}

fn handle_audio_info(method: &str, state: &State) -> Value {
    if method == "getAudioSpec" {
        ok_json(json!({
            "audio_spec": {
                "microphone": state.profile.microphone,
                "speaker": state.profile.speaker,
            }
        }))
    } else {
        ok_json(json!({
            "audio_config": {
                "speaker": {"volume": state.device.speaker_volume.to_string()},
                "microphone": {"volume": state.device.mic_volume.to_string()}
            }
        }))
    }
}

fn handle_ptz_read(method: &str, state: &State) -> Value {
    if !state.profile.ptz {
        return err_json(-40106, "ptz unsupported");
    }
    if method == "getMotorCapability" {
        ok_json(json!({
            "motor": {
                "capability": {
                    "pan": true,
                    "tilt": true,
                    "zoom": false,
                    "continuous": state.profile.continuous_ptz,
                    "step": true
                }
            }
        }))
    } else {
        let ids: Vec<&str> = state
            .profile
            .presets
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        let names: Vec<&str> = state
            .profile
            .presets
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        let pans: Vec<&str> = state
            .profile
            .presets
            .iter()
            .map(|p| p.position_pan.as_str())
            .collect();
        let tilts: Vec<&str> = state
            .profile
            .presets
            .iter()
            .map(|p| p.position_tilt.as_str())
            .collect();
        ok_json(json!({
            "preset": {
                "preset": {
                    "id": ids,
                    "name": names,
                    "position_pan": pans,
                    "position_tilt": tilts
                }
            }
        }))
    }
}

fn handle_state_read(method: &str, state: &State, child_id: Option<&str>) -> Value {
    let (motion_enabled, digital_sensitivity, privacy_enabled) = if let Some(cid) = child_id
        && let Some(c) = state.profile.children.iter().find(|c| c.device_id == cid)
    {
        (
            c.motion_enabled,
            c.digital_sensitivity.as_str(),
            c.privacy_enabled,
        )
    } else {
        (
            state.device.motion_enabled,
            state.device.digital_sensitivity.as_str(),
            state.device.privacy_enabled,
        )
    };
    match method {
        "getLensMaskConfig" => ok_json(json!({
            "lens_mask": {"lens_mask_info": {"enabled": on_off(privacy_enabled)}}
        })),
        "getNightVisionModeConfig" => ok_json(json!({
            "image": {"switch": {"night_vision_mode": state.device.night_vision_mode}}
        })),
        "getWhiteLampConfig" => ok_json(json!({
            "white_lamp": {
                "enabled": on_off(state.device.spotlight_enabled),
                "intensity": state.device.spotlight_intensity
            }
        })),
        "getDetectionConfig" => ok_json(json!({
            "motion_detection": {
                "motion_det": {
                    "enabled": on_off(motion_enabled),
                    "digital_sensitivity": digital_sensitivity
                }
            }
        })),
        "getMsgPushConfig" => ok_json(json!({
            "msg_alarm": {
                "chn1_msg_alarm_info": {
                    "enabled": on_off(state.device.alarm_enabled)
                }
            }
        })),
        _ => err_json(-40106, "unsupported"),
    }
}

fn handle_storage_and_events(
    method: &str,
    params: &Value,
    state: &State,
    child_id: Option<&str>,
) -> Value {
    match method {
        "getSdCardStatus" => ok_json(json!({
            "harddisk_manage": {
                "hd_info": [{"hd_info_1": {"status": "normal", "total_space": "64000MB", "free_space": "32000MB"}}]
            }
        })),
        "getClockStatus" => ok_json(json!({
            "system": {
                "clock_status": {
                    "seconds_from_1970": 1_700_000_120,
                    "local_time": "2023-11-14 14:15:20",
                    "timezone_offset": state.profile.timezone_offset_secs
                }
            }
        })),
        "getUserID" => ok_json(json!({ "user_id": state.media_slots.active_vod_user_id })),
        "searchDateWithVideo" => ok_json(json!({
            "playback": {"search_date_result": [{"date": "20231114"}]}
        })),
        "searchVideoOfDay" => {
            let list: Vec<Value> = state
                .profile
                .recordings
                .iter()
                .map(|r| {
                    json!({
                        "start_time": r.start_time,
                        "end_time": r.end_time,
                        "alarm_type": r.alarm_type
                    })
                })
                .collect();
            ok_json(json!({
                "playback": {
                    "search_video_results": list,
                    "timezone_offset": state.profile.timezone_offset_secs
                }
            }))
        }
        "searchDetectionList" => {
            let start = params
                .get("start_time")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let list: Vec<Value> = state
                .profile
                .detections
                .iter()
                .filter(|d| d.end_time >= start)
                .filter(|d| child_id.is_none() || d.device_id.as_deref() == child_id)
                .map(|d| {
                    json!({
                        "start_time": d.start_time,
                        "end_time": d.end_time,
                        "alarm_type": d.alarm_type,
                        "device_id": d.device_id
                    })
                })
                .collect();
            ok_json(json!({"playback": {"detection_list": list}}))
        }
        _ => err_json(-40106, "unsupported"),
    }
}

fn record_mutation(
    state: &mut State,
    child_id: Option<&str>,
    method: &str,
    params: &Value,
) -> anyhow::Result<()> {
    state.push_mutation(RecordedMutation {
        child_id: child_id.map(str::to_owned),
        method: method.to_owned(),
        params: params.clone(),
    })
}

fn set_privacy_state(state: &mut State, child_id: Option<&str>, enabled: bool) {
    if let Some(cid) = child_id
        && let Some(child) = state
            .profile
            .children
            .iter_mut()
            .find(|c| c.device_id == cid)
    {
        child.privacy_enabled = enabled;
    } else {
        state.device.privacy_enabled = enabled;
    }
}

fn extract_enabled_flag(params: &Value) -> Option<bool> {
    if let Some(v) = params.get("enabled").and_then(Value::as_str) {
        return Some(v == "on");
    }
    if let Some(obj) = params.as_object() {
        for v in obj.values() {
            if let Some(found) = extract_enabled_flag(v) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_u8_field(params: &Value, key: &str) -> Option<u8> {
    if let Some(val) = params.get(key) {
        if let Some(n) = val.as_u64() {
            return u8::try_from(n).ok();
        }
        if let Some(s) = val.as_str() {
            return s.parse::<u8>().ok();
        }
    }
    if let Some(obj) = params.as_object() {
        for v in obj.values() {
            if let Some(found) = extract_u8_field(v, key) {
                return Some(found);
            }
        }
    }
    None
}

fn extract_str_field(params: &Value, key: &str) -> Option<String> {
    if let Some(s) = params.get(key).and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    if let Some(obj) = params.as_object() {
        for v in obj.values() {
            if let Some(found) = extract_str_field(v, key) {
                return Some(found);
            }
        }
    }
    None
}

pub fn ok_json(result: Value) -> Value {
    json!({
        "error_code": 0,
        "result": result
    })
}

pub fn err_json(code: i64, msg: &str) -> Value {
    json!({
        "error_code": code,
        "msg": msg
    })
}

const fn on_off(val: bool) -> &'static str {
    if val { "on" } else { "off" }
}
