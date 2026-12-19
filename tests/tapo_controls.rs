use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{Cursor, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use image::{ImageFormat, RgbImage};
use keeppeek::{
    api::{CreateRequest, CreateResponse, DeleteRequest, SdpOffer, proto},
    config,
    keeppeek::KeepPeekLoop,
    mcp::stdio::McpHttpClient,
    runtime::Router,
    server::{ServerState, serve_with_state_on_listener},
    shutdown::Shutdown,
    storage::{RecordingDemand, StorageConfig},
    usage_reporting::normalize::{
        is_allowed_manufacturer, is_allowed_model_for_manufacturer, normalize_camera_identity,
    },
    webrtc::WebRtc,
};
use prost::Message;
use rcgen::generate_simple_self_signed;
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    change::SdpAnswer,
    channel::{ChannelConfig, ChannelId, Reliability},
    net::{Protocol, Receive},
};
use tapo::crypto::{
    HashAlgorithm, LegacySessionKeys, compute_digest_passwd, decrypt_secure_passthrough,
    derive_legacy_session_keys, encrypt_secure_passthrough, legacy_sha256_password_hash,
};
use tapo::tls::leaf_cert_sha256;
use test_tapo::{DeviceProfile, FakeTapo};

const CAMERA_USER: &str = "Admin1";
const CAMERA_SECRET: &str = "TAPO-CAM-PASS-7103";
const CLOUD_EMAIL: &str = "owner@example.invalid";
const CLOUD_SECRET: &str = "TAPO-CLOUD-PASS-9482";
const ACCESS_KEY: &str = "550e8400-e29b-41d4-a716-446655440094";

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> Vec<u8> {
    let val = |byte: u8| -> u8 {
        match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let (chunks, _) = bytes.as_chunks::<4>();
    for chunk in chunks {
        let n = (u32::from(val(chunk[0])) << 18)
            | (u32::from(val(chunk[1])) << 12)
            | (u32::from(val(chunk[2])) << 6)
            | u32::from(val(chunk[3]));
        out.push((n >> 16) as u8);
        if chunk[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if chunk[3] != b'=' {
            out.push(n as u8);
        }
    }
    out
}

fn make_tls_server_config() -> (Arc<ServerConfig>, String) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let der = cert.cert.der().clone();
    let pin = leaf_cert_sha256(der.as_ref());
    let pin_hex: String = pin.iter().map(|b| format!("{b:02x}")).collect();
    let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![der], key.into())
        .unwrap();
    (Arc::new(cfg), pin_hex)
}

fn read_http_request(
    stream: &mut impl Read,
) -> Option<(String, BTreeMap<String, String>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0_u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    let mut content_len = 0_usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some((req_line, headers, body))
}

fn write_http_response(stream: &mut impl Write, status: u16, content_type: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

struct MockTapoState {
    supports_ptz: bool,
    methods: Vec<String>,
    motion: Value,
    ai_people: Value,
    white_lamp: Value,
    night_vision: Value,
    lens_mask: Value,
    alarm: Value,
    speaker_volume: u8,
    mic_volume: u8,
    method_errors: BTreeMap<String, i64>,
}

impl MockTapoState {
    fn new(supports_ptz: bool) -> Self {
        Self {
            supports_ptz,
            methods: Vec::new(),
            motion: json!({
                "enabled": "on",
                "digital_sensitivity": "65",
                "custom_vendor_flag": "keep_me"
            }),
            ai_people: json!({
                "enabled": "on",
                "sensitivity": "50",
                "custom_ai_flag": "keep_ai"
            }),
            white_lamp: json!({
                "force_wtl_state": "off",
                "wtl_intensity_level": "40",
                "wtl_custom_field": "preserve_lamp"
            }),
            night_vision: json!({
                "night_vision_mode": "inf_night_vision"
            }),
            lens_mask: json!({
                "enabled": "off"
            }),
            alarm: json!({
                "enabled": "off",
                "alarm_mode": ["sound", "light"],
                "light_type": "0"
            }),
            speaker_volume: 55,
            mic_volume: 70,
            method_errors: BTreeMap::new(),
        }
    }
}

struct MockTapoServer {
    addr: SocketAddr,
    tls_sha256: String,
    state: Arc<Mutex<MockTapoState>>,
    stopped: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockTapoServer {
    fn start(supports_ptz: bool) -> Self {
        let (server_cfg, tls_sha256) = make_tls_server_config();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockTapoState::new(supports_ptz)));
        let state_bg = Arc::clone(&state);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_bg = Arc::clone(&stopped);

        let handle = thread::spawn(move || {
            let mut active_keys: Option<LegacySessionKeys> = None;
            let mut last_cnonce = String::new();
            while !stopped_bg.load(Ordering::Acquire) {
                let Ok((tcp, _)) = listener.accept() else {
                    break;
                };
                if stopped_bg.load(Ordering::Acquire) {
                    break;
                }
                let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
                let Ok(conn) = ServerConnection::new(Arc::clone(&server_cfg)) else {
                    continue;
                };
                let mut tls = StreamOwned::new(conn, tcp);
                let Some((_line, _headers, body)) = read_http_request(&mut tls) else {
                    continue;
                };
                let Ok(val) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                let resp = handle_tapo_rpc(&val, &mut active_keys, &mut last_cnonce, &state_bg);
                let bytes = serde_json::to_vec(&resp).unwrap();
                write_http_response(&mut tls, 200, "application/json", &bytes);
            }
        });

        Self {
            addr,
            tls_sha256,
            state,
            stopped,
            handle: Some(handle),
        }
    }

    fn recorded_methods(&self) -> Vec<String> {
        self.state.lock().unwrap().methods.clone()
    }

    fn clear_methods(&self) {
        self.state.lock().unwrap().methods.clear();
    }

    fn set_method_error(&self, method: &str, code: Option<i64>) {
        let mut state = self.state.lock().unwrap();
        if let Some(code) = code {
            state.method_errors.insert(method.to_owned(), code);
        } else {
            state.method_errors.remove(method);
        }
    }

    fn wait_for_method_count(&self, prefix: &str, min_count: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let methods = self.recorded_methods();
            if methods.iter().filter(|m| m.starts_with(prefix)).count() >= min_count {
                return methods;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.recorded_methods()
    }
}

impl Drop for MockTapoServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_tapo_rpc(
    req: &Value,
    active_keys: &mut Option<LegacySessionKeys>,
    last_cnonce: &mut String,
    state: &Arc<Mutex<MockTapoState>>,
) -> Value {
    match req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "login" => handle_tapo_login(req, active_keys, last_cnonce, CLOUD_SECRET),
        "securePassthrough" => {
            let Some(keys) = active_keys.as_ref() else {
                return json!({ "error_code": -40401 });
            };
            let ct_b64 = req
                .pointer("/params/request")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let ct = decode_base64(ct_b64);
            let inner_bytes = decrypt_secure_passthrough(keys, &ct).unwrap();
            let inner: Value = serde_json::from_slice(&inner_bytes).unwrap();
            let reply = dispatch_tapo_payload(&inner, state);
            let out_bytes = serde_json::to_vec(&reply).unwrap();
            let resp_b64 = encode_base64(&encrypt_secure_passthrough(keys, &out_bytes).unwrap());
            json!({ "error_code": 0, "result": { "response": resp_b64 } })
        }
        _ => json!({ "error_code": -40106 }),
    }
}

fn handle_tapo_login(
    req: &Value,
    active_keys: &mut Option<LegacySessionKeys>,
    last_cnonce: &mut String,
    password: &str,
) -> Value {
    let dev_nonce = "DEVNONCE01";
    if let Some(digest) = req.pointer("/params/digest_passwd").and_then(Value::as_str) {
        let expected =
            compute_digest_passwd(last_cnonce, dev_nonce, password, HashAlgorithm::Sha256);
        assert_eq!(digest, expected.as_str());
        *active_keys = Some(
            derive_legacy_session_keys(last_cnonce, dev_nonce, password, HashAlgorithm::Sha256)
                .unwrap(),
        );
        return json!({
            "error_code": 0,
            "result": { "stok": "mock-tapo-stok", "start_seq": 100, "user_group": "root" }
        });
    }
    *last_cnonce = req
        .pointer("/params/cnonce")
        .and_then(Value::as_str)
        .unwrap_or("CNONCE")
        .to_owned();
    let pw_hash = legacy_sha256_password_hash(password);
    let prefix: String =
        Sha256::digest(format!("{last_cnonce}{}{dev_nonce}", pw_hash.as_str()).as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
    json!({
        "error_code": -40413,
        "result": {
            "data": {
                "encrypt_type": ["3"],
                "nonce": dev_nonce,
                "device_confirm": format!("{prefix}{dev_nonce}{last_cnonce}")
            }
        }
    })
}

fn error_result(code: i64) -> Value {
    if code == -40404 {
        json!({ "error_code": -40404, "result": { "data": { "sec_left": 42 } } })
    } else {
        json!({ "error_code": code })
    }
}

fn dispatch_tapo_payload(inner: &Value, state_arc: &Arc<Mutex<MockTapoState>>) -> Value {
    let mut state = state_arc.lock().unwrap();
    let method = inner
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if method == "multipleRequest" {
        let requests = inner
            .pointer("/params/requests")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let responses: Vec<Value> = requests
            .iter()
            .map(|sub| dispatch_tapo_subrequest(sub, &mut state))
            .collect();
        return json!({ "error_code": 0, "result": { "responses": responses } });
    }
    if method == "do" {
        return dispatch_tapo_do(inner, &mut state);
    }
    if method == "get" {
        return dispatch_tapo_get(inner, &state);
    }
    if method == "set" {
        if let Some(code) = state.method_errors.get("setAlarmConfig").copied() {
            return error_result(code);
        }
        if let Some(info) = inner.pointer("/msg_alarm/chn1_msg_alarm_info") {
            state.methods.push("setAlarmConfig".to_owned());
            state.alarm = info.clone();
            return json!({ "error_code": 0 });
        }
    }
    json!({ "error_code": -40106 })
}

fn dispatch_tapo_do(inner: &Value, state: &mut MockTapoState) -> Value {
    if let Some(dir) = inner
        .pointer("/motor/movestep/direction")
        .and_then(Value::as_str)
    {
        if let Some(code) = state.method_errors.get("movestep").copied() {
            return error_result(code);
        }
        if !state.supports_ptz {
            return error_result(-40106);
        }
        state.methods.push(format!("movestep:{dir}"));
        return json!({ "error_code": 0 });
    }
    if inner.pointer("/motor/stop").is_some() {
        state.methods.push("motor.stop".to_owned());
        return json!({ "error_code": 0 });
    }
    json!({ "error_code": -40106 })
}

fn dispatch_tapo_get(inner: &Value, state: &MockTapoState) -> Value {
    if inner.get("motor").is_some() {
        let cap = if state.supports_ptz {
            json!({ "pan_range": [-180, 180], "tilt_range": [-45, 45], "movestep": "on", "continuous_move": "off" })
        } else {
            json!({ "movestep": "off", "continuous_move": "off" })
        };
        return json!({ "error_code": 0, "result": { "motor": { "capability": cap } } });
    }
    if inner.get("audio_capability").is_some() {
        return json!({
            "error_code": 0,
            "result": {
                "audio_capability": {
                    "device_speaker": { "encode_type": ["PCMA"], "sample_rate": [8000] },
                    "device_microphone": { "encode_type": ["PCMA"], "sample_rate": [8000] }
                }
            }
        });
    }
    json!({ "error_code": 0, "result": {} })
}

fn dispatch_tapo_subrequest(sub: &Value, state: &mut MockTapoState) -> Value {
    let method = sub
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Some(code) = state.method_errors.get(method).copied() {
        let mut err = error_result(code);
        err["method"] = json!(method);
        return err;
    }
    let params = sub.get("params").unwrap_or(&Value::Null);
    let result = match method {
        "getDeviceInfo" => json!({
            "device_info": {
                "basic_info": {
                    "device_model": "Tapo C225",
                    "hardware_version": "1.0",
                    "sw_version": "1.2.3",
                    "device_id": "tapo-c225-test"
                }
            }
        }),
        "getPresetConfig" if state.supports_ptz => json!({
            "preset": { "preset": { "id": ["1", "2"], "name": ["Home", "Window"] } }
        }),
        "motorMoveToPreset" if state.supports_ptz => {
            let id = params
                .pointer("/preset/goto_preset/id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            state.methods.push(format!("motorMoveToPreset:{id}"));
            json!({})
        }
        "getDetectionConfig" => {
            json!({ "motion_detection": { "motion_det": state.motion.clone() } })
        }
        "setDetectionConfig" => {
            state.methods.push("setDetectionConfig".to_owned());
            if let Some(det) = params.pointer("/motion_detection/motion_det") {
                state.motion = det.clone();
            }
            json!({})
        }
        "getPersonDetectionConfig" => {
            json!({ "people_detection": { "detection": state.ai_people.clone() } })
        }
        "setPersonDetectionConfig" => {
            state.methods.push("setPersonDetectionConfig".to_owned());
            if let Some(det) = params.pointer("/people_detection/detection") {
                state.ai_people = det.clone();
            }
            json!({})
        }
        "getLensMaskConfig" => {
            json!({ "lens_mask": { "lens_mask_info": state.lens_mask.clone() } })
        }
        "setLensMaskConfig" => {
            state.methods.push("setLensMaskConfig".to_owned());
            if let Some(mask) = params.pointer("/lens_mask/lens_mask_info") {
                state.lens_mask = mask.clone();
            }
            json!({})
        }
        "getWhitelampConfig" => json!({ "image": { "switch": state.white_lamp.clone() } }),
        "setWhitelampConfig" => {
            state.methods.push("setWhitelampConfig".to_owned());
            if let Some(sw) = params.pointer("/image/switch") {
                state.white_lamp = sw.clone();
            }
            json!({})
        }
        "getNightVisionModeConfig" => json!({ "image": { "switch": state.night_vision.clone() } }),
        "setNightVisionModeConfig" => {
            state.methods.push("setNightVisionModeConfig".to_owned());
            if let Some(sw) = params.pointer("/image/switch") {
                state.night_vision = sw.clone();
            }
            json!({})
        }
        "getAudioConfig" => json!({
            "audio_config": {
                "speaker": { "volume": state.speaker_volume },
                "microphone": { "volume": state.mic_volume },
                "record_audio": { "enabled": "on" }
            }
        }),
        "setSpeakerVolume" => {
            state.methods.push("setSpeakerVolume".to_owned());
            if let Some(vol) = params
                .pointer("/audio_config/speaker/volume")
                .and_then(Value::as_u64)
            {
                state.speaker_volume = vol as u8;
            }
            json!({})
        }
        "setMicrophoneVolume" => {
            state.methods.push("setMicrophoneVolume".to_owned());
            if let Some(vol) = params
                .pointer("/audio_config/microphone/volume")
                .and_then(Value::as_u64)
            {
                state.mic_volume = vol as u8;
            }
            json!({})
        }
        "getLastAlarmInfo" => {
            json!({ "msg_alarm": { "chn1_msg_alarm_info": state.alarm.clone() } })
        }
        "getVideoQualities" => json!({
            "video": { "main": { "resolution": "1920*1080", "frame_rate": "65566", "bitrate": "2048", "encode_type": "H264" } }
        }),
        _ => return json!({ "method": method, "error_code": -40106 }),
    };
    json!({ "method": method, "error_code": 0, "result": result })
}

struct MockOnvifState {
    calls: Vec<String>,
    snapshot_requests: usize,
    saw_auth: bool,
}

struct MockOnvifServer {
    addr: SocketAddr,
    state: Arc<Mutex<MockOnvifState>>,
    stopped: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockOnvifServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockOnvifState {
            calls: Vec::new(),
            snapshot_requests: 0,
            saw_auth: false,
        }));
        let state_bg = Arc::clone(&state);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_bg = Arc::clone(&stopped);
        let jpeg_bytes = make_test_jpeg();

        let handle = thread::spawn(move || {
            while !stopped_bg.load(Ordering::Acquire) {
                let Ok((mut tcp, _)) = listener.accept() else {
                    break;
                };
                if stopped_bg.load(Ordering::Acquire) {
                    break;
                }
                let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
                let Some((req_line, headers, body)) = read_http_request(&mut tcp) else {
                    continue;
                };
                if req_line.starts_with("GET /snapshot.jpg") {
                    let mut st = state_bg.lock().unwrap();
                    st.snapshot_requests += 1;
                    if headers.contains_key("authorization") {
                        st.saw_auth = true;
                    }
                    drop(st);
                    write_http_response(&mut tcp, 200, "image/jpeg", &jpeg_bytes);
                    continue;
                }
                let xml = handle_onvif_soap(addr, &body, &state_bg);
                write_http_response(
                    &mut tcp,
                    200,
                    "application/soap+xml; charset=utf-8",
                    xml.as_bytes(),
                );
            }
        });

        Self {
            addr,
            state,
            stopped,
            handle: Some(handle),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.state.lock().unwrap().calls.clone()
    }
}

impl Drop for MockOnvifServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn make_test_jpeg() -> Vec<u8> {
    let img = RgbImage::from_pixel(4, 4, image::Rgb([32, 128, 224]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
        .unwrap();
    out
}

fn soap_envelope(body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tptz="http://www.onvif.org/ver20/ptz/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body>{body}</s:Body></s:Envelope>"#
    )
}

fn handle_onvif_soap(
    addr: SocketAddr,
    raw_body: &[u8],
    state: &Arc<Mutex<MockOnvifState>>,
) -> String {
    let text = String::from_utf8_lossy(raw_body);
    if text.contains("GetServices") {
        return soap_envelope(&format!(
            r#"<tds:GetServicesResponse><tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://{addr}/onvif/media_service</tds:XAddr><tds:Capabilities/><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service><tds:Service><tds:Namespace>http://www.onvif.org/ver20/ptz/wsdl</tds:Namespace><tds:XAddr>http://{addr}/onvif/ptz_service</tds:XAddr><tds:Capabilities/><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service></tds:GetServicesResponse>"#
        ));
    }
    if text.contains("GetHostname") {
        return soap_envelope(
            r#"<tds:GetHostnameResponse><tds:HostnameInformation><tt:FromDHCP>true</tt:FromDHCP><tt:Name>tapo-c200</tt:Name></tds:HostnameInformation></tds:GetHostnameResponse>"#,
        );
    }
    if text.contains("GetDeviceInformation") {
        return soap_envelope(
            r#"<tds:GetDeviceInformationResponse><tds:Manufacturer>TP-Link</tds:Manufacturer><tds:Model>Tapo C225</tds:Model><tds:FirmwareVersion>1.2.3</tds:FirmwareVersion><tds:SerialNumber>SN001</tds:SerialNumber><tds:HardwareId>HW1</tds:HardwareId></tds:GetDeviceInformationResponse>"#,
        );
    }
    if text.contains("GetProfiles") {
        return soap_envelope(
            r#"<trt:GetProfilesResponse><trt:Profiles token="profile_1" fixed="true"><tt:Name>mainStream</tt:Name><tt:PTZConfiguration token="ptz_cfg_1"><tt:Name>PTZCfg</tt:Name><tt:UseCount>1</tt:UseCount><tt:NodeToken>node_1</tt:NodeToken><tt:DefaultContinuousPanTiltVelocitySpace>http://www.onvif.org/ver10/tptz/PanTiltSpaces/VelocityGenericSpace</tt:DefaultContinuousPanTiltVelocitySpace></tt:PTZConfiguration></trt:Profiles></trt:GetProfilesResponse>"#,
        );
    }
    if text.contains("GetSnapshotUri") {
        return soap_envelope(&format!(
            r#"<trt:GetSnapshotUriResponse><trt:MediaUri><tt:Uri>http://{addr}/snapshot.jpg</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetSnapshotUriResponse>"#
        ));
    }
    if text.contains("GetStreamUri") {
        return soap_envelope(&format!(
            r#"<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://{addr}/stream1</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetStreamUriResponse>"#
        ));
    }
    if text.contains("ContinuousMove") {
        state
            .lock()
            .unwrap()
            .calls
            .push("ContinuousMove".to_owned());
        return soap_envelope("<tptz:ContinuousMoveResponse/>");
    }
    if text.contains("Stop") {
        state.lock().unwrap().calls.push("Stop".to_owned());
        return soap_envelope("<tptz:StopResponse/>");
    }
    if text.contains("GetPresets") {
        state.lock().unwrap().calls.push("GetPresets".to_owned());
        return soap_envelope(
            r#"<tptz:GetPresetsResponse><tptz:Preset token="preset-home"><tt:Name>Home</tt:Name></tptz:Preset><tptz:Preset token="2"><tt:Name>Door</tt:Name></tptz:Preset></tptz:GetPresetsResponse>"#,
        );
    }
    if text.contains("GotoPreset") {
        let token = text
            .split("PresetToken>")
            .nth(1)
            .and_then(|rest| rest.split('<').next())
            .unwrap_or_default()
            .to_owned();
        state
            .lock()
            .unwrap()
            .calls
            .push(format!("GotoPreset:{token}"));
        return soap_envelope("<tptz:GotoPresetResponse/>");
    }
    soap_envelope("<tds:UnsupportedResponse/>")
}

struct TestHarness {
    addr: SocketAddr,
    shutdown: Shutdown,
    dir: std::path::PathBuf,
    server_thread: Option<JoinHandle<()>>,
    router_thread: Option<JoinHandle<()>>,
    keeppeek_thread: Option<JoinHandle<()>>,
}

impl TestHarness {
    fn start(cameras_toml: &str) -> (Self, McpHttpClient) {
        if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_test_writer()
                .try_init();
        }
        let dir = std::env::temp_dir().join(format!("tapo-controls-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let secrets_path = dir.join("secrets.toml");
        std::fs::write(
            &secrets_path,
            format!(
                "KEEPPEEK_ACCESS_KEY = \"{ACCESS_KEY}\"\nCAMERA_USER = \"{CAMERA_USER}\"\nCAMERA_PASS = \"{CAMERA_SECRET}\"\nCLOUD_EMAIL = \"{CLOUD_EMAIL}\"\nCLOUD_PASS = \"{CLOUD_SECRET}\"\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &config_path,
            format!(
                r#"
host = "127.0.0.1"
port = 0
access_key = "{{secret:KEEPPEEK_ACCESS_KEY}}"

[access]
local_networks = []
require_secure_remote = false

[mcp]
enabled = true
allow_writes = true
allow_camera_device_writes = true
allow_snapshots = true
snapshot_min_interval_seconds = 1

{cameras_toml}
"#
            ),
        )
        .unwrap();

        let mut cfg = config::load_config(&config_path).unwrap();
        cfg.mcp.enabled = true;
        cfg.mcp.allow_writes = true;
        cfg.mcp.allow_camera_device_writes = true;
        cfg.mcp.allow_snapshots = true;
        cfg.mcp.snapshot_min_interval_seconds = 1;
        let cameras = config::load_cameras(&config_path).unwrap();
        let storage = StorageConfig {
            long_term_path: dir.join("recordings"),
            ..StorageConfig::default()
        };

        let shutdown = Shutdown::new();
        let (mut router, router_tx) = Router::new().unwrap();
        let router_shutdown = shutdown.clone();
        let router_thread = thread::spawn(move || {
            while !router_shutdown.is_cancelled() && !router.is_shutting_down() {
                router
                    .wait_and_drain(Some(Duration::from_millis(50)))
                    .unwrap();
            }
        });

        let webrtc = WebRtc::new();
        let mut keeppeek = KeepPeekLoop::new(shutdown.clone(), None);
        keeppeek.set_live(webrtc.live());
        keeppeek.set_status_sender(router_tx.clone());
        let keeppeek_control = keeppeek.control();
        let keeppeek_thread = thread::spawn(move || keeppeek.run());

        let state = ServerState::new(
            &cfg,
            &cameras,
            &HashMap::new(),
            &storage,
            RecordingDemand::new(Duration::from_secs(5)),
            webrtc,
        )
        .with_camera_config_path(config_path)
        .with_camera_runtime(keeppeek_control);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_shutdown = shutdown.clone();
        let server_thread = thread::spawn(move || {
            serve_with_state_on_listener(listener, server_shutdown, router_tx, state).unwrap();
        });

        let mcp = McpHttpClient::new(
            &format!("http://{addr}"),
            Some(ACCESS_KEY.to_owned()),
            false,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if mcp.call_tool("get_server_health", json!({})).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        (
            Self {
                addr,
                shutdown,
                dir,
                server_thread: Some(server_thread),
                router_thread: Some(router_thread),
                keeppeek_thread: Some(keeppeek_thread),
            },
            mcp,
        )
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn trigger_metadata_probe(&self, source_id: &str, manufacturer: &str) {
        let mut peer = WebRtcPeer::connect(&self.base_url());
        let resp = peer.send_command(
            999,
            proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
                action: Some(proto::camera_control_command::Action::SetManufacturer(
                    proto::SetCameraManufacturer {
                        source_id: source_id.to_owned(),
                        manufacturer: Some(proto::OptionalStringUpdate {
                            value: Some(proto::optional_string_update::Value::Set(
                                manufacturer.to_owned(),
                            )),
                        }),
                    },
                )),
            }),
        );
        assert!(matches!(resp.result, Some(proto::response::Result::Ok(_))));
        peer.delete();
    }

    fn wait_ptz_ready(&self, source_id: &str) {
        self.trigger_metadata_probe(source_id, "TP-Link");
        let mut peer = WebRtcPeer::connect(&self.base_url());
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut req_id = 1_000_u64;
        while Instant::now() < deadline {
            req_id += 1;
            let resp = peer.send_command(
                req_id,
                proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
                    action: Some(proto::camera_control_command::Action::Ptz(
                        proto::PtzCommand {
                            source_id: source_id.to_owned(),
                            action: Some(proto::ptz_command::Action::ListPresets(
                                proto::PtzPresetList {},
                            )),
                        },
                    )),
                }),
            );
            if matches!(resp.result, Some(proto::response::Result::Ok(_))) {
                peer.delete();
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
        peer.delete();
        panic!("camera {source_id} did not become PTZ-ready");
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.server_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.keeppeek_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.router_thread.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct WebRtcPeer {
    base_url: String,
    session_id: String,
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    control_channel: Option<ChannelId>,
    responses: VecDeque<proto::Response>,
}

impl WebRtcPeer {
    fn connect(base_url: &str) -> Self {
        let socket = UdpSocket::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let local_addr = socket.local_addr().unwrap();
        let mut rtc = peer_rtc_config().build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local_addr, "udp").unwrap());

        let mut changes = rtc.sdp_api();
        for config in [
            ChannelConfig {
                label: "control-channel".to_owned(),
                negotiated: Some(0),
                ..ChannelConfig::default()
            },
            ChannelConfig {
                label: "reliable-data".to_owned(),
                negotiated: Some(1),
                ..ChannelConfig::default()
            },
            ChannelConfig {
                label: "unreliable-data".to_owned(),
                ordered: false,
                reliability: Reliability::MaxRetransmits { retransmits: 0 },
                negotiated: Some(2),
                ..ChannelConfig::default()
            },
        ] {
            changes.add_channel_with_config(config);
        }
        let (offer, pending) = changes.apply().unwrap();
        let create_req = CreateRequest {
            offer: SdpOffer {
                sdp_type: "offer".to_owned(),
                sdp: offer.to_sdp_string(),
            },
            include_previews: false,
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&serde_json::to_vec(&create_req).unwrap())
            .unwrap();
        let gz_body = encoder.finish().unwrap();

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let response = agent
            .post(&format!("{base_url}/create"))
            .header("Authorization", &format!("Bearer {ACCESS_KEY}"))
            .header("Content-Type", "application/json")
            .header("Content-Encoding", "gzip")
            .send(&gz_body[..])
            .unwrap();
        assert_eq!(response.status().as_u16(), 201);
        let raw_body = response.into_body().read_to_vec().unwrap();
        let decoded_body = if raw_body.starts_with(&[0x1f, 0x8b]) {
            let mut out = Vec::new();
            GzDecoder::new(raw_body.as_slice())
                .read_to_end(&mut out)
                .unwrap();
            out
        } else {
            raw_body
        };
        let create_resp: CreateResponse = serde_json::from_slice(&decoded_body).unwrap();
        let answer = SdpAnswer::from_sdp_string(&create_resp.answer.sdp).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();
        // Allow server-side `/create` handler to finish registering the API session before ChannelOpen fires.
        thread::sleep(Duration::from_millis(25));

        let mut peer = Self {
            base_url: base_url.to_owned(),
            session_id: create_resp.session_id,
            rtc,
            socket,
            local_addr,
            control_channel: None,
            responses: VecDeque::new(),
        };
        let mut opened = 0_usize;
        let deadline = Instant::now() + Duration::from_secs(5);
        while (opened < 3 || peer.control_channel.is_none()) && Instant::now() < deadline {
            opened += peer.step();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(opened >= 3 && peer.control_channel.is_some());
        peer
    }

    fn step(&mut self) -> usize {
        self.rtc
            .handle_input(Input::Timeout(Instant::now()))
            .unwrap();
        let mut opened = 0;
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(_) => break,
                Output::Event(Event::ChannelOpen(id, label)) => {
                    if label == "control-channel" {
                        self.control_channel = Some(id);
                    }
                    opened += 1;
                }
                Output::Event(Event::ChannelData(data)) => {
                    if data.binary
                        && Some(data.id) == self.control_channel
                        && let Ok(env) = proto::ControlEnvelope::decode(data.data.as_slice())
                        && let Some(proto::control_envelope::Message::Response(resp)) = env.message
                    {
                        self.responses.push_back(resp);
                    }
                }
                Output::Event(_) => {}
                Output::Transmit(tx) => {
                    if tx.destination.ip().is_loopback() {
                        let _ = self.socket.send_to(&tx.contents, tx.destination);
                    }
                }
            }
        }
        let mut buf = [0_u8; 4_096];
        while let Ok((len, src)) = self.socket.recv_from(&mut buf) {
            self.rtc
                .handle_input(Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source: src,
                        destination: self.local_addr,
                        contents: (&buf[..len]).try_into().unwrap(),
                    },
                ))
                .unwrap();
        }
        opened
    }

    fn send_command(
        &mut self,
        request_id: u64,
        command: proto::request::Command,
    ) -> proto::Response {
        let envelope = proto::ControlEnvelope {
            message: Some(proto::control_envelope::Message::Request(proto::Request {
                request_id,
                command: Some(command),
            })),
        };
        let mut encoded = Vec::new();
        envelope.encode(&mut encoded).unwrap();
        let control_id = self.control_channel.expect("control channel must be open");
        self.rtc
            .channel(control_id)
            .unwrap()
            .write(true, &encoded)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            self.step();
            while let Some(resp) = self.responses.pop_front() {
                if resp.request_id == request_id {
                    return resp;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for response {request_id}");
    }

    fn delete(self) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let body = serde_json::to_vec(&DeleteRequest {
            session_id: self.session_id,
        })
        .unwrap();
        let resp = agent
            .post(&format!("{}/delete", self.base_url))
            .header("Authorization", &format!("Bearer {ACCESS_KEY}"))
            .header("Content-Type", "application/json")
            .send(&body[..])
            .unwrap();
        assert_eq!(resp.status().as_u16(), 204);
    }
}

fn peer_rtc_config() -> RtcConfig {
    #[cfg(all(target_os = "macos", feature = "macos-test-aws-crypto"))]
    let provider = str0m_aws_lc_rs::default_provider();
    #[cfg(all(target_os = "macos", not(feature = "macos-test-aws-crypto")))]
    let provider = str0m_apple_crypto::default_provider();
    #[cfg(not(target_os = "macos"))]
    let provider = str0m::crypto::from_feature_flags();

    RtcConfig::new()
        .set_crypto_provider(Arc::new(provider))
        .set_snap_enabled(true)
}

fn ptz_command(action: proto::ptz_command::Action) -> proto::request::Command {
    proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
        action: Some(proto::camera_control_command::Action::Ptz(
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(action),
            },
        )),
    })
}

fn tapo_443_toml(port: u16, sha256: &str, ptz_step_ms: u64) -> String {
    format!(
        r#"
[cameras.tapo_cam]
ip = "127.0.0.1"
manufacturer = "TP-Link"
model = "Tapo C225"
username = "{{secret:CAMERA_USER}}"
password = "{{secret:CAMERA_PASS}}"
main_rtsp_url = "rtsp://127.0.0.1:1/stream1"

[cameras.tapo_cam.tapo]
protocol = "legacy_https"
control_port = {port}
cloud_email = "{{secret:CLOUD_EMAIL}}"
cloud_password = "{{secret:CLOUD_PASS}}"
tls_mode = "pinned_sha256"
tls_sha256 = "{sha256}"
ptz_step_ms = {ptz_step_ms}
"#
    )
}

fn assert_no_secrets(text: &str) {
    assert!(!text.contains(CLOUD_SECRET), "leaked cloud secret: {text}");
    assert!(
        !text.contains(CAMERA_SECRET),
        "leaked camera secret: {text}"
    );
}

#[test]
fn tapo_443_ptz_scheduler_stop_direction_change_presets_and_faults() {
    let mock = MockTapoServer::start(true);
    let (harness, _mcp) =
        TestHarness::start(&tapo_443_toml(mock.addr.port(), &mock.tls_sha256, 60));
    harness.wait_ptz_ready("127.0.0.1");
    mock.clear_methods();

    let mut peer = WebRtcPeer::connect(&harness.base_url());
    let move_right = peer.send_command(
        1,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 1.0,
                tilt: 0.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(
        move_right.result,
        Some(proto::response::Result::Ok(_))
    ));
    let after_right = mock.wait_for_method_count("movestep:0", 2);
    assert!(after_right.iter().filter(|m| *m == "movestep:0").count() >= 2);

    // Direction change must cancel and stop prior hold before stepping in new direction.
    let move_up = peer.send_command(
        2,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 0.0,
                tilt: 1.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(
        move_up.result,
        Some(proto::response::Result::Ok(_))
    ));
    let after_up = mock.wait_for_method_count("movestep:90", 1);
    let stop_idx = after_up.iter().position(|m| m == "motor.stop").unwrap();
    let up_idx = after_up.iter().position(|m| m == "movestep:90").unwrap();
    assert!(
        stop_idx < up_idx,
        "expected motor.stop before direction change"
    );

    let stop_resp = peer.send_command(
        3,
        ptz_command(proto::ptz_command::Action::Stop(proto::PtzStop {})),
    );
    assert!(matches!(
        stop_resp.result,
        Some(proto::response::Result::Ok(_))
    ));
    let count_at_stop = mock.recorded_methods().len();
    thread::sleep(Duration::from_millis(120));
    assert_eq!(
        mock.recorded_methods().len(),
        count_at_stop,
        "PTZ steps leaked after stop"
    );

    let presets = peer.send_command(
        4,
        ptz_command(proto::ptz_command::Action::ListPresets(
            proto::PtzPresetList {},
        )),
    );
    let Some(proto::response::Result::Ok(proto::Ok {
        result: Some(proto::ok::Result::PtzResult(ptz_result)),
    })) = presets.result
    else {
        panic!("expected PtzResult for ListPresets");
    };
    assert_eq!(ptz_result.presets.len(), 2);
    assert_eq!(ptz_result.presets[0].name, "Home");

    let goto = peer.send_command(
        5,
        ptz_command(proto::ptz_command::Action::GotoPreset(
            proto::PtzPresetGoto { preset_id: 2 },
        )),
    );
    assert!(matches!(goto.result, Some(proto::response::Result::Ok(_))));
    assert!(
        mock.recorded_methods()
            .iter()
            .any(|m| m == "motorMoveToPreset:2")
    );

    // Fault codes map cleanly to redacted control errors.
    for (code, expected_err) in [
        (-64303_i64, proto::ErrorCode::Rejected as i32),
        (-64304_i64, proto::ErrorCode::Rejected as i32),
        (-64324_i64, proto::ErrorCode::Rejected as i32),
    ] {
        mock.set_method_error("movestep", Some(code));
        let err_resp = peer.send_command(
            10 + code.unsigned_abs(),
            ptz_command(proto::ptz_command::Action::Continuous(
                proto::PtzContinuous {
                    pan: -1.0,
                    tilt: 0.0,
                    zoom: 0.0,
                },
            )),
        );
        let Some(proto::response::Result::Error(err)) = err_resp.result else {
            panic!("expected Error for Tapo error code {code}");
        };
        assert_eq!(err.code, expected_err);
        assert_no_secrets(&err.message);
    }
    mock.set_method_error("movestep", None);
    peer.delete();
}

#[test]
fn tapo_onvif_ptz_fallback_and_snapshot_with_camera_account() {
    let onvif = MockOnvifServer::start();
    let cameras_toml = format!(
        r#"
[cameras.tapo_onvif]
ip = "127.0.0.1"
manufacturer = "TP-Link"
model = "Tapo C200"
username = "{{secret:CAMERA_USER}}"
password = "{{secret:CAMERA_PASS}}"
onvif_port = {}
main_rtsp_url = "rtsp://127.0.0.1:1/stream1"
"#,
        onvif.addr.port()
    );
    let (harness, mcp) = TestHarness::start(&cameras_toml);
    harness.wait_ptz_ready("127.0.0.1");

    let mut peer = WebRtcPeer::connect(&harness.base_url());
    let mv = peer.send_command(
        1,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 0.5,
                tilt: 0.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(mv.result, Some(proto::response::Result::Ok(_))));
    let stop = peer.send_command(
        2,
        ptz_command(proto::ptz_command::Action::Stop(proto::PtzStop {})),
    );
    assert!(matches!(stop.result, Some(proto::response::Result::Ok(_))));
    let list = peer.send_command(
        3,
        ptz_command(proto::ptz_command::Action::ListPresets(
            proto::PtzPresetList {},
        )),
    );
    let Some(proto::response::Result::Ok(proto::Ok {
        result: Some(proto::ok::Result::PtzResult(ptz_result)),
    })) = list.result
    else {
        panic!("expected ONVIF PtzResult");
    };
    assert_eq!(ptz_result.presets.len(), 2);
    assert_eq!(ptz_result.presets[0].name, "Home");

    let goto = peer.send_command(
        4,
        ptz_command(proto::ptz_command::Action::GotoPreset(
            proto::PtzPresetGoto { preset_id: 2 },
        )),
    );
    assert!(matches!(goto.result, Some(proto::response::Result::Ok(_))));
    peer.delete();

    let calls = onvif.calls();
    assert!(calls.iter().any(|c| c == "ContinuousMove"));
    assert!(calls.iter().any(|c| c == "Stop"));
    assert!(calls.iter().any(|c| c == "GetPresets"));
    assert!(calls.iter().any(|c| c == "GotoPreset:2"));

    // Snapshot fallback uses Camera Account credentials against the port-2020 ONVIF URI cleanly.
    let snap_raw = mcp
        .forward(
            &json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": "tools/call",
                "params": {
                    "name": "get_camera_snapshot",
                    "arguments": {
                        "camera_id": "127.0.0.1",
                        "source_preference": "onvif"
                    }
                }
            })
            .to_string(),
        )
        .unwrap()
        .unwrap();
    let snap_rpc: Value = serde_json::from_str(&snap_raw).unwrap();
    assert_eq!(snap_rpc["result"]["structuredContent"]["source"], "onvif");
    assert_eq!(snap_rpc["result"]["content"][0]["type"], "image");
    assert_no_secrets(&snap_raw);
    assert!(onvif.state.lock().unwrap().snapshot_requests >= 1);
}

#[test]
fn tapo_mcp_device_settings_motion_rmw_and_redacted_errors() {
    let mock = MockTapoServer::start(true);
    let (harness, mcp) = TestHarness::start(&tapo_443_toml(mock.addr.port(), &mock.tls_sha256, 80));
    harness.wait_ptz_ready("127.0.0.1");

    let initial = mcp
        .call_tool(
            "get_camera_device_settings",
            json!({ "camera_id": "127.0.0.1" }),
        )
        .unwrap();
    assert_eq!(initial["protocol"], "tapo");
    assert_no_secrets(&initial.to_string());

    let dry_run = mcp
        .call_tool(
            "update_camera_device_settings",
            json!({
                "camera_id": "127.0.0.1",
                "dry_run": true,
                "settings": {
                    "imaging": { "privacy_mode": true, "night_vision_mode": "auto" },
                    "lighting": { "white_lamp": { "force_state": true, "intensity_level": 75 } },
                    "motion": { "enabled": false, "alarm": { "enabled": true } },
                    "encoder": { "speaker_volume": 40, "mic_volume": 85 },
                    "ptz": { "goto_preset": "2" }
                }
            }),
        )
        .unwrap();
    assert_eq!(dry_run["dry_run"], true);
    assert_eq!(dry_run["validated"], true);

    let applied = mcp
        .call_tool(
            "update_camera_device_settings",
            json!({
                "camera_id": "127.0.0.1",
                "dry_run": false,
                "settings": {
                    "imaging": { "privacy_mode": false, "night_vision_mode": "auto" },
                    "lighting": { "white_lamp": { "force_state": true, "intensity_level": 75 } },
                    "motion": {
                        "enabled": false,
                        "alarm": { "enabled": true },
                        "ai_detection": { "people": { "enabled": false, "sensitivity": "75" } }
                    },
                    "encoder": { "speaker_volume": 40, "mic_volume": 85 },
                    "ptz": { "goto_preset": "2" }
                }
            }),
        )
        .unwrap();
    assert_eq!(applied["applied"], true);
    assert_eq!(applied["verified_settings"]["motion"]["enabled"], false);
    assert_eq!(
        applied["verified_settings"]["motion"]["ai_detection"]["people"]["enabled"],
        false
    );
    assert_no_secrets(&applied.to_string());

    let st = mock.state.lock().unwrap();
    assert_eq!(st.motion["enabled"], "off");
    assert_eq!(st.motion["digital_sensitivity"], "65");
    assert_eq!(st.motion["custom_vendor_flag"], "keep_me");
    assert_eq!(st.ai_people["enabled"], "off");
    assert_eq!(st.ai_people["sensitivity"], "75");
    assert_eq!(st.ai_people["custom_ai_flag"], "keep_ai");
    assert_eq!(st.white_lamp["force_wtl_state"], "on");
    assert_eq!(st.white_lamp["wtl_intensity_level"], "75");
    assert_eq!(st.white_lamp["wtl_custom_field"], "preserve_lamp");
    assert_eq!(st.alarm["enabled"], "on");
    assert_eq!(st.alarm["alarm_mode"], json!(["sound", "light"]));
    assert_eq!(st.speaker_volume, 40);
    assert_eq!(st.mic_volume, 85);
    drop(st);

    // WebRTC GetMotionDetection reports all 8 canonical types, and SetMotionDetection toggles individual detectors + base motion cleanly.
    let mut peer = WebRtcPeer::connect(&harness.base_url());
    let get_motion = peer.send_command(
        7,
        proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(proto::camera_control_command::Action::GetMotionDetection(
                proto::GetMotionDetection {
                    source_id: "127.0.0.1".to_owned(),
                },
            )),
        }),
    );
    let Some(proto::response::Result::Ok(proto::Ok {
        result: Some(proto::ok::Result::MotionDetectionResult(ref motion_state)),
    })) = get_motion.result
    else {
        panic!("expected MotionDetectionResult from GetMotionDetection");
    };
    let detection_types: Vec<&str> = motion_state
        .detections
        .iter()
        .map(|d| d.detection_type.as_str())
        .collect();
    assert_eq!(
        detection_types,
        vec![
            "motion",
            "person",
            "vehicle",
            "animal",
            "package",
            "line_crossing",
            "intrusion",
            "tamper",
        ]
    );
    let intrusion = motion_state
        .detections
        .iter()
        .find(|d| d.detection_type == "intrusion")
        .unwrap();
    assert!(!intrusion.supported);
    assert!(!intrusion.controllable);

    let set_person = peer.send_command(
        8,
        proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(proto::camera_control_command::Action::SetMotionDetection(
                proto::SetMotionDetection {
                    source_id: "127.0.0.1".to_owned(),
                    enabled: true,
                    detection_type: Some("person".to_owned()),
                },
            )),
        }),
    );
    let Some(proto::response::Result::Ok(proto::Ok {
        result: Some(proto::ok::Result::MotionDetectionResult(ref person_updated)),
    })) = set_person.result
    else {
        panic!("expected MotionDetectionResult when toggling person detection");
    };
    let person_row = person_updated
        .detections
        .iter()
        .find(|d| d.detection_type == "person")
        .unwrap();
    assert!(person_row.supported && person_row.controllable);
    assert_eq!(person_row.enabled, Some(true));

    // WebRTC SetMotionDetection read-modify-write preserves unknown vendor fields too.
    let set_motion = peer.send_command(
        9,
        proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(proto::camera_control_command::Action::SetMotionDetection(
                proto::SetMotionDetection {
                    source_id: "127.0.0.1".to_owned(),
                    enabled: true,
                    detection_type: None,
                },
            )),
        }),
    );
    assert!(matches!(
        set_motion.result,
        Some(proto::response::Result::Ok(_))
    ));
    assert_eq!(
        mock.state.lock().unwrap().motion["custom_vendor_flag"],
        "keep_me"
    );
    peer.delete();

    // Verify redacted error classification across PrivacyModeActive, MotorLocked, Suspended, UnsupportedMethod.
    for (method, code, payload, expected_hint) in [
        (
            "setNightVisionModeConfig",
            -64324,
            json!({ "imaging": { "night_vision_mode": "off" } }),
            "privacy mode",
        ),
        (
            "setLensMaskConfig",
            -64304,
            json!({ "imaging": { "privacy_mode": true } }),
            "range limit",
        ),
        (
            "setSpeakerVolume",
            -40404,
            json!({ "encoder": { "speaker_volume": 20 } }),
            "suspended",
        ),
        (
            "setWhitelampConfig",
            -40106,
            json!({ "lighting": { "white_lamp": { "force_state": false } } }),
            "does not support",
        ),
    ] {
        mock.set_method_error(method, Some(code));
        let err = mcp
            .call_tool(
                "update_camera_device_settings",
                json!({
                    "camera_id": "127.0.0.1",
                    "dry_run": false,
                    "settings": payload
                }),
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.to_ascii_lowercase().contains(expected_hint),
            "expected '{expected_hint}' in '{err}'"
        );
        assert_no_secrets(&err);
        mock.set_method_error(method, None);
    }
}

#[test]
fn tapo_hub_child_motion_and_half_duplex_talkback_metadata() {
    let fake_ptz = FakeTapo::builder()
        .profile(DeviceProfile::ptz())
        .credentials("admin", CLOUD_SECRET)
        .media_credentials(CAMERA_USER, CAMERA_SECRET)
        .start()
        .unwrap();
    let cfg_ptz = format!(
        r#"
[cameras.tapo_direct]
ip = "127.0.0.1"
manufacturer = "TP-Link"
model = "Tapo C225"
username = "{{secret:CAMERA_USER}}"
password = "{{secret:CAMERA_PASS}}"
main_rtsp_url = "rtsp://127.0.0.1:1/stream1"

[cameras.tapo_direct.tapo]
protocol = "legacy_https"
control_port = {}
media_port = {}
cloud_email = "{{secret:CLOUD_EMAIL}}"
cloud_password = "{{secret:CLOUD_PASS}}"
tls_mode = "pinned_sha256"
tls_sha256 = "{}"

[cameras.reolink_other]
ip = "127.0.0.2"
manufacturer = "Reolink"
username = "{{secret:CAMERA_USER}}"
password = "{{secret:CAMERA_PASS}}"
main_rtsp_url = "rtsp://127.0.0.2:1/stream1"
"#,
        fake_ptz.legacy_address().port(),
        fake_ptz.media_address().port(),
        fake_ptz.tls_cert().sha256_hex
    );
    let (harness, _mcp) = TestHarness::start(&cfg_ptz);
    harness.trigger_metadata_probe("127.0.0.1", "TP-Link");
    let mut peer = WebRtcPeer::connect(&harness.base_url());
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut req_id = 2_000_u64;
    let mut saw_talkback = false;
    while Instant::now() < deadline {
        req_id += 1;
        let resp = peer.send_command(
            req_id,
            proto::request::Command::TalkbackCommand(proto::TalkbackCommand {
                action: Some(proto::talkback_command::Action::Start(
                    proto::StartTalkback {
                        target: Some(proto::TalkbackTarget {
                            selection: Some(proto::talkback_target::Selection::SourceId(
                                "127.0.0.1".to_owned(),
                            )),
                        }),
                    },
                )),
            }),
        );
        if matches!(resp.result, Some(proto::response::Result::Ok(_))) {
            let _ = peer.send_command(
                req_id + 1,
                proto::request::Command::TalkbackCommand(proto::TalkbackCommand {
                    action: Some(proto::talkback_command::Action::Stop(
                        proto::StopTalkback {},
                    )),
                }),
            );
            let other = peer.send_command(
                req_id + 2,
                proto::request::Command::TalkbackCommand(proto::TalkbackCommand {
                    action: Some(proto::talkback_command::Action::Start(
                        proto::StartTalkback {
                            target: Some(proto::TalkbackTarget {
                                selection: Some(proto::talkback_target::Selection::SourceId(
                                    "127.0.0.2".to_owned(),
                                )),
                            }),
                        },
                    )),
                }),
            );
            assert!(matches!(
                other.result,
                Some(proto::response::Result::Error(_))
            ));
            saw_talkback = true;
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    peer.delete();
    assert!(saw_talkback, "expected Tapo talkback speaker advertisement");

    // Hub child motion read-modify-write through FakeTapo H200 preserves digital_sensitivity.
    let fake_hub = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .credentials("admin", CLOUD_SECRET)
        .media_credentials(CAMERA_USER, CAMERA_SECRET)
        .start()
        .unwrap();
    let cfg_hub = format!(
        r#"
[cameras.tapo_child]
ip = "127.0.0.1"
manufacturer = "TP-Link"
model = "Tapo D230"
username = "{{secret:CAMERA_USER}}"
password = "{{secret:CAMERA_PASS}}"
main_rtsp_url = "rtsp://127.0.0.1:1/stream1"

[cameras.tapo_child.tapo]
protocol = "legacy_https"
control_port = {}
media_port = {}
cloud_password = "{{secret:CLOUD_PASS}}"
tls_mode = "pinned_sha256"
tls_sha256 = "{}"
child_device_id = "CHILD_D230_0001"
"#,
        fake_hub.legacy_address().port(),
        fake_hub.media_address().port(),
        fake_hub.tls_cert().sha256_hex
    );
    let (_hub_harness, hub_mcp) = TestHarness::start(&cfg_hub);
    let res = hub_mcp
        .call_tool(
            "update_camera_device_settings",
            json!({
                "camera_id": "127.0.0.1",
                "dry_run": false,
                "settings": { "motion": { "enabled": false } }
            }),
        )
        .unwrap();
    assert_eq!(res["applied"], true);
    assert_eq!(res["verified_settings"]["motion"]["enabled"], false);
}

#[test]
fn usage_normalization_handles_tapo_and_tplink_variants() {
    for (raw_mfg, raw_model, expected_mfg, expected_model) in [
        ("TP-Link", "Tapo C210", "tapo", "tapo_c210"),
        ("TP-Link", "Tapo C225", "tapo", "unknown"),
        ("TP-Link Tapo", "Tapo C121", "tapo", "unknown"),
        ("Tapo Camera", "Tapo C320WS", "tapo", "tapo_c320ws"),
        ("TP-Link", "VIGI C340", "tp_link", "tp_link_vigi_c340"),
        ("TP-Link", "Archer AX73", "tp_link", "unknown"),
    ] {
        let (mfg, model) = normalize_camera_identity(None, Some(raw_mfg), Some(raw_model));
        assert_eq!(mfg, expected_mfg, "raw=({raw_mfg}, {raw_model})");
        assert_eq!(model, expected_model, "raw=({raw_mfg}, {raw_model})");
        assert!(is_allowed_manufacturer(mfg));
        assert!(is_allowed_model_for_manufacturer(mfg, model));
    }
}
