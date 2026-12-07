use crate::media::{Codec, VideoSource};
use rouille::{Request, Response, Server};
use serde_json::{Value, json};
use std::{
    io::Read,
    net::SocketAddr,
    sync::{Arc, Mutex, mpsc::Sender},
    thread::JoinHandle,
};

pub struct ReolinkHttpServer {
    address: SocketAddr,
    stop: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl ReolinkHttpServer {
    pub fn start(
        address: SocketAddr,
        username: String,
        password: String,
        main: VideoSource,
        sub: VideoSource,
        onvif_port: u16,
        channel_count: u8,
    ) -> anyhow::Result<Self> {
        let state = ReolinkHttpState {
            username,
            password,
            motion_enabled: Arc::new(Mutex::new(true)),
            doorbell: Arc::new(Mutex::new(FakeDoorbellState::default())),
            main,
            sub,
            onvif_port,
            channel_count: channel_count.max(1),
            http_port: Arc::new(Mutex::new(0)),
        };
        let handler_state = state.clone();
        let server = Server::new(address, move |request| {
            handle_request(request, &handler_state)
        })
        .map_err(|error| anyhow::anyhow!("unable to bind fake Reolink HTTP API: {error}"))?;
        let address = server.server_addr();
        *state
            .http_port
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = address.port();
        let (worker, stop) = server.stoppable();
        Ok(Self {
            address,
            stop,
            worker: Some(worker),
        })
    }

    pub const fn address(&self) -> SocketAddr {
        self.address
    }
}

#[derive(Clone)]
struct ReolinkHttpState {
    username: String,
    password: String,
    motion_enabled: Arc<Mutex<bool>>,
    doorbell: Arc<Mutex<FakeDoorbellState>>,
    main: VideoSource,
    sub: VideoSource,
    onvif_port: u16,
    channel_count: u8,
    http_port: Arc<Mutex<u16>>,
}

struct FakeDoorbellState {
    visitor_alarm_state: u8,
    visitor_volume: u8,
    talk_and_reply_volume: u8,
    speaker_volume: u8,
    visitor_loudspeaker: u8,
    auto_reply_enable: u8,
    auto_reply_file_id: Value,
    auto_reply_timeout: u32,
    power_led_on: bool,
    chime_volume: u8,
    chime_led: u8,
    chime_silent_secs: u32,
    hardwired_chime_type: String,
    chime_event_rules: Vec<(String, u8, i32)>,
}

impl Default for FakeDoorbellState {
    fn default() -> Self {
        Self {
            visitor_alarm_state: 0,
            visitor_volume: 80,
            talk_and_reply_volume: 70,
            speaker_volume: 75,
            visitor_loudspeaker: 1,
            auto_reply_enable: 0,
            auto_reply_file_id: json!(1),
            auto_reply_timeout: 10,
            power_led_on: true,
            chime_volume: 3,
            chime_led: 1,
            chime_silent_secs: 0,
            hardwired_chime_type: "none".to_owned(),
            chime_event_rules: vec![("visitor".to_owned(), 1, 0)],
        }
    }
}

impl Drop for ReolinkHttpServer {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn handle_request(request: &Request, state: &ReolinkHttpState) -> Response {
    if request.method() == "GET" && request.url() == "/" {
        return Response::html(
            "<!doctype html><html><head><title>Fake Reolink Camera</title></head><body><h1>Fake Reolink Camera</h1><p>Fake camera built-in UI</p></body></html>",
        );
    }
    let command = request.get_param("cmd").unwrap_or_default();
    let payload = request.data().map_or(Value::Null, |mut body| {
        let mut text = String::new();
        let _ = body.read_to_string(&mut text);
        serde_json::from_str(&text).unwrap_or(Value::Null)
    });
    let value = match command.as_str() {
        "Login" if credentials_match(&payload, &state.username, &state.password) => json!({
            "Token": { "name": "fake-reolink-token" }
        }),
        "Login" => return error_response(&command, "invalid credentials"),
        "GetDevInfo" => json!({
            "DevInfo": {
                "model": "RLC-Test",
                "firmVer": "fake-reo-1.0",
                "serial": "FAKE-REO-0001",
                "hardVer": "fake-reo-hardware"
            }
        }),
        "GetP2p" => json!({ "P2p": { "uid": "TESTCAMERA0001" } }),
        "GetNetPort" => json!({
            "NetPort": {
                "httpPort": *state.http_port.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                "onvifPort": state.onvif_port
            }
        }),
        "GetLocalLink" => json!({ "LocalLink": { "mac": "02:00:00:00:00:42" } }),
        "GetEnc" => json!({
            "Enc": {
                "channel": requested_channel(&payload),
                "audio": 1,
                "mainStream": stream_config(&state.main, 8192),
                "subStream": stream_config(&state.sub, 1024)
            }
        }),
        "GetOsd" => json!({ "Osd": { "osdChannel": { "name": "Fake Reo-Proto" } } }),
        "GetImage" => json!({
            "Image": { "bright": 128, "contrast": 128, "saturation": 128, "sharpen": 128 }
        }),
        "GetIrLights" => json!({ "IrLights": { "state": "Auto" } }),
        "GetPtzPreset" => json!({ "PtzPreset": [] }),
        "GetAbility" => json!({
            "Ability": {
                "ptz": { "permit": 1 },
                "alarm": { "permit": 1 },
                "record": { "permit": 1 },
                "abilityChn": ability_channels(state.channel_count)
            }
        }),
        "GetMdState" => json!({
            "state": 0
        }),
        "GetAlarm" => json!({
            "Alarm": {
                "channel": requested_channel(&payload), "type": "md",
                "enable": u8::from(*state.motion_enabled.lock().unwrap_or_else(|poisoned| poisoned.into_inner())),
                "sens": [{ "id": 0, "sensitivity": 37 }],
                "scope": { "area": "retained" }
            }
        }),
        "SetAlarm" => match requested_motion_state(&payload) {
            Some(enabled) => {
                *state
                    .motion_enabled
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = enabled;
                json!({})
            }
            None => return error_response(&command, "missing motion enable value"),
        },
        "Logout" => json!({}),
        other => match handle_doorbell_command(other, &payload, state) {
            Some(Ok(value)) => value,
            Some(Err(detail)) => return error_response(&command, detail),
            None => return error_response(&command, "unsupported fake Reolink command"),
        },
    };
    Response::json(&json!([{ "cmd": command, "code": 0, "value": value }]))
}

fn stream_config(source: &VideoSource, bitrate: u32) -> Value {
    json!({
        "bitRate": bitrate,
        "frameRate": source.fps,
        "gop": u32::from(source.fps) * 2,
        "height": source.height,
        "width": source.width,
        "profile": matches!(source.codec, Codec::H264).then_some("High"),
        "vType": match source.codec {
            Codec::H264 => "h264",
            Codec::H265 => "h265"
        }
    })
}

fn credentials_match(payload: &Value, username: &str, password: &str) -> bool {
    let Some(user) = payload
        .as_array()
        .and_then(|requests| requests.first())
        .and_then(|request| request.get("param"))
        .and_then(|param| param.get("User"))
    else {
        return false;
    };
    user.get("userName").and_then(Value::as_str) == Some(username)
        && user.get("password").and_then(Value::as_str) == Some(password)
}

fn requested_motion_state(payload: &Value) -> Option<bool> {
    payload
        .as_array()
        .and_then(|requests| requests.first())
        .and_then(|request| request.get("param"))
        .and_then(|param| param.get("Alarm"))
        .and_then(|alarm| alarm.get("enable"))
        .and_then(Value::as_u64)
        .map(|enabled| enabled != 0)
}

fn requested_channel(payload: &Value) -> u64 {
    payload
        .as_array()
        .and_then(|requests| requests.first())
        .and_then(|request| request.get("param"))
        .and_then(|param| param.get("channel"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

fn ability_channels(channel_count: u8) -> Vec<Value> {
    (0..channel_count.max(1))
        .map(|_| {
            json!({
                "ptz": { "permit": 1 },
                "audioCfg": { "permit": 1 },
                "alarm": { "permit": 1 },
                "recCfg": { "permit": 1 },
                "ai": { "permit": 1 },
                "image": { "permit": 1 },
                "talkCfg": { "permit": 1 }
            })
        })
        .collect()
}

fn error_response(command: &str, detail: &str) -> Response {
    Response::json(&json!([{
        "cmd": command,
        "code": 1,
        "error": { "detail": detail, "rspCode": 1 }
    }]))
}

fn first_param(payload: &Value) -> Option<&Value> {
    payload
        .as_array()
        .and_then(|requests| requests.first())
        .and_then(|request| request.get("param"))
}

fn update_doorbell_audio(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let audio = first_param(payload)
        .and_then(|p| p.get("AudioCfg"))
        .ok_or("missing AudioCfg param")?;
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(v) = audio.get("volume").and_then(Value::as_u64) {
        db.speaker_volume = u8::try_from(v).map_err(|_| "invalid volume")?.min(100);
    }
    if let Some(v) = audio.get("visitorVolume").and_then(Value::as_u64) {
        db.visitor_volume = u8::try_from(v)
            .map_err(|_| "invalid visitorVolume")?
            .min(100);
    }
    if let Some(v) = audio.get("talkAndReplyVolume").and_then(Value::as_u64) {
        db.talk_and_reply_volume = u8::try_from(v)
            .map_err(|_| "invalid talkAndReplyVolume")?
            .min(100);
    }
    if let Some(v) = audio.get("visitorLoudspeaker").and_then(Value::as_u64) {
        db.visitor_loudspeaker = u8::from(v != 0);
    }
    Ok(())
}

fn update_auto_reply(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let ar = first_param(payload)
        .and_then(|p| p.get("AutoReply"))
        .ok_or("missing AutoReply param")?;
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(v) = ar.get("enable").and_then(Value::as_u64) {
        db.auto_reply_enable = u8::from(v != 0);
    }
    if let Some(file_id) = ar.get("fileId").filter(|v| !v.is_null()) {
        db.auto_reply_file_id = file_id.clone();
    }
    if let Some(v) = ar.get("timeout").and_then(Value::as_u64) {
        db.auto_reply_timeout = u32::try_from(v).map_err(|_| "invalid timeout")?;
    }
    Ok(())
}

fn update_power_led(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let state = first_param(payload)
        .and_then(|p| p.get("PowerLed"))
        .and_then(|p| p.get("state"))
        .and_then(Value::as_str)
        .ok_or("missing PowerLed.state")?;
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db.power_led_on = state.eq_ignore_ascii_case("on");
    Ok(())
}

fn handle_ding_dong_opt(payload: &Value, doorbell: &Arc<Mutex<FakeDoorbellState>>) -> Value {
    let Some(param) = first_param(payload) else {
        return json!({});
    };
    let option = param.get("option").and_then(Value::as_u64).unwrap_or(0);
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if option == 1 {
        return json!({
            "DingDongOpt": {
                "name": "Fake Chime",
                "volLevel": db.chime_volume,
                "ledState": db.chime_led
            }
        });
    }
    if option == 2 {
        if let Some(v) = param.get("volLevel").and_then(Value::as_u64) {
            db.chime_volume = (v as u8).min(4);
        }
        if let Some(v) = param.get("ledState").and_then(Value::as_u64) {
            db.chime_led = u8::from(v != 0);
        }
    }
    json!({})
}

fn update_ding_dong_cfg(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let rules = first_param(payload)
        .and_then(|p| p.get("typeList"))
        .and_then(Value::as_array)
        .ok_or("missing typeList")?;
    let mut parsed = Vec::with_capacity(rules.len().min(16));
    for rule in rules.iter().take(16) {
        let kind = rule
            .get("type")
            .and_then(Value::as_str)
            .ok_or("missing rule type")?
            .to_owned();
        let valid = u8::from(rule.get("valid").and_then(Value::as_u64).unwrap_or(0) != 0);
        let music_id = rule
            .get("musicId")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(0);
        parsed.push((kind, valid, music_id));
    }
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db.chime_event_rules = parsed;
    Ok(())
}

fn update_ding_dong_silent(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let secs = first_param(payload)
        .and_then(|p| p.get("time"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or("missing silent time")?;
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db.chime_silent_secs = secs.min(43_200);
    Ok(())
}

fn update_ding_dong_ctrl(
    payload: &Value,
    doorbell: &Arc<Mutex<FakeDoorbellState>>,
) -> Result<(), &'static str> {
    let kind = first_param(payload)
        .and_then(|p| p.get("DingDongCtrl"))
        .and_then(|p| p.get("type"))
        .and_then(Value::as_str)
        .ok_or("missing DingDongCtrl.type")?;
    let mut db = doorbell
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    db.hardwired_chime_type = kind.to_owned();
    Ok(())
}

fn handle_doorbell_command(
    command: &str,
    payload: &Value,
    state: &ReolinkHttpState,
) -> Option<Result<Value, &'static str>> {
    match command {
        "GetAudioCfg" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(json!({
                "AudioCfg": {
                    "audioType": "aac",
                    "sampleRate": 16000,
                    "bitRate": 64,
                    "channel": requested_channel(payload),
                    "volume": db.speaker_volume,
                    "visitorVolume": db.visitor_volume,
                    "talkAndReplyVolume": db.talk_and_reply_volume,
                    "visitorLoudspeaker": db.visitor_loudspeaker
                }
            })))
        }
        "SetAudioCfg" => Some(update_doorbell_audio(payload, &state.doorbell).map(|()| json!({}))),
        "GetEvents" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(json!({
                "Events": {
                    "visitor": {
                        "support": 1,
                        "alarm_state": db.visitor_alarm_state,
                        "channel": requested_channel(payload)
                    }
                }
            })))
        }
        "GetAudioFileList" => Some(Ok(json!({
            "AudioFileList": {
                "supportAudioPlay": 1,
                "audioFile": [{ "id": 1, "name": "Hello" }]
            }
        }))),
        "GetAutoReply" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(json!({
                "AutoReply": {
                    "enable": db.auto_reply_enable,
                    "fileId": db.auto_reply_file_id,
                    "timeout": db.auto_reply_timeout
                }
            })))
        }
        "SetAutoReply" => Some(update_auto_reply(payload, &state.doorbell).map(|()| json!({}))),
        "GetPowerLed" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(json!({
                "PowerLed": { "state": if db.power_led_on { "On" } else { "Off" } }
            })))
        }
        "SetPowerLed" => Some(update_power_led(payload, &state.doorbell).map(|()| json!({}))),
        "GetDingDongList" => Some(Ok(json!({
            "DingDongList": {
                "dingDong": [{ "id": "fake-chime-1", "name": "Fake Chime", "online": 1 }]
            }
        }))),
        "GetDingDongCfg" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let type_list: Vec<Value> = db
                .chime_event_rules
                .iter()
                .map(|(kind, valid, music_id)| {
                    json!({ "type": kind, "valid": valid, "musicId": music_id })
                })
                .collect();
            Some(Ok(json!({
                "DingDongCfg": {
                    "id": "fake-chime-1",
                    "volume": db.chime_volume,
                    "led": db.chime_led,
                    "silent": db.chime_silent_secs,
                    "typeList": type_list
                }
            })))
        }
        "SetDingDongCfg" => {
            Some(update_ding_dong_cfg(payload, &state.doorbell).map(|()| json!({})))
        }
        "GetDingDongSilent" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(
                json!({ "DingDongSilent": { "time": db.chime_silent_secs } }),
            ))
        }
        "SetDingDongSilent" => {
            Some(update_ding_dong_silent(payload, &state.doorbell).map(|()| json!({})))
        }
        "GetDingDongCtrl" => {
            let db = state
                .doorbell
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            Some(Ok(
                json!({ "DingDongCtrl": { "type": db.hardwired_chime_type } }),
            ))
        }
        "SetDingDongCtrl" => {
            Some(update_ding_dong_ctrl(payload, &state.doorbell).map(|()| json!({})))
        }
        "QuickReplyPlay" => Some(Ok(json!({}))),
        "DingDongOpt" => Some(Ok(handle_ding_dong_opt(payload, &state.doorbell))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{ReolinkHttpServer, requested_channel};
    use crate::media::{Codec, VideoSource};
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};

    fn http_post(port: u16, cmd: &str, body: Value) -> Value {
        let payload = serde_json::to_string(&body).unwrap();
        let req = format!(
            "POST /cgi-bin/api.cgi?cmd={cmd} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        let mut stream =
            TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).unwrap();
        stream.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (_, json_body) = raw.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<Value>(json_body).unwrap()
    }

    #[test]
    fn requested_channel_preserves_nonzero_channel_identity() {
        assert_eq!(
            requested_channel(&json!([{
                "param": { "channel": 3 }
            }])),
            3
        );
        assert_eq!(requested_channel(&json!([])), 0);
    }

    #[test]
    fn ability_fixture_has_one_entry_per_logical_channel() {
        assert_eq!(super::ability_channels(3).len(), 3);
        assert_eq!(super::ability_channels(0).len(), 1);
    }

    #[test]
    fn doorbell_and_chime_http_fixtures_round_trip() {
        let server = ReolinkHttpServer::start(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            "admin".to_owned(),
            "secret".to_owned(),
            VideoSource {
                codec: Codec::H264,
                width: 1920,
                height: 1080,
                fps: 15,
                frame_interval: std::time::Duration::from_millis(66),
                frames: Vec::new(),
            },
            VideoSource {
                codec: Codec::H264,
                width: 640,
                height: 360,
                fps: 15,
                frame_interval: std::time::Duration::from_millis(66),
                frames: Vec::new(),
            },
            0,
            1,
        )
        .unwrap();
        let port = server.address().port();

        let events = http_post(port, "GetEvents", json!([{ "param": { "channel": 0 } }]));
        assert_eq!(events[0]["value"]["Events"]["visitor"]["support"], 1);

        let set_ar = http_post(
            port,
            "SetAutoReply",
            json!([{ "param": { "AutoReply": { "enable": 1, "fileId": "clip-2", "timeout": 25 } } }]),
        );
        assert_eq!(set_ar[0]["code"], 0);
        let get_ar = http_post(port, "GetAutoReply", json!([{ "param": {} }]));
        assert_eq!(get_ar[0]["value"]["AutoReply"]["fileId"], "clip-2");

        let set_audio = http_post(
            port,
            "SetAudioCfg",
            json!([{ "param": { "AudioCfg": { "visitorVolume": 60, "visitorLoudspeaker": 0 } } }]),
        );
        assert_eq!(set_audio[0]["code"], 0);
        let get_audio = http_post(port, "GetAudioCfg", json!([{ "param": { "channel": 0 } }]));
        assert_eq!(get_audio[0]["value"]["AudioCfg"]["visitorVolume"], 60);

        let set_led = http_post(
            port,
            "SetPowerLed",
            json!([{ "param": { "PowerLed": { "state": "Off" } } }]),
        );
        assert_eq!(set_led[0]["code"], 0);
        assert_eq!(
            http_post(port, "GetPowerLed", json!([{ "param": {} }]))[0]["value"]["PowerLed"]["state"],
            "Off"
        );

        let chimes = http_post(port, "GetDingDongList", json!([{ "param": {} }]));
        assert_eq!(
            chimes[0]["value"]["DingDongList"]["dingDong"][0]["id"],
            "fake-chime-1"
        );
        let _ = http_post(
            port,
            "DingDongOpt",
            json!([{ "param": { "option": 2, "volLevel": 4, "ledState": 0 } }]),
        );
        let opt = http_post(port, "DingDongOpt", json!([{ "param": { "option": 1 } }]));
        assert_eq!(opt[0]["value"]["DingDongOpt"]["volLevel"], 4);

        let _ = http_post(
            port,
            "SetDingDongSilent",
            json!([{ "param": { "time": 120 } }]),
        );
        assert_eq!(
            http_post(port, "GetDingDongSilent", json!([{ "param": {} }]))[0]["value"]["DingDongSilent"]
                ["time"],
            120
        );

        let _ = http_post(
            port,
            "SetDingDongCfg",
            json!([{ "param": { "typeList": [{ "type": "visitor", "valid": 1, "musicId": 3 }] } }]),
        );
        assert_eq!(
            http_post(port, "GetDingDongCfg", json!([{ "param": {} }]))[0]["value"]["DingDongCfg"]
                ["typeList"][0]["musicId"],
            3
        );

        let _ = http_post(
            port,
            "SetDingDongCtrl",
            json!([{ "param": { "DingDongCtrl": { "type": "mechanical" } } }]),
        );
        assert_eq!(
            http_post(port, "GetDingDongCtrl", json!([{ "param": {} }]))[0]["value"]["DingDongCtrl"]
                ["type"],
            "mechanical"
        );
    }
}
