use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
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
    webrtc::WebRtc,
};
use prost::Message;
use serde_json::{Value, json};
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    change::SdpAnswer,
    channel::{ChannelConfig, ChannelId, Reliability},
    net::{Protocol, Receive},
};
use test_dahua::{DeviceProfile, FakeDahua};

const CAMERA_USER: &str = "admin";
const CAMERA_SECRET: &str = "DAHUA-TEST-PASS-8492";
const ACCESS_KEY: &str = "550e8400-e29b-41d4-a716-446655440093";

struct TestServer {
    addr: SocketAddr,
    shutdown: Shutdown,
    dir: std::path::PathBuf,
    server_thread: Option<JoinHandle<()>>,
    router_thread: Option<JoinHandle<()>>,
    keeppeek_thread: Option<JoinHandle<()>>,
}

impl TestServer {
    fn start(profile: DeviceProfile) -> (Self, FakeDahua, McpHttpClient) {
        let fake = FakeDahua::builder()
            .profile(profile)
            .credentials(CAMERA_USER, CAMERA_SECRET)
            .start()
            .unwrap();
        let fake_port = url::Url::parse(&fake.origin()).unwrap().port().unwrap();

        let dir =
            std::env::temp_dir().join(format!("dahua-controls-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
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
allow_camera_device_writes = true
allow_snapshots = true
snapshot_min_interval_seconds = 1
"#,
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
        wait_for_mcp(&mcp);
        upsert_dahua_camera(&mcp, fake_port);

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

impl Drop for TestServer {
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

fn wait_for_mcp(mcp: &McpHttpClient) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mcp.call_tool("get_server_health", json!({})).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("MCP server did not become ready in time");
}

fn upsert_dahua_camera(mcp: &McpHttpClient, http_port: u16) {
    let cfg = mcp.call_tool("get_configuration", json!({})).unwrap();
    let revision = cfg["configuration_revision"].as_str().unwrap();
    mcp.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "127.0.0.1",
            "expected_configuration_revision": revision,
            "manufacturer": "Dahua",
            "http_port": http_port,
            "onvif_port": http_port,
            "username": "{secret:CAMERA_USER}",
            "password": "{secret:CAMERA_PASS}",
            "main_rtsp_url": "rtsp://127.0.0.1:1/cam/realmonitor?channel=1&subtype=0"
        }),
    )
    .unwrap();
}

fn wait_for_probe(mcp: &McpHttpClient, expected_model: &str, expect_ptz: bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let health = mcp.call_tool("get_server_health", json!({})).unwrap();
        if let Some(cameras) = health["cameras"].as_array()
            && let Some(cam) = cameras.iter().find(|c| c["id"] == "127.0.0.1")
            && cam["model"].as_str() == Some(expected_model)
        {
            let settings = mcp
                .call_tool(
                    "get_camera_device_settings",
                    json!({ "camera_id": "127.0.0.1" }),
                )
                .unwrap();
            let has_ptz = settings["supported_sections"]
                .as_array()
                .is_some_and(|sections| sections.iter().any(|s| s == "ptz"));
            if has_ptz == expect_ptz {
                return;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("Dahua camera probe did not populate {expected_model} (ptz={expect_ptz})");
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
        assert!(
            opened >= 3 && peer.control_channel.is_some(),
            "WebRTC data channels should open"
        );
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
        panic!("timed out waiting for response to request {request_id}");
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
        .set_crypto_provider(std::sync::Arc::new(provider))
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

fn wait_for_ptz_count(fake: &FakeDahua, min_len: usize) -> Vec<test_dahua::PtzCommand> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let cmds = fake.ptz_commands();
        if cmds.len() >= min_len {
            return cmds;
        }
        thread::sleep(Duration::from_millis(10));
    }
    fake.ptz_commands()
}

#[test]
fn dahua_ptz_motion_snapshot_and_device_settings_end_to_end() {
    let (server, fake, mcp) = TestServer::start(DeviceProfile::ptz());
    wait_for_probe(&mcp, "SD49225XA-HNR", true);

    let mut peer_a = WebRtcPeer::connect(&server.base_url());
    let mut peer_b = WebRtcPeer::connect(&server.base_url());

    // Continuous pan clamps normalized speed 0.25 -> Dahua step 2.
    let move_resp = peer_a.send_command(
        1,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 0.25,
                tilt: 0.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(
        move_resp.result,
        Some(proto::response::Result::Ok(_))
    ));

    // Reject movement from a stale or second owner.
    let stolen_resp = peer_b.send_command(
        2,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: -0.5,
                tilt: 0.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(
        stolen_resp.result,
        Some(proto::response::Result::Error(ref err)) if err.code == proto::ErrorCode::Rejected as i32
    ));

    // Presets remain readable while another owner holds movement.
    let presets_resp = peer_b.send_command(
        3,
        ptz_command(proto::ptz_command::Action::ListPresets(
            proto::PtzPresetList {},
        )),
    );
    let Some(proto::response::Result::Ok(proto::Ok {
        result: Some(proto::ok::Result::PtzResult(ptz_result)),
    })) = presets_resp.result
    else {
        panic!("expected preset list Ok");
    };
    assert_eq!(ptz_result.presets.len(), 2);
    assert_eq!(ptz_result.presets[0].name, "Home");
    assert_eq!(ptz_result.presets[1].name, "Driveway");

    // Closing peer_a must send Stop for the tracked active PTZ code.
    peer_a.delete();
    let after_close = wait_for_ptz_count(&fake, 2);
    assert_eq!(after_close[0].action, "start");
    assert_eq!(after_close[0].code, "Right");
    assert_eq!(after_close[0].arg2, 2);
    assert_eq!(after_close[1].action, "stop");
    assert_eq!(after_close[1].code, "Right");

    // peer_b can now zoom, stop, and jump to a preset.
    let zoom_resp = peer_b.send_command(
        4,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 0.0,
                tilt: 0.0,
                zoom: 1.0,
            },
        )),
    );
    assert!(matches!(
        zoom_resp.result,
        Some(proto::response::Result::Ok(_))
    ));
    let stop_resp = peer_b.send_command(
        5,
        ptz_command(proto::ptz_command::Action::Stop(proto::PtzStop {})),
    );
    assert!(matches!(
        stop_resp.result,
        Some(proto::response::Result::Ok(_))
    ));
    let goto_resp = peer_b.send_command(
        6,
        ptz_command(proto::ptz_command::Action::GotoPreset(
            proto::PtzPresetGoto { preset_id: 2 },
        )),
    );
    assert!(matches!(
        goto_resp.result,
        Some(proto::response::Result::Ok(_))
    ));
    let cmds = wait_for_ptz_count(&fake, 5);
    assert_eq!(cmds[2].code, "ZoomTele");
    assert_eq!(cmds[2].arg2, 8);
    assert_eq!(cmds[3].action, "stop");
    assert_eq!(cmds[3].code, "ZoomTele");
    assert_eq!(cmds[4].code, "GotoPreset");
    assert_eq!(cmds[4].arg2, 2);

    // Motion readback & toggle over WebRTC control channel.
    let get_motion = peer_b.send_command(
        7,
        proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(proto::camera_control_command::Action::GetMotionDetection(
                proto::GetMotionDetection {
                    source_id: "127.0.0.1".to_owned(),
                },
            )),
        }),
    );
    assert!(matches!(
        get_motion.result,
        Some(proto::response::Result::Ok(proto::Ok {
            result: Some(proto::ok::Result::MotionDetectionResult(ref m))
        })) if m.controllable && m.enabled == Some(true)
    ));
    let set_motion = peer_b.send_command(
        8,
        proto::request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(proto::camera_control_command::Action::SetMotionDetection(
                proto::SetMotionDetection {
                    source_id: "127.0.0.1".to_owned(),
                    enabled: false,
                    detection_type: None,
                },
            )),
        }),
    );
    assert!(matches!(
        set_motion.result,
        Some(proto::response::Result::Ok(proto::Ok {
            result: Some(proto::ok::Result::MotionDetectionResult(ref m))
        })) if m.enabled == Some(false)
    ));
    peer_b.delete();

    // MCP snapshot using explicit "dahua" preference.
    let snap_raw = mcp
        .forward(
            &json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "get_camera_snapshot",
                    "arguments": {
                        "camera_id": "127.0.0.1",
                        "source_preference": "dahua"
                    }
                }
            })
            .to_string(),
        )
        .unwrap()
        .unwrap();
    let snap_rpc: Value = serde_json::from_str(&snap_raw).unwrap();
    assert_eq!(snap_rpc["result"]["structuredContent"]["source"], "dahua");
    assert_eq!(snap_rpc["result"]["content"][0]["type"], "image");

    // MCP device settings read, dry-run, write, and readback verification.
    let initial = mcp
        .call_tool(
            "get_camera_device_settings",
            json!({ "camera_id": "127.0.0.1" }),
        )
        .unwrap();
    assert_eq!(initial["protocol"], "dahua");
    assert!(!initial.to_string().contains(CAMERA_SECRET));

    let dry_run = mcp
        .call_tool(
            "update_camera_device_settings",
            json!({
                "camera_id": "127.0.0.1",
                "dry_run": true,
                "settings": {
                    "imaging": { "brightness": 65, "saturation": 70 }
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
                    "motion": { "enabled": true, "sensitivity": 80 },
                    "imaging": { "brightness": 65, "saturation": 70 },
                    "encoder": { "stream": "main", "width": 1280, "height": 720, "fps": 20 }
                }
            }),
        )
        .unwrap();
    assert_eq!(applied["applied"], true);
    assert!(applied["verified_settings"].is_object());

    let readback = mcp
        .call_tool(
            "get_camera_device_settings",
            json!({ "camera_id": "127.0.0.1" }),
        )
        .unwrap();
    assert_eq!(readback["settings"]["motion"]["enabled"], true);
    assert_eq!(readback["settings"]["motion"]["sensitivity"], 80);
    assert_eq!(readback["settings"]["imaging"]["brightness"], 65);
    assert_eq!(readback["settings"]["imaging"]["saturation"], 70);
    assert_eq!(readback["settings"]["encoder"]["streams"][0]["width"], 1280);
    assert_eq!(readback["settings"]["encoder"]["streams"][0]["fps"], 20);
}

#[test]
fn dahua_non_ptz_camera_returns_unsupported_for_ptz() {
    let (server, _fake, mcp) = TestServer::start(DeviceProfile::ipc());
    wait_for_probe(&mcp, "IPC-HDW5442T-ASE", false);

    let mut peer = WebRtcPeer::connect(&server.base_url());
    let resp = peer.send_command(
        10,
        ptz_command(proto::ptz_command::Action::Continuous(
            proto::PtzContinuous {
                pan: 0.5,
                tilt: 0.0,
                zoom: 0.0,
            },
        )),
    );
    assert!(matches!(
        resp.result,
        Some(proto::response::Result::Error(ref err))
            if err.code == proto::ErrorCode::UnsupportedRequest as i32
    ));
    peer.delete();
}
