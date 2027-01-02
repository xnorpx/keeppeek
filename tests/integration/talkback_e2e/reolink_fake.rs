use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use reo_proto::{
    COMMAND_LOGIN, COMMAND_PING, COMMAND_PREVIEW_STOP, COMMAND_START_MOTION_ALARM, COMMAND_STREAM,
    COMMAND_TALK, COMMAND_TALK_CAPABILITIES, COMMAND_TALK_CONFIG, COMMAND_TALK_RESET,
    CameraIdentity, MAX_XML_BODY, PacketHeader,
    auth::{self, EncryptionMode},
    encryption,
    magic::{BC_CLASS_LEGACY, BC_CLASS_MODERN_EXT, HEADER_LEN_EXTENDED, make_status},
    media::{MEDIA_MAGIC_IFRAME_BASE, MEDIA_MAGIC_INFO_V1},
    stream::StreamType,
};
use rouille::{Request, Response, Server};
use serde_json::{Value, json};

const NONCE: &str = "TALKBACK_E2E_NONCE";
const EXTERNAL_STREAM_HANDLE: u32 = 512;
const TALK_PACKETS_MAX: usize = 512;

#[derive(Clone, Copy, Debug)]
pub struct ReolinkTalkProfile {
    pub duplex: &'static str,
    pub sample_rate_hz: u32,
    pub length_per_encoder: u32,
}

impl ReolinkTalkProfile {
    pub const FULL_DUPLEX_16K: Self = Self {
        duplex: "fullDuplex",
        sample_rate_hz: 16_000,
        length_per_encoder: 640,
    };

    pub const HALF_DUPLEX_8K: Self = Self {
        duplex: "halfDuplex",
        sample_rate_hz: 8_000,
        length_per_encoder: 320,
    };
}

#[derive(Default)]
struct SharedTalkState {
    talk_packets: Vec<Vec<u8>>,
    reset_count: u32,
    configured_count: u32,
}

pub struct FakeReolinkDevice {
    baichuan_port: u16,
    http_port: u16,
    stop: Arc<AtomicBool>,
    http_stop: std::sync::mpsc::Sender<()>,
    baichuan_thread: Option<JoinHandle<()>>,
    http_thread: Option<JoinHandle<()>>,
    shared: Arc<Mutex<SharedTalkState>>,
}

impl FakeReolinkDevice {
    pub fn start(username: &str, password: &str, profile: ReolinkTalkProfile) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let baichuan_port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let shared = Arc::new(Mutex::new(SharedTalkState::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let bc_stop = Arc::clone(&stop);
        let bc_shared = Arc::clone(&shared);
        let bc_user = username.to_owned();
        let bc_pass = password.to_owned();
        let baichuan_thread = thread::spawn(move || {
            serve_baichuan(listener, &bc_stop, &bc_user, &bc_pass, profile, &bc_shared);
        });

        let http_user = username.to_owned();
        let http_pass = password.to_owned();
        let server = Server::new((Ipv4Addr::LOCALHOST, 0), move |req| {
            handle_http(req, &http_user, &http_pass)
        })
        .unwrap();
        let http_port = server.server_addr().port();
        let (http_thread, http_stop) = server.stoppable();

        Self {
            baichuan_port,
            http_port,
            stop,
            http_stop,
            baichuan_thread: Some(baichuan_thread),
            http_thread: Some(http_thread),
            shared,
        }
    }

    pub const fn baichuan_port(&self) -> u16 {
        self.baichuan_port
    }

    pub const fn http_port(&self) -> u16 {
        self.http_port
    }

    pub fn talk_packets(&self) -> Vec<Vec<u8>> {
        self.shared.lock().unwrap().talk_packets.clone()
    }

    pub fn clear_talk_capture(&self) {
        let mut state = self.shared.lock().unwrap();
        state.talk_packets.clear();
        state.reset_count = 0;
    }

    pub fn wait_for_talk_packets(&self, minimum: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.shared.lock().unwrap().talk_packets.len() >= minimum {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        self.shared.lock().unwrap().talk_packets.len() >= minimum
    }

    pub fn wait_for_reset(&self, minimum: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.shared.lock().unwrap().reset_count >= minimum {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        self.shared.lock().unwrap().reset_count >= minimum
    }
}

impl Drop for FakeReolinkDevice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.http_stop.send(());
        if let Some(handle) = self.http_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.baichuan_thread.take() {
            let _ = handle.join();
        }
    }
}

fn handle_http(request: &Request, username: &str, password: &str) -> Response {
    let command = request.get_param("cmd").unwrap_or_default();
    let payload = request.data().map_or(Value::Null, |mut body| {
        let mut text = String::new();
        let _ = body.read_to_string(&mut text);
        serde_json::from_str(&text).unwrap_or(Value::Null)
    });
    let value = match command.as_str() {
        "Login" => {
            let user = payload
                .as_array()
                .and_then(|arr| arr.first())
                .and_then(|r| r.get("param"))
                .and_then(|p| p.get("User"));
            let ok = user.and_then(|u| u.get("userName")).and_then(Value::as_str) == Some(username)
                && user.and_then(|u| u.get("password")).and_then(Value::as_str) == Some(password);
            if !ok {
                return Response::json(&json!([{
                    "cmd": command,
                    "code": 1,
                    "error": { "detail": "invalid credentials", "rspCode": 1 }
                }]));
            }
            json!({ "Token": { "name": "fake-reo-token" } })
        }
        "GetDevInfo" => json!({
            "DevInfo": {
                "model": "RLC-811A-Fake",
                "firmVer": "fake-reo-1.0",
                "serial": "FAKE-REO-TB-0001",
                "hardVer": "fake-hw"
            }
        }),
        "GetEnc" => json!({
            "Enc": {
                "channel": 0,
                "audio": 1,
                "mainStream": {
                    "bitRate": 4096,
                    "frameRate": 15,
                    "gop": 30,
                    "height": 360,
                    "width": 640,
                    "profile": "High",
                    "vType": "h264"
                },
                "subStream": {
                    "bitRate": 512,
                    "frameRate": 15,
                    "gop": 30,
                    "height": 360,
                    "width": 640,
                    "profile": "High",
                    "vType": "h264"
                }
            }
        }),
        "GetAbility" => json!({
            "Ability": {
                "alarm": { "permit": 1 },
                "record": { "permit": 1 },
                "abilityChn": [{
                    "audioCfg": { "permit": 1 },
                    "talkCfg": { "permit": 1 },
                    "alarm": { "permit": 1 }
                }]
            }
        }),
        "Logout" => json!({}),
        _ => json!({}),
    };
    Response::json(&json!([{ "cmd": command, "code": 0, "value": value }]))
}

fn serve_baichuan(
    listener: TcpListener,
    stop: &Arc<AtomicBool>,
    username: &str,
    password: &str,
    profile: ReolinkTalkProfile,
    shared: &Arc<Mutex<SharedTalkState>>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        workers.retain(|w| !w.is_finished());
        match listener.accept() {
            Ok((stream, _)) => {
                let s = Arc::clone(stop);
                let sh = Arc::clone(shared);
                let u = username.to_owned();
                let p = password.to_owned();
                workers.push(thread::spawn(move || {
                    let _ = serve_conn(stream, &s, &u, &p, profile, &sh);
                }));
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    for worker in workers {
        let _ = worker.join();
    }
}

fn serve_conn(
    mut stream: TcpStream,
    stop: &AtomicBool,
    username: &str,
    password: &str,
    profile: ReolinkTalkProfile,
    shared: &Arc<Mutex<SharedTalkState>>,
) -> anyhow::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let mut conn = BaichuanConn::new(username, password, profile, Arc::clone(shared));
    let mut buf = [0_u8; 64 * 1024];
    while !stop.load(Ordering::Acquire) {
        match stream.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => conn.receive(&buf[..n])?,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.into()),
        }
        conn.emit_video_if_due(Instant::now())?;
        conn.flush(&mut stream)?;
    }
    Ok(())
}

struct BaichuanConn {
    username: String,
    password: String,
    profile: ReolinkTalkProfile,
    shared: Arc<Mutex<SharedTalkState>>,
    authenticated: bool,
    input: Vec<u8>,
    outbox: VecDeque<Vec<u8>>,
    main_active: bool,
    main_offset: u32,
    metadata_sent: bool,
    next_frame_at: Instant,
    talk_channel: Option<u8>,
}

impl BaichuanConn {
    fn new(
        username: &str,
        password: &str,
        profile: ReolinkTalkProfile,
        shared: Arc<Mutex<SharedTalkState>>,
    ) -> Self {
        Self {
            username: username.to_owned(),
            password: password.to_owned(),
            profile,
            shared,
            authenticated: false,
            input: Vec::new(),
            outbox: VecDeque::new(),
            main_active: false,
            main_offset: 0,
            metadata_sent: false,
            next_frame_at: Instant::now(),
            talk_channel: None,
        }
    }

    fn receive(&mut self, data: &[u8]) -> anyhow::Result<()> {
        self.input.extend_from_slice(data);
        loop {
            let (header, header_len) = match PacketHeader::parse(&self.input) {
                Ok(parsed) => parsed,
                Err(reo_proto::BcError::Incomplete) => return Ok(()),
                Err(err) => anyhow::bail!("{err}"),
            };
            let total = header_len + header.body_len as usize;
            if self.input.len() < total {
                return Ok(());
            }
            let body = self.input[header_len..total].to_vec();
            self.input.drain(..total);
            self.handle(header, &body)?;
        }
    }

    fn handle(&mut self, header: PacketHeader, body: &[u8]) -> anyhow::Result<()> {
        let ch = (header.encryption_offset & 0xff) as u8;
        match header.msg_id {
            COMMAND_LOGIN => self.handle_login(header, body),
            COMMAND_PING => self.queue_packet(
                COMMAND_PING,
                &[],
                make_status(BC_CLASS_MODERN_EXT, 200),
                header.encryption_offset,
                Some(0),
            ),
            COMMAND_STREAM if header.is_modern() && self.authenticated => {
                self.handle_stream(header, ch)
            }
            COMMAND_PREVIEW_STOP if header.is_modern() => {
                if body
                    .windows(b"<handle>512</handle>".len())
                    .any(|w| w == b"<handle>512</handle>")
                {
                    self.talk_channel = None;
                }
                Ok(())
            }
            COMMAND_TALK_CAPABILITIES if header.is_modern() => {
                let p = self.profile;
                let xml = format!(
                    "<body><TalkAbility version=\"1.1\"><duplexList><duplex>{}</duplex></duplexList><audioStreamModeList><audioStreamMode>speaker</audioStreamMode></audioStreamModeList><audioConfigList><audioConfig><audioType>adpcm</audioType><sampleRate>{}</sampleRate><samplePrecision>16</samplePrecision><lengthPerEncoder>{}</lengthPerEncoder><soundTrack>mono</soundTrack></audioConfig></audioConfigList></TalkAbility></body>",
                    p.duplex, p.sample_rate_hz, p.length_per_encoder
                );
                self.queue_talk_xml(
                    COMMAND_TALK_CAPABILITIES,
                    ch,
                    header.encryption_offset,
                    &xml,
                )
            }
            COMMAND_TALK_CONFIG if header.is_modern() => {
                self.shared.lock().unwrap().configured_count += 1;
                self.queue_talk_xml(
                    COMMAND_TALK_CONFIG,
                    ch,
                    header.encryption_offset,
                    "<body><TalkConfig/></body>",
                )
            }
            COMMAND_TALK if header.is_modern() => {
                let mut state = self.shared.lock().unwrap();
                if state.talk_packets.len() < TALK_PACKETS_MAX {
                    let ext_len = header.extension.unwrap_or(0) as usize;
                    let payload = body.get(ext_len..).unwrap_or(body).to_vec();
                    state.talk_packets.push(payload);
                }
                Ok(())
            }
            COMMAND_TALK_RESET if header.is_modern() => {
                self.talk_channel = None;
                self.shared.lock().unwrap().reset_count += 1;
                self.queue_talk_xml(COMMAND_TALK_RESET, ch, header.encryption_offset, "<body/>")
            }
            COMMAND_START_MOTION_ALARM if header.is_modern() && self.authenticated => self
                .queue_packet(
                    COMMAND_START_MOTION_ALARM,
                    b"<body></body>",
                    make_status(BC_CLASS_MODERN_EXT, 0),
                    header.encryption_offset,
                    Some(0),
                ),
            msg_id if header.is_modern() => self.queue_packet(
                msg_id,
                b"<body></body>",
                make_status(BC_CLASS_MODERN_EXT, 0),
                header.encryption_offset,
                Some(0),
            ),
            _ => Ok(()),
        }
    }

    fn handle_login(&mut self, header: PacketHeader, body: &[u8]) -> anyhow::Result<()> {
        if header.is_binary() && body.is_empty() {
            let mut xml = [0_u8; MAX_XML_BODY];
            let len = auth::build_nonce_response(NONCE, EncryptionMode::None, &mut xml)?;
            encryption::bc_xor(&mut xml[..len], 0);
            return self.queue_packet(
                COMMAND_LOGIN,
                &xml[..len],
                make_status(BC_CLASS_LEGACY, 0xDD00),
                0,
                None,
            );
        }
        let mut decrypted = body.to_vec();
        encryption::bc_xor(&mut decrypted, 0);
        let (user_hash, pass_hash) = auth::parse_modern_login(&decrypted)?;
        anyhow::ensure!(
            auth::validate_credentials(
                NONCE,
                &self.username,
                &self.password,
                user_hash.as_str(),
                pass_hash.as_str()
            ),
            "invalid Baichuan test credentials"
        );
        let mut identity = CameraIdentity::default();
        identity.model.push_str("RLC-811A-Fake");
        identity.serial.push_str("FAKE-REO-TB-0001");
        identity.firmware.push_str("fake-reo-1.0");
        identity.channel_count = 1;
        let mut xml = [0_u8; MAX_XML_BODY];
        let len = auth::build_login_confirmation(1, &identity, &mut xml)?;
        encryption::bc_xor(&mut xml[..len], 0);
        self.authenticated = true;
        self.queue_packet(
            COMMAND_LOGIN,
            &xml[..len],
            make_status(BC_CLASS_MODERN_EXT, 0),
            0,
            Some(0),
        )
    }

    fn handle_stream(&mut self, header: PacketHeader, ch: u8) -> anyhow::Result<()> {
        let stream_type = StreamType::from_wire_id(((header.encryption_offset >> 8) & 0xff) as u8)
            .ok_or_else(|| anyhow::anyhow!("unknown stream type"))?;
        let (handle, name) = match stream_type {
            StreamType::Main => {
                self.main_active = true;
                self.main_offset = header.encryption_offset;
                self.next_frame_at = Instant::now();
                (0_u32, "mainStream")
            }
            StreamType::Sub => (256_u32, "subStream"),
            StreamType::Extern => {
                self.talk_channel = Some(ch);
                (EXTERNAL_STREAM_HANDLE, "externStream")
            }
        };
        let body = format!(
            "<body><Preview version=\"1.1\"><channelId>{ch}</channelId><handle>{handle}</handle><streamType>{name}</streamType></Preview></body>"
        );
        self.queue_packet(
            COMMAND_STREAM,
            body.as_bytes(),
            make_status(BC_CLASS_MODERN_EXT, 0),
            header.encryption_offset,
            Some(0),
        )
    }

    fn emit_video_if_due(&mut self, now: Instant) -> anyhow::Result<()> {
        if !self.main_active || now < self.next_frame_at {
            return Ok(());
        }
        let mut payload = Vec::new();
        if !self.metadata_sent {
            self.metadata_sent = true;
            payload.extend_from_slice(&MEDIA_MAGIC_INFO_V1.to_le_bytes());
            payload.extend_from_slice(&30_u32.to_le_bytes());
            payload.extend_from_slice(&640_u32.to_le_bytes());
            payload.extend_from_slice(&360_u32.to_le_bytes());
            payload.push(0);
            payload.push(15);
            payload.extend_from_slice(&[26, 1, 1, 0, 0, 0, 26, 1, 1, 0, 0, 0]);
            payload.resize((payload.len() + 7) & !7, 0);
        }
        // Minimal Annex-B SPS + PPS + IDR slice so ReolinkLoop marks Main stream healthy.
        const H264_IDR: &[u8] = &[
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0x95, 0xa8, 0x28, 0x0f, 0x64, 0, 0, 0, 1, 0x68,
            0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0,
        ];
        payload.extend_from_slice(&MEDIA_MAGIC_IFRAME_BASE.to_le_bytes());
        payload.extend_from_slice(b"H264");
        payload.extend_from_slice(&(H264_IDR.len() as u32).to_le_bytes());
        payload.extend_from_slice(&0_u32.to_le_bytes());
        payload.extend_from_slice(&0_u32.to_le_bytes());
        payload.extend_from_slice(&0_u32.to_le_bytes());
        payload.extend_from_slice(H264_IDR);
        payload.resize((payload.len() + 7) & !7, 0);
        self.next_frame_at = now + Duration::from_millis(66);
        self.queue_packet(
            COMMAND_STREAM,
            &payload,
            make_status(BC_CLASS_LEGACY, 0),
            self.main_offset,
            None,
        )
    }

    fn queue_talk_xml(
        &mut self,
        msg_id: u32,
        channel: u8,
        encryption_offset: u32,
        body: &str,
    ) -> anyhow::Result<()> {
        let ext =
            format!("<Extension version=\"1.1\"><channelId>{channel}</channelId></Extension>");
        let mut payload = ext.as_bytes().to_vec();
        payload.extend_from_slice(body.as_bytes());
        self.queue_packet(
            msg_id,
            &payload,
            make_status(BC_CLASS_MODERN_EXT, 0),
            encryption_offset,
            Some(ext.len() as u32),
        )
    }

    fn queue_packet(
        &mut self,
        msg_id: u32,
        body: &[u8],
        status_class: u32,
        encryption_offset: u32,
        extension: Option<u32>,
    ) -> anyhow::Result<()> {
        let header = PacketHeader {
            msg_id,
            body_len: u32::try_from(body.len())?,
            encryption_offset,
            status_class,
            extension,
        };
        let mut hdr = [0_u8; HEADER_LEN_EXTENDED];
        let hdr_len = header.serialize(&mut hdr);
        let mut pkt = Vec::with_capacity(hdr_len + body.len());
        pkt.extend_from_slice(&hdr[..hdr_len]);
        pkt.extend_from_slice(body);
        self.outbox.push_back(pkt);
        Ok(())
    }

    fn flush(&mut self, stream: &mut TcpStream) -> anyhow::Result<()> {
        while let Some(pkt) = self.outbox.pop_front() {
            stream.write_all(&pkt)?;
        }
        stream.flush()?;
        Ok(())
    }
}

pub fn decode_reolink_adpcm_packets(packets: &[Vec<u8>]) -> Vec<i16> {
    const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
    const IMA_STEP_TABLE: [i16; 89] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878,
        2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845,
        8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086,
        29794, 32767,
    ];
    let mut samples = Vec::new();
    for packet in packets {
        assert!(packet.len() >= 16, "ADPCM talk packet too short");
        assert_eq!(
            &packet[..4],
            &reo_proto::media::MEDIA_MAGIC_ADPCM.to_le_bytes(),
            "missing Reolink ADPCM magic"
        );
        let payload_len = u16::from_le_bytes([packet[4], packet[5]]) as usize;
        assert!(payload_len >= 8, "invalid ADPCM payload length");
        let adpcm_len = payload_len - 4;
        let adpcm = &packet[12..12 + adpcm_len];
        let mut predictor = i32::from(i16::from_le_bytes([adpcm[0], adpcm[1]]));
        let mut index = i32::from(adpcm[2]).clamp(0, 88);
        for &byte in &adpcm[4..] {
            for nibble in [(byte >> 4) & 0x0f, byte & 0x0f] {
                let step = i32::from(IMA_STEP_TABLE[index as usize]);
                let mut diff = step >> 3;
                if nibble & 4 != 0 {
                    diff += step;
                }
                if nibble & 2 != 0 {
                    diff += step >> 1;
                }
                if nibble & 1 != 0 {
                    diff += step >> 2;
                }
                if nibble & 8 != 0 {
                    predictor -= diff;
                } else {
                    predictor += diff;
                }
                predictor = predictor.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
                index = (index + i32::from(IMA_INDEX_TABLE[usize::from(nibble)])).clamp(0, 88);
                samples.push(predictor as i16);
            }
        }
    }
    samples
}
