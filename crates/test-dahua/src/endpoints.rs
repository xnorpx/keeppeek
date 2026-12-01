use std::collections::BTreeMap;
use std::io::Cursor;

use crate::events::default_profile_script;
use crate::wire::CapturedRequest;
use crate::{COMMANDS_MAX, ConfigWrite, PtzCommand, Reply, State};

pub fn generate_snapshot_jpeg(width: u32, height: u32) -> anyhow::Result<Vec<u8>> {
    let mut jpeg = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height).write_to(&mut jpeg, image::ImageFormat::Jpeg)?;
    Ok(jpeg.into_inner())
}

pub fn find_override(
    overrides: &BTreeMap<String, Reply>,
    target: &str,
    path: &str,
) -> Option<Reply> {
    overrides
        .get(target)
        .or_else(|| overrides.get(path))
        .cloned()
}

pub fn route(request: &CapturedRequest, state: &mut State) -> anyhow::Result<Reply> {
    let (path, query) = split_target(request.target());
    if let Some(reply) = find_override(&state.endpoint_replies, request.target(), path) {
        return Ok(reply);
    }
    let params = parse_query(query);
    let action = param_value(&params, "action");
    match path {
        "/cgi-bin/magicBox.cgi" => Ok(handle_magic_box(action, state)),
        "/cgi-bin/configManager.cgi" => handle_config_manager(action, &params, state),
        "/cgi-bin/encode.cgi" => Ok(handle_encode(action, &params, state)),
        "/cgi-bin/devAudioOutput.cgi" => Ok(handle_audio_output(action, state)),
        "/cgi-bin/snapshot.cgi" => Ok(handle_snapshot(&params, state)),
        "/cgi-bin/ptz.cgi" => handle_ptz(action, &params, state),
        "/cgi-bin/eventManager.cgi" => handle_event_manager(action, state),
        "/cgi-bin/accessControl.cgi" => Ok(handle_access_control(action, state)),
        _ => Ok(Reply::http(404, "text/plain", "Error\r\nNot Found!\r\n")),
    }
}

pub fn split_target(target: &str) -> (&str, &str) {
    target.split_once('?').unwrap_or((target, ""))
}

pub fn parse_query(query: &str) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

pub fn param_value<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn bad_request() -> Reply {
    Reply::http(400, "text/plain", "Error\r\nBad Request!\r\n")
}

fn unsupported() -> Reply {
    Reply::http(400, "text/plain", "Error\r\nUnsupported!\r\n")
}

fn handle_magic_box(action: Option<&str>, state: &mut State) -> Reply {
    match action {
        Some("getSystemInfo") => Reply::http(200, "text/plain", state.profile.system_info_body()),
        Some("getSoftwareVersion") => {
            Reply::http(200, "text/plain", state.profile.software_version_body())
        }
        Some("getMachineName") => Reply::http(
            200,
            "text/plain",
            format!("name={}\r\n", state.profile.model()),
        ),
        Some("reboot") => {
            state.reboot_count = state.reboot_count.saturating_add(1);
            Reply::http(200, "text/plain", "OK\r\n")
        }
        _ => bad_request(),
    }
}

fn handle_config_manager(
    action: Option<&str>,
    params: &[(String, String)],
    state: &mut State,
) -> anyhow::Result<Reply> {
    match action {
        Some("getConfig") => Ok(get_config(params, state)),
        Some("setConfig") => set_config(params, state),
        _ => Ok(bad_request()),
    }
}

fn get_config(params: &[(String, String)], state: &State) -> Reply {
    let Some(name) = param_value(params, "name") else {
        return bad_request();
    };
    if !matches!(name, "Encode" | "MotionDetect" | "VideoColor" | "Network") {
        return bad_request();
    }
    let prefix = match param_value(params, "channel") {
        Some(raw) => match raw.parse::<u32>() {
            Ok(ch) if ch < state.profile.channels() => format!("table.{name}[{ch}]"),
            _ => return bad_request(),
        },
        None => {
            if name == "Network" {
                "table.Network.".to_owned()
            } else {
                format!("table.{name}[")
            }
        }
    };
    let mut body = String::new();
    for (key, value) in &state.configs {
        if key.starts_with(&prefix) {
            body.push_str(&format!("{key}={value}\r\n"));
        }
    }
    Reply::http(200, "text/plain", body)
}

fn set_config(params: &[(String, String)], state: &mut State) -> anyhow::Result<Reply> {
    let mut wrote = false;
    for (key, value) in params {
        if key == "action" || key == "channel" {
            continue;
        }
        wrote = true;
        anyhow::ensure!(
            state.config_writes.len() < COMMANDS_MAX,
            "fake config write history exhausted"
        );
        state.config_writes.push(ConfigWrite {
            key: key.clone(),
            value: value.clone(),
        });
        let stored_key = if key.starts_with("table.") {
            key.clone()
        } else {
            format!("table.{key}")
        };
        if state.configs.contains_key(&stored_key) || state.configs.len() < 4096 {
            state.configs.insert(stored_key, value.clone());
        }
    }
    Ok(if wrote {
        Reply::http(200, "text/plain", "OK\r\n")
    } else {
        bad_request()
    })
}

fn handle_encode(action: Option<&str>, params: &[(String, String)], state: &State) -> Reply {
    if action != Some("getConfigCaps") {
        return bad_request();
    }
    let ch = match param_value(params, "channel") {
        Some(raw) => match raw.parse::<u32>() {
            Ok(ch) if ch < state.profile.channels() => ch,
            _ => return bad_request(),
        },
        None => 0,
    };
    Reply::http(200, "text/plain", state.profile.encode_caps_body(ch))
}

fn handle_audio_output(action: Option<&str>, state: &State) -> Reply {
    if action != Some("getCollect") {
        return bad_request();
    }
    if state.profile.audio_output_supported() {
        Reply::http(
            200,
            "text/plain",
            "collect=1\r\ntable.AudioOutput[0].Support=true\r\ntable.AudioOutput[0].Compression=G.711A\r\ntable.AudioOutput[0].Frequency=8000\r\n",
        )
    } else {
        Reply::http(200, "text/plain", "collect=0\r\n")
    }
}

fn handle_snapshot(params: &[(String, String)], state: &State) -> Reply {
    let valid_channel = param_value(params, "channel").is_none_or(|raw| {
        raw.parse::<u32>()
            .is_ok_and(|ch| (1..=state.profile.channels()).contains(&ch))
    });
    if !valid_channel {
        return bad_request();
    }
    Reply::http(200, "image/jpeg", &state.snapshot_jpeg)
}

fn handle_ptz(
    action: Option<&str>,
    params: &[(String, String)],
    state: &mut State,
) -> anyhow::Result<Reply> {
    if !state.profile.ptz_supported() {
        return Ok(unsupported());
    }
    let channel = match param_value(params, "channel") {
        Some(raw) => match raw.parse::<u32>() {
            Ok(ch) if (1..=state.profile.channels()).contains(&ch) => ch,
            _ => return Ok(bad_request()),
        },
        None => 1,
    };
    match action {
        Some("getPresets") => {
            let mut body = String::new();
            for (idx, preset) in state.profile.presets().iter().enumerate() {
                body.push_str(&format!(
                    "presets[{idx}].Index={}\r\npresets[{idx}].Name={}\r\n",
                    preset.index, preset.name
                ));
            }
            Ok(Reply::http(200, "text/plain", body))
        }
        Some(act @ ("start" | "stop")) => record_ptz_command(act, channel, params, state),
        _ => Ok(bad_request()),
    }
}

fn record_ptz_command(
    action: &str,
    channel: u32,
    params: &[(String, String)],
    state: &mut State,
) -> anyhow::Result<Reply> {
    let Some(code) = param_value(params, "code") else {
        return Ok(bad_request());
    };
    let Ok(arg1) = parse_optional_i32(params, "arg1") else {
        return Ok(bad_request());
    };
    let Ok(arg2) = parse_optional_i32(params, "arg2") else {
        return Ok(bad_request());
    };
    let Ok(arg3) = parse_optional_i32(params, "arg3") else {
        return Ok(bad_request());
    };
    anyhow::ensure!(
        state.ptz_commands.len() < COMMANDS_MAX,
        "fake PTZ command history exhausted"
    );
    state.ptz_commands.push(PtzCommand {
        action: action.to_owned(),
        channel,
        code: code.to_owned(),
        arg1,
        arg2,
        arg3,
    });
    Ok(Reply::http(200, "text/plain", "OK\r\n"))
}

fn parse_optional_i32(params: &[(String, String)], name: &str) -> Result<i32, ()> {
    param_value(params, name).map_or(Ok(0), |raw| raw.parse::<i32>().map_err(|_| ()))
}

fn handle_event_manager(action: Option<&str>, state: &mut State) -> anyhow::Result<Reply> {
    if action != Some("attach") {
        return Ok(bad_request());
    }
    let script = state
        .event_scripts
        .pop_front()
        .unwrap_or_else(|| default_profile_script(&state.profile));
    script.to_reply()
}

fn handle_access_control(action: Option<&str>, state: &mut State) -> Reply {
    if !state.profile.vto_supported() {
        return unsupported();
    }
    if action != Some("openDoor") {
        return bad_request();
    }
    state.door_open_count = state.door_open_count.saturating_add(1);
    Reply::http(200, "text/plain", "OK\r\n")
}
