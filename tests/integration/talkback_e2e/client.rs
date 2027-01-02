use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use keeppeek::{
    api::{CreateRequest, CreateResponse, DeleteRequest, SdpOffer, proto},
    config,
    keeppeek::KeepPeekLoop,
    mcp::stdio::McpHttpClient,
    runtime::Router,
    server::{ServerState, serve_with_state_on_listener},
    shutdown::Shutdown,
    storage::{RecordingDemand, StorageConfig},
    webrtc::{
        WebRtc,
        audio::{AudioCodec as WebRtcAudioCodec, encode_g711},
    },
};
use prost::Message;
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    change::SdpAnswer,
    channel::{ChannelConfig, ChannelId, Reliability},
    format::Codec,
    media::{Direction, Frequency, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive},
};

pub const CAMERA_USER: &str = "admin";
pub const CAMERA_PASS: &str = "KEEPPEEK-TALKBACK-TEST-7741";
pub const ACCESS_KEY: &str = "550e8400-e29b-41d4-a716-446655440095";
pub const FRAME_SAMPLES_8K_20MS: usize = 160;
const TONE_HZ: f64 = 1_000.0;
const SAMPLE_RATE_8K: f64 = 8_000.0;
const TONE_AMPLITUDE: f64 = 18_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientAudioOffer {
    BrowserDefault,
    PcmaOnly,
    PcmuOnly,
    OpusOnly,
}

impl ClientAudioOffer {
    pub const fn expected_talkback_codecs(self) -> &'static [Codec] {
        match self {
            Self::BrowserDefault => &[Codec::PCMA, Codec::PCMU],
            Self::PcmaOnly => &[Codec::PCMA],
            Self::PcmuOnly => &[Codec::PCMU],
            Self::OpusOnly => &[Codec::Opus],
        }
    }

    pub const fn preferred_send_codec(self) -> Codec {
        match self {
            Self::BrowserDefault | Self::PcmaOnly => Codec::PCMA,
            Self::PcmuOnly => Codec::PCMU,
            Self::OpusOnly => Codec::Opus,
        }
    }
}

pub struct TalkbackTestServer {
    addr: SocketAddr,
    shutdown: Shutdown,
    dir: PathBuf,
    server_thread: Option<JoinHandle<()>>,
    router_thread: Option<JoinHandle<()>>,
    keeppeek_thread: Option<JoinHandle<()>>,
}

impl TalkbackTestServer {
    pub fn start(baichuan_port: Option<u16>) -> (Self, McpHttpClient) {
        let dir = std::env::temp_dir().join(format!("talkback-e2e-test-{}", uuid::Uuid::new_v4()));
        let config_path = write_config(&dir);
        let mut cfg = config::load_config(&config_path).unwrap();
        cfg.mcp.enabled = true;
        cfg.mcp.allow_writes = true;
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
        if let Some(port) = baichuan_port {
            keeppeek.set_baichuan_port_for_test(port);
        }
        keeppeek.set_live(webrtc.live());
        keeppeek.set_status_sender(router_tx.clone());
        let keeppeek_control = keeppeek.control();
        let keeppeek_thread = thread::spawn(move || keeppeek.run());

        let logging = shared_logging(&config_path);
        let mut state = ServerState::new(
            &cfg,
            &cameras,
            &HashMap::new(),
            &storage,
            RecordingDemand::new(Duration::from_secs(5)),
            webrtc,
        )
        .with_camera_config_path(config_path)
        .with_camera_runtime(keeppeek_control)
        .with_logging(logging);
        if let Some(port) = baichuan_port {
            state = state.with_baichuan_port_for_test(port);
        }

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
        wait_for_health(&mcp);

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

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TalkbackTestServer {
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

fn shared_logging(config_path: &Path) -> keeppeek::logging::LoggingService {
    static LOGGING: OnceLock<keeppeek::logging::LoggingService> = OnceLock::new();
    LOGGING
        .get_or_init(|| keeppeek::logging::initialize_global_logging(config_path).unwrap())
        .clone()
}

fn write_config(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let config_path = dir.join("config.toml");
    let secrets_path = dir.join("secrets.toml");
    std::fs::write(
        &secrets_path,
        format!(
            "KEEPPEEK_ACCESS_KEY = \"{ACCESS_KEY}\"\nCAMERA_USER = \"{CAMERA_USER}\"\nCAMERA_PASS = \"{CAMERA_PASS}\"\n"
        ),
    )
    .unwrap();
    std::fs::write(
        &config_path,
        r#"
host = "127.0.0.1"
port = 0
access_key = "{secret:KEEPPEEK_ACCESS_KEY}"

[access]
local_networks = []
require_secure_remote = false

[mcp]
enabled = true
allow_writes = true
"#,
    )
    .unwrap();
    config_path
}

fn wait_for_health(mcp: &McpHttpClient) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mcp.call_tool("get_server_health", json!({})).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("KeepPeek test server did not become healthy");
}

pub fn upsert_camera(mcp: &McpHttpClient, mut params: serde_json::Map<String, Value>) {
    let rev = mcp.call_tool("get_configuration", json!({})).unwrap()["configuration_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    params.insert("action".to_owned(), json!("upsert"));
    params.insert("ip".to_owned(), json!("127.0.0.1"));
    params.insert("expected_configuration_revision".to_owned(), json!(rev));
    params
        .entry("username")
        .or_insert_with(|| json!("{secret:CAMERA_USER}"));
    params
        .entry("password")
        .or_insert_with(|| json!("{secret:CAMERA_PASS}"));
    mcp.call_tool("manage_camera", Value::Object(params))
        .unwrap();
}

pub fn wait_for_camera_model(mcp: &McpHttpClient, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let health = mcp.call_tool("get_server_health", json!({})).unwrap();
        if let Some(cameras) = health["cameras"].as_array()
            && let Some(cam) = cameras.iter().find(|c| c["id"] == "127.0.0.1")
            && cam["model"].as_str().is_some_and(|m| !m.is_empty())
        {
            return cam.clone();
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("camera identification did not populate model before deadline");
}

pub fn wait_for_main_stream_connected(mcp: &McpHttpClient, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let health = mcp.call_tool("get_server_health", json!({})).unwrap();
        if let Some(cameras) = health["cameras"].as_array()
            && let Some(cam) = cameras.iter().find(|c| c["id"] == "127.0.0.1")
            && (cam["dimensions"]["transport_connected"] == json!(true)
                || cam["dimensions"]["connected_video_streams"]
                    .as_u64()
                    .is_some_and(|n| n > 0))
        {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("camera main video stream did not connect before deadline");
}

pub fn wait_for_mcp_talkback_resolved(mcp: &McpHttpClient, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let health = mcp.call_tool("get_server_health", json!({})).unwrap();
        if let Some(cameras) = health["cameras"].as_array()
            && let Some(cam) = cameras.iter().find(|c| c["id"] == "127.0.0.1")
            && let Some(status) = cam["talkback"]["status"].as_str()
            && status != "pending"
        {
            return cam["talkback"].clone();
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("camera talkback evaluation stayed pending until deadline");
}

pub struct TalkbackPeer {
    base_url: String,
    session_id: String,
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    control_channel: Option<ChannelId>,
    talkback_mid: Mid,
    recv_audio_mid: Option<Mid>,
    offer_profile: ClientAudioOffer,
    responses: VecDeque<proto::Response>,
    two_way_audio_sources: HashSet<String>,
    talkback_duplex: HashMap<String, i32>,
    talkback_capabilities: HashMap<String, proto::TalkbackCapability>,
    next_rtp_ticks: u64,
    sample_cursor: usize,
    next_request_id: u64,
}

impl TalkbackPeer {
    pub fn connect(base_url: &str, offer_profile: ClientAudioOffer) -> Self {
        let socket = UdpSocket::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let local_addr = socket.local_addr().unwrap();

        let mut rtc = build_client_rtc(offer_profile);
        rtc.add_local_candidate(Candidate::host(local_addr, "udp").unwrap());

        let mut changes = rtc.sdp_api();
        add_control_channels(&mut changes);
        let recv_audio_mid = matches!(offer_profile, ClientAudioOffer::BrowserDefault)
            .then(|| changes.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None));
        let talkback_mid =
            changes.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, pending) = changes.apply().unwrap();

        let create_resp = post_create(base_url, offer.to_sdp_string());
        let answer = SdpAnswer::from_sdp_string(&create_resp.answer.sdp).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();

        let mut peer = Self {
            base_url: base_url.to_owned(),
            session_id: create_resp.session_id,
            rtc,
            socket,
            local_addr,
            control_channel: None,
            talkback_mid,
            recv_audio_mid,
            offer_profile,
            responses: VecDeque::new(),
            two_way_audio_sources: HashSet::new(),
            talkback_duplex: HashMap::new(),
            talkback_capabilities: HashMap::new(),
            next_rtp_ticks: 0,
            sample_cursor: 0,
            next_request_id: 1,
        };
        peer.wait_for_channels_open();
        peer.assert_negotiated_codecs();
        peer
    }

    fn wait_for_channels_open(&mut self) {
        let mut opened = 0_usize;
        let deadline = Instant::now() + Duration::from_secs(5);
        while (opened < 3 || self.control_channel.is_none()) && Instant::now() < deadline {
            opened += self.step();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(opened >= 3 && self.control_channel.is_some());
    }

    fn assert_negotiated_codecs(&self) {
        let talkback_codecs: Vec<Codec> = self
            .rtc
            .media(self.talkback_mid)
            .expect("talkback media exists")
            .remote_pts()
            .iter()
            .filter_map(|pt| self.rtc.codec_config().find(|p| p.pt() == *pt))
            .map(|params| params.spec().codec)
            .collect();
        assert_eq!(
            talkback_codecs,
            self.offer_profile.expected_talkback_codecs(),
            "unexpected negotiated talkback codecs for {:?}",
            self.offer_profile
        );
        if let Some(recv_mid) = self.recv_audio_mid {
            let recv_codecs: Vec<Codec> = self
                .rtc
                .media(recv_mid)
                .expect("downstream recv audio media exists")
                .remote_pts()
                .iter()
                .filter_map(|pt| self.rtc.codec_config().find(|p| p.pt() == *pt))
                .map(|params| params.spec().codec)
                .collect();
            assert!(
                recv_codecs.contains(&Codec::Opus),
                "downstream recvonly audio must preserve Opus: {recv_codecs:?}"
            );
        }
    }

    pub fn step(&mut self) -> usize {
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
                    {
                        match env.message {
                            Some(proto::control_envelope::Message::Response(resp)) => {
                                self.responses.push_back(resp);
                            }
                            Some(proto::control_envelope::Message::Notification(notice)) => {
                                self.record_notification(notice);
                            }
                            _ => {}
                        }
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

    fn record_camera_capability(&mut self, camera: &proto::CameraInfo) {
        if let Some(caps) = &camera.device_capabilities {
            if caps.two_way_audio {
                self.two_way_audio_sources.insert(camera.source_id.clone());
            } else {
                self.two_way_audio_sources.remove(&camera.source_id);
            }
            self.talkback_duplex
                .insert(camera.source_id.clone(), caps.talkback_duplex);
            if let Some(talkback) = &caps.talkback {
                self.talkback_capabilities
                    .insert(camera.source_id.clone(), talkback.clone());
            }
        }
    }

    fn record_notification(&mut self, notice: proto::Notification) {
        match notice.event {
            Some(proto::notification::Event::InitialCapabilities(caps)) => {
                for camera in &caps.cameras {
                    self.record_camera_capability(camera);
                }
            }
            Some(proto::notification::Event::CameraUpdated(updated)) => {
                if let Some(camera) = &updated.camera {
                    self.record_camera_capability(camera);
                }
            }
            _ => {}
        }
    }

    pub fn wait_for_two_way_audio(&mut self, source_id: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.two_way_audio_sources.contains(source_id) {
                return;
            }
            self.step();
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for two_way_audio capability on {source_id}");
    }

    pub fn has_two_way_audio(&self, source_id: &str) -> bool {
        self.two_way_audio_sources.contains(source_id)
    }

    pub fn talkback_duplex(&self, source_id: &str) -> Option<i32> {
        self.talkback_duplex.get(source_id).copied()
    }

    pub fn talkback_capability(&self, source_id: &str) -> Option<&proto::TalkbackCapability> {
        self.talkback_capabilities.get(source_id)
    }

    pub fn wait_for_talkback_resolved(
        &mut self,
        source_id: &str,
        timeout: Duration,
    ) -> proto::TalkbackCapability {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(tb) = self.talkback_capabilities.get(source_id)
                && tb.status != proto::TalkbackStatus::Pending as i32
                && tb.status != proto::TalkbackStatus::Unspecified as i32
            {
                return tb.clone();
            }
            self.step();
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for talkback evaluation on {source_id}");
    }

    pub fn start_talkback(&mut self, source_id: &str) -> proto::Response {
        self.send_talkback(proto::talkback_command::Action::Start(
            proto::StartTalkback {
                target: Some(proto::TalkbackTarget {
                    selection: Some(proto::talkback_target::Selection::SourceId(
                        source_id.to_owned(),
                    )),
                }),
            },
        ))
    }

    pub fn stop_talkback(&mut self) -> proto::Response {
        self.send_talkback(proto::talkback_command::Action::Stop(
            proto::StopTalkback {},
        ))
    }

    fn send_talkback(&mut self, action: proto::talkback_command::Action) -> proto::Response {
        let request_id = self.next_request_id;
        self.next_request_id += 1;
        let envelope = proto::ControlEnvelope {
            message: Some(proto::control_envelope::Message::Request(proto::Request {
                request_id,
                command: Some(proto::request::Command::TalkbackCommand(
                    proto::TalkbackCommand {
                        action: Some(action),
                    },
                )),
            })),
        };
        let mut encoded = Vec::new();
        envelope.encode(&mut encoded).unwrap();
        let control_id = self.control_channel.expect("control channel is open");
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
        panic!("timed out waiting for talkback response {request_id}");
    }

    pub fn send_tone_frames(&mut self, frame_count: usize) {
        let wanted = self.offer_profile.preferred_send_codec();
        let (pt, clock_rate) = self
            .rtc
            .writer(self.talkback_mid)
            .expect("talkback writer exists")
            .payload_params()
            .find(|params| params.spec().codec == wanted)
            .map(|params| (params.pt(), params.spec().clock_rate))
            .expect("preferred send codec negotiated on talkback track");
        let freq = Frequency::new(clock_rate.get()).expect("clock rate is nonzero");
        let ticks_per_frame = u64::from(clock_rate.get()) / 50;

        for _ in 0..frame_count {
            let payload = self.build_encoded_frame(wanted);
            let now = Instant::now();
            let media_time = MediaTime::new(self.next_rtp_ticks, freq);
            self.next_rtp_ticks += ticks_per_frame;
            self.rtc
                .writer(self.talkback_mid)
                .expect("talkback writer exists")
                .write(pt, now, media_time, payload)
                .unwrap();
            self.step();
            thread::sleep(Duration::from_millis(20));
        }
        for _ in 0..5 {
            self.step();
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn build_encoded_frame(&mut self, codec: Codec) -> Vec<u8> {
        if codec == Codec::Opus {
            // Minimal valid Opus TOC + payload bytes to verify server drops Opus talkback safely.
            return vec![0xFC, 0xFF, 0xFE, 0x01, 0x02, 0x03, 0x04, 0x05];
        }
        let pcm = sine_tone_pcm_s16le(self.sample_cursor, FRAME_SAMPLES_8K_20MS);
        self.sample_cursor += FRAME_SAMPLES_8K_20MS;
        let g711 = match codec {
            Codec::PCMA => WebRtcAudioCodec::G711Alaw,
            Codec::PCMU => WebRtcAudioCodec::G711Ulaw,
            other => panic!("unexpected talkback send codec {other:?}"),
        };
        encode_g711(g711, &pcm).unwrap().to_vec()
    }

    pub fn delete(self) {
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

fn build_client_rtc(offer_profile: ClientAudioOffer) -> Rtc {
    let provider = keeppeek::webrtc::default_crypto_provider();
    let mut cfg = RtcConfig::new()
        .set_crypto_provider(Arc::new(provider))
        .set_snap_enabled(true)
        .clear_codecs();
    cfg = match offer_profile {
        ClientAudioOffer::BrowserDefault => cfg
            .enable_opus(true, false)
            .enable_pcmu(true, false)
            .enable_pcma(true, false),
        ClientAudioOffer::PcmaOnly => cfg.enable_pcma(true, false),
        ClientAudioOffer::PcmuOnly => cfg.enable_pcmu(true, false),
        ClientAudioOffer::OpusOnly => cfg.enable_opus(true, false),
    };
    cfg.build(Instant::now())
}

fn add_control_channels(changes: &mut str0m::change::SdpApi<'_>) {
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
}

fn post_create(base_url: &str, sdp: String) -> CreateResponse {
    let create_req = CreateRequest {
        offer: SdpOffer {
            sdp_type: "offer".to_owned(),
            sdp,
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
    let decoded = if raw_body.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        GzDecoder::new(raw_body.as_slice())
            .read_to_end(&mut out)
            .unwrap();
        out
    } else {
        raw_body
    };
    serde_json::from_slice(&decoded).unwrap()
}

pub fn sine_tone_pcm_s16le(start_sample: usize, sample_count: usize) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(sample_count * 2);
    for idx in 0..sample_count {
        let phase =
            std::f64::consts::TAU * TONE_HZ * ((start_sample + idx) as f64) / SAMPLE_RATE_8K;
        let sample = (phase.sin() * TONE_AMPLITUDE) as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    pcm
}
