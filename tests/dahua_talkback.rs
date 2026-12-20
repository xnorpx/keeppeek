use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use dahua::{
    Channel, Credentials,
    audio::{G711Codec, frame_g711, negotiate_talkback},
    blocking::Client,
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use keeppeek::{
    api::{CreateRequest, CreateResponse, DeleteRequest, SdpOffer, proto},
    cameras::{CameraConfig, configured_cameras},
    config,
    keeppeek::{KeepPeekEvent, KeepPeekLoop},
    mcp::stdio::McpHttpClient,
    runtime::Router,
    server::{ServerState, serve_with_state_on_listener},
    shutdown::Shutdown,
    storage::{RecordingDemand, StorageConfig},
    webrtc::WebRtc,
};
use prost::Message;
use serde_json::json;
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    change::SdpAnswer,
    channel::{ChannelConfig, ChannelId, Reliability},
    net::{Protocol, Receive},
};
use test_dahua::{DeviceProfile, EventPart, EventScript, FakeDahua};

const CAMERA_USER: &str = "admin";
const CAMERA_SECRET: &str = "DAHUA-TALKBACK-SECRET-4411";
const ACCESS_KEY: &str = "550e8400-e29b-41d4-a716-446655440094";

fn build_client(fake: &FakeDahua) -> Client {
    Client::builder(fake.origin(), Credentials::new(CAMERA_USER, CAMERA_SECRET))
        .idle_timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[test]
fn pcm_to_g711_conversion_and_speaker_upload_bytes() {
    let ch1 = Channel::new(1).unwrap();
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials(CAMERA_USER, CAMERA_SECRET)
        .start()
        .unwrap();
    let mut client = build_client(&fake);
    let audio_caps = client.audio_output_caps().unwrap();
    let encode = client.encode_config().unwrap();
    let selection = negotiate_talkback(&audio_caps, Some(&encode), ch1)
        .expect("ipc profile should advertise talkback support");
    assert_eq!(selection.codec, G711Codec::Pcma);
    assert_eq!(selection.sample_rate_hz, 8_000);

    let no_speaker = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .credentials(CAMERA_USER, CAMERA_SECRET)
        .start()
        .unwrap();
    let mut no_speaker_client = build_client(&no_speaker);
    assert!(
        negotiate_talkback(
            &no_speaker_client.audio_output_caps().unwrap(),
            Some(&no_speaker_client.encode_config().unwrap()),
            ch1,
        )
        .is_err()
    );

    let raw: Vec<u8> = (0_u8..80).collect();
    let pcma = frame_g711(G711Codec::Pcma, &raw, 160).unwrap();
    let pcmu = frame_g711(G711Codec::Pcmu, &raw, 160).unwrap();
    assert_eq!(pcma.len(), 160);
    assert_eq!(pcmu.len(), 160);
    assert_ne!(pcma, pcmu);
    assert!(pcma.iter().any(|&b| b != pcma[0]));

    let mut speaker = client
        .open_speaker(selection, Duration::from_secs(30))
        .unwrap();
    speaker.send(&pcma).unwrap();
    speaker.close().unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while fake.audio_upload_closed_count() < 1 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].bytes, pcma);
    assert!(uploads[0].cleanly_closed);
    assert_eq!(fake.audio_upload_closed_count(), 1);
}

#[test]
fn concurrent_events_and_cgi_control_succeed_during_dahua_talkback() {
    let ch1 = Channel::new(1).unwrap();
    let script = EventScript::new().part(EventPart::vto_invite(0));
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::vto())
        .credentials(CAMERA_USER, CAMERA_SECRET)
        .event_scripts([script])
        .start()
        .unwrap();
    let port = url::Url::parse(&fake.origin()).unwrap().port().unwrap();

    let cfg: CameraConfig = toml::from_str(&format!(
        "ip = '127.0.0.1'\nmanufacturer = 'Dahua'\nhttp_port = {port}\nusername = '{CAMERA_USER}'\npassword = '{CAMERA_SECRET}'\nmain_rtsp_url = 'rtsp://127.0.0.1:1/cam/realmonitor?channel=1&subtype=0'\n",
    ))
    .unwrap();
    let mut map = HashMap::new();
    map.insert("default".to_owned(), vec![cfg.clone()]);
    let camera = configured_cameras(&map).remove(&cfg.ip).unwrap();

    let shutdown = Shutdown::new();
    let (event_tx, event_rx) = mpsc::sync_channel::<KeepPeekEvent>(16);
    let event_handle = keeppeek::dahua::spawn(&camera, event_tx, None, shutdown.clone(), || {})
        .unwrap()
        .expect("Dahua event worker must spawn");

    let mut talk_client = build_client(&fake);
    let mut control_client = build_client(&fake);
    let selection = negotiate_talkback(
        &talk_client.audio_output_caps().unwrap(),
        Some(&talk_client.encode_config().unwrap()),
        ch1,
    )
    .unwrap();
    let raw: Vec<u8> = (0_u8..160).collect();
    let frame = frame_g711(selection.codec, &raw, 160).unwrap();

    let mut speaker = talk_client
        .open_speaker(selection, Duration::from_secs(30))
        .unwrap();
    let expected_frame = frame;
    let talk_thread = thread::spawn(move || {
        for _ in 0..5 {
            speaker.send(&expected_frame).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        speaker.close().unwrap();
    });

    // Separate HTTP connection serves motion/info reads concurrently with upload & events.
    assert_eq!(
        control_client.system_info().unwrap().device_type.as_deref(),
        Some("VTO2202F-P")
    );
    let _ = control_client.motion_detect_config().unwrap();

    let first_event = event_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Dahua event stream must deliver event concurrently with talk upload");
    match first_event {
        KeepPeekEvent::TimelineEventStarted { event } => {
            assert_eq!(event.camera_id, cfg.ip.to_string());
        }
        _ => panic!("expected TimelineEventStarted"),
    }

    talk_thread.join().unwrap();
    shutdown.cancel();
    let _ = event_handle.join();

    let deadline = Instant::now() + Duration::from_secs(3);
    while fake.audio_upload_closed_count() < 1 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].bytes.len(), 800);
    assert!(uploads[0].cleanly_closed);
    assert_eq!(fake.audio_upload_closed_count(), 1);
}

#[test]
fn dahua_speaker_all_stop_paths_cleanly_close_upload() {
    let ch1 = Channel::new(1).unwrap();
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials(CAMERA_USER, CAMERA_SECRET)
        .start()
        .unwrap();
    let mut client = build_client(&fake);
    let selection = negotiate_talkback(
        &client.audio_output_caps().unwrap(),
        Some(&client.encode_config().unwrap()),
        ch1,
    )
    .unwrap();
    let raw: Vec<u8> = (0_u8..160).collect();
    let frame = frame_g711(selection.codec, &raw, 160).unwrap();

    let mut speaker1 = client
        .open_speaker(selection, Duration::from_secs(30))
        .unwrap();
    speaker1.send(&frame).unwrap();
    speaker1.close().unwrap();

    // Drop without calling close() to simulate disarm, owner change, or shutdown.
    let mut speaker2 = client
        .open_speaker(selection, Duration::from_secs(30))
        .unwrap();
    speaker2.send(&frame).unwrap();
    drop(speaker2);

    // Drop mid-stream after sending multiple chunks.
    let mut speaker3 = client
        .open_speaker(selection, Duration::from_secs(30))
        .unwrap();
    speaker3.send(&frame).unwrap();
    speaker3.send(&frame).unwrap();
    drop(speaker3);

    let deadline = Instant::now() + Duration::from_secs(3);
    while fake.audio_upload_closed_count() < 3 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fake.audio_upload_closed_count(), 3);
    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 3);
    assert!(uploads.iter().all(|upload| upload.cleanly_closed));
}

struct TalkbackServer {
    addr: SocketAddr,
    shutdown: Shutdown,
    dir: std::path::PathBuf,
    server_thread: Option<JoinHandle<()>>,
    router_thread: Option<JoinHandle<()>>,
    keeppeek_thread: Option<JoinHandle<()>>,
}

fn write_talkback_test_config(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let config_path = dir.join("config.toml");
    let secrets_path = dir.join("secrets.toml");
    std::fs::write(
        &secrets_path,
        format!(
            "KEEPPEEK_ACCESS_KEY = \"{ACCESS_KEY}\"\nCAMERA_USER = \"{CAMERA_USER}\"\nCAMERA_PASS = \"{CAMERA_SECRET}\"\n"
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

fn upsert_and_wait_for_dahua_model(mcp: &McpHttpClient, fake_port: u16) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mcp.call_tool("get_server_health", json!({})).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let rev = mcp.call_tool("get_configuration", json!({})).unwrap()["configuration_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    mcp.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "127.0.0.1",
            "expected_configuration_revision": rev,
            "manufacturer": "Dahua",
            "http_port": fake_port,
            "onvif_port": fake_port,
            "username": "{secret:CAMERA_USER}",
            "password": "{secret:CAMERA_PASS}",
            "main_rtsp_url": "rtsp://127.0.0.1:1/cam/realmonitor?channel=1&subtype=0"
        }),
    )
    .unwrap();

    let mut model_probed = false;
    let probe_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < probe_deadline {
        let health = mcp.call_tool("get_server_health", json!({})).unwrap();
        if let Some(cameras) = health["cameras"].as_array()
            && let Some(cam) = cameras.iter().find(|c| c["id"] == "127.0.0.1")
            && cam["model"].as_str().is_some_and(|m| !m.is_empty())
        {
            model_probed = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        model_probed,
        "Dahua camera identification did not populate model before deadline"
    );
}

impl TalkbackServer {
    fn start(profile: DeviceProfile) -> (Self, FakeDahua, McpHttpClient) {
        let fake = FakeDahua::builder()
            .profile(profile)
            .credentials(CAMERA_USER, CAMERA_SECRET)
            .start()
            .unwrap();
        let fake_port = url::Url::parse(&fake.origin()).unwrap().port().unwrap();

        let dir =
            std::env::temp_dir().join(format!("dahua-talkback-test-{}", uuid::Uuid::new_v4()));
        let config_path = write_talkback_test_config(&dir);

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
        keeppeek.set_live(webrtc.live());
        keeppeek.set_status_sender(router_tx.clone());
        let keeppeek_control = keeppeek.control();
        let keeppeek_thread = thread::spawn(move || keeppeek.run());

        static LOGGING: std::sync::OnceLock<keeppeek::logging::LoggingService> =
            std::sync::OnceLock::new();
        let logging = LOGGING
            .get_or_init(|| keeppeek::logging::initialize_global_logging(&config_path).unwrap())
            .clone();

        let state = ServerState::new(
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
        upsert_and_wait_for_dahua_model(&mcp, fake_port);

        (
            Self {
                addr,
                shutdown,
                dir,
                server_thread: Some(server_thread),
                router_thread: Some(router_thread),
                keeppeek_thread: Some(keeppeek_thread),
            },
            fake,
            mcp,
        )
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TalkbackServer {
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

struct TalkbackPeer {
    base_url: String,
    session_id: String,
    rtc: Rtc,
    socket: UdpSocket,
    local_addr: SocketAddr,
    control_channel: Option<ChannelId>,
    responses: VecDeque<proto::Response>,
    two_way_audio_sources: HashSet<String>,
}

impl TalkbackPeer {
    fn connect(base_url: &str) -> Self {
        let socket = UdpSocket::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let local_addr = socket.local_addr().unwrap();

        #[cfg(all(target_os = "macos", feature = "macos-test-aws-crypto"))]
        let provider = str0m_aws_lc_rs::default_provider();
        #[cfg(all(target_os = "macos", not(feature = "macos-test-aws-crypto")))]
        let provider = str0m_apple_crypto::default_provider();
        #[cfg(not(target_os = "macos"))]
        let provider = str0m::crypto::from_feature_flags();

        let mut rtc = RtcConfig::new()
            .set_crypto_provider(std::sync::Arc::new(provider))
            .set_snap_enabled(true)
            .build(Instant::now());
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

        let mut peer = Self {
            base_url: base_url.to_owned(),
            session_id: create_resp.session_id,
            rtc,
            socket,
            local_addr,
            control_channel: None,
            responses: VecDeque::new(),
            two_way_audio_sources: HashSet::new(),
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
        if camera
            .device_capabilities
            .as_ref()
            .is_some_and(|caps| caps.two_way_audio)
        {
            self.two_way_audio_sources.insert(camera.source_id.clone());
        } else {
            self.two_way_audio_sources.remove(&camera.source_id);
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

    fn wait_for_two_way_audio(&mut self, source_id: &str) {
        // Dahua capability probing runs after model identification. Wait for the server
        // to advertise two_way_audio before issuing TalkbackCommand::Start.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if self.two_way_audio_sources.contains(source_id) {
                return;
            }
            self.step();
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for two_way_audio capability on {source_id}");
    }

    fn send_talkback(
        &mut self,
        request_id: u64,
        action: proto::talkback_command::Action,
    ) -> proto::Response {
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
        let control_id = self
            .control_channel
            .expect("control channel must be open before sending");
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

#[test]
fn webrtc_talkback_rejects_busy_second_owner_and_leaves_zero_mic_artifacts() {
    let (server, _fake, mcp) = TalkbackServer::start(DeviceProfile::ipc());
    let mut peer_a = TalkbackPeer::connect(&server.base_url());
    peer_a.wait_for_two_way_audio("127.0.0.1");
    let mut peer_b = TalkbackPeer::connect(&server.base_url());

    let start_a = peer_a.send_talkback(
        1,
        proto::talkback_command::Action::Start(proto::StartTalkback {
            target: Some(proto::TalkbackTarget {
                selection: Some(proto::talkback_target::Selection::SourceId(
                    "127.0.0.1".to_owned(),
                )),
            }),
        }),
    );
    assert!(
        matches!(start_a.result, Some(proto::response::Result::Ok(_))),
        "expected start_a ok, got {start_a:?}"
    );

    // Reject a busy second owner cleanly.
    let busy_b = peer_b.send_talkback(
        2,
        proto::talkback_command::Action::Start(proto::StartTalkback {
            target: Some(proto::TalkbackTarget {
                selection: Some(proto::talkback_target::Selection::SourceId(
                    "127.0.0.1".to_owned(),
                )),
            }),
        }),
    );
    assert!(matches!(
        busy_b.result,
        Some(proto::response::Result::Error(ref err))
            if err.code == proto::ErrorCode::Rejected as i32
    ));

    // Unknown target must not disturb active ownership or leak across cameras.
    let unknown_target = peer_b.send_talkback(
        3,
        proto::talkback_command::Action::Start(proto::StartTalkback {
            target: Some(proto::TalkbackTarget {
                selection: Some(proto::talkback_target::Selection::SourceId(
                    "missing-camera".to_owned(),
                )),
            }),
        }),
    );
    assert!(matches!(
        unknown_target.result,
        Some(proto::response::Result::Error(_))
    ));

    // Closing peer_a releases talkback so peer_b can claim it and stop cleanly.
    peer_a.delete();
    let start_b = peer_b.send_talkback(
        4,
        proto::talkback_command::Action::Start(proto::StartTalkback {
            target: Some(proto::TalkbackTarget {
                selection: Some(proto::talkback_target::Selection::SourceId(
                    "127.0.0.1".to_owned(),
                )),
            }),
        }),
    );
    assert!(
        matches!(start_b.result, Some(proto::response::Result::Ok(_))),
        "expected start_b ok, got {start_b:?}"
    );
    let stop_b = peer_b.send_talkback(
        5,
        proto::talkback_command::Action::Stop(proto::StopTalkback {}),
    );
    assert!(
        matches!(stop_b.result, Some(proto::response::Result::Ok(_))),
        "expected stop_b ok, got {stop_b:?}"
    );
    peer_b.delete();

    // No mic audio or camera credentials may appear in server logs or recordings directory.
    let logs = mcp
        .call_tool("search_logs", serde_json::json!({ "limit": 200 }))
        .unwrap();
    let rendered = format!("{logs:?}");
    assert!(!rendered.contains(CAMERA_SECRET));
    assert!(!rendered.contains(ACCESS_KEY));
    assert!(!server.dir.join("recordings").exists());
}
