use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use keeppeek::cameras::tapo::{
    TapoCameraConfig, TapoControlKey, TapoControlPool, TapoControlProtocol, TapoMediaBackend,
    TapoTlsMode, enrich_camera_with_pool, is_tapo_identity, resolve_hub_child,
};
use keeppeek::cameras::{
    Camera, CameraBackend, CameraCapabilities, CameraConfig, CameraPorts, CameraRecordingMode,
    CameraTransport, DeviceInfo, EventRecordingStream, LiveAudioSettings, RecordedAudioSettings,
    events::EventConfig, query_cameras,
};
use keeppeek::config::{load_cameras, secrets_path, upsert_camera, write_private_file};
use test_camera::TestCameraBuilder;
use test_camera::tapo::{DeviceProfile, FakeTapo, TapoCamera};

fn fixture_mp4() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("cc-4k-640x360-h265.mp4")
}

fn onvif_get_device_info(ip: IpAddr, port: u16) -> String {
    let address = SocketAddr::new(ip, port);
    let mut stream = TcpStream::connect(address).unwrap();
    let body = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\"><s:Body><tds:GetDeviceInformation xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\"/></s:Body></s:Envelope>";
    let request = format!(
        "POST /onvif/device_service HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn rtsp_probe_stream(rtsp_url: &str) -> String {
    let without_scheme = rtsp_url.strip_prefix("rtsp://").unwrap();
    let (addr, path) = without_scheme.split_once('/').unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let describe = format!(
        "DESCRIBE rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    );
    stream.write_all(describe.as_bytes()).unwrap();
    let desc_resp = read_rtsp_head(&mut stream);
    assert!(desc_resp.starts_with("RTSP/1.0 200 OK"), "{desc_resp}");

    let setup = format!(
        "SETUP rtsp://{addr}/{path}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    );
    stream.write_all(setup.as_bytes()).unwrap();
    let setup_resp = read_rtsp_head(&mut stream);
    assert!(setup_resp.starts_with("RTSP/1.0 200 OK"), "{setup_resp}");
    let session = setup_resp
        .lines()
        .find_map(|l| l.strip_prefix("Session: "))
        .unwrap_or("fake-session")
        .split(';')
        .next()
        .unwrap()
        .trim();

    let play =
        format!("PLAY rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n");
    stream.write_all(play.as_bytes()).unwrap();
    read_rtsp_head(&mut stream)
}

fn read_rtsp_head(stream: &mut TcpStream) -> String {
    read_rtsp_head_and_body(stream).0
}

fn read_rtsp_head_and_body(stream: &mut TcpStream) -> (String, String) {
    let mut buf = Vec::new();
    let mut byte = [0_u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        buf.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body_bytes = vec![0_u8; content_len];
    if content_len > 0 {
        stream.read_exact(&mut body_bytes).unwrap();
    }
    (head, String::from_utf8_lossy(&body_bytes).into_owned())
}

#[test]
fn tapo_dual_lens_facade_exposes_onvif_and_rtsp_streams_1_2_6_7() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::dual_lens(), &mp4, &mp4)
        .credentials("Admin1", "tapo-dual-pass")
        .start()
        .unwrap();

    let onvif_port = cam.onvif_port().expect("dual-lens facade exposes ONVIF");
    let info = onvif_get_device_info(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), onvif_port);
    assert!(info.contains("<tds:Manufacturer>TP-Link</tds:Manufacturer>"));
    assert!(info.contains("<tds:Model>Tapo C246D</tds:Model>"));

    for path in ["stream1", "stream2", "stream6", "stream7"] {
        let url = cam.rtsp_url(path).expect("stream path must exist");
        let play = rtsp_probe_stream(&url);
        assert!(
            play.starts_with("RTSP/1.0 200 OK"),
            "failed on {path}: {play}"
        );
    }
    assert!(cam.rtsp_url("stream3").is_none());
    assert_eq!(cam.fake().tls_cert().sha256_hex.len(), 64);
}

#[test]
fn tapo_battery_facade_has_no_rtsp_or_onvif() {
    let cam = TapoCamera::builder(DeviceProfile::battery())
        .credentials("Admin1", "bat-pass")
        .start()
        .unwrap();
    assert!(cam.onvif_port().is_none());
    assert!(cam.rtsp_url("stream1").is_none());
    assert!(cam.fake().media_address().port() > 0);
}

#[test]
fn test_camera_builder_attaches_tapo_server_and_onvif_identity() {
    let mp4 = fixture_mp4();
    let cam = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("Admin1", "tapo-pass")
        .tapo(DeviceProfile::ptz())
        .start()
        .unwrap();

    let conn = cam.connection();
    let tapo = cam.tapo().expect("attached FakeTapo server");
    assert_eq!(conn.http_port(), Some(tapo.control_address().port()));
    let info = onvif_get_device_info(IpAddr::V4(conn.ip()), conn.onvif_port());
    assert!(info.contains("<tds:Manufacturer>TP-Link</tds:Manufacturer>"));
    assert!(info.contains("<tds:Model>Tapo C520WS</tds:Model>"));
}

#[test]
fn tapo_facade_supports_quirky_tplink_mixed_case_sdp_opt_in() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::direct_fixed(), &mp4, &mp4)
        .quirky_tplink_sdp(true)
        .start()
        .unwrap();
    let rtsp_url = cam.rtsp_url("stream1").unwrap();
    let without_scheme = rtsp_url.strip_prefix("rtsp://").unwrap();
    let (addr, path) = without_scheme.split_once('/').unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let describe = format!(
        "DESCRIBE rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    );
    stream.write_all(describe.as_bytes()).unwrap();
    let (head, sdp_body) = read_rtsp_head_and_body(&mut stream);
    assert!(head.starts_with("RTSP/1.0 200 OK"));
    assert!(sdp_body.contains("o=- 14665860 31787219 1 IN IP4 127.0.0.1"));
    assert!(sdp_body.contains("s=Session streamed by \"TP-Link RTSP Server\""));
    let setup = format!(
        "SETUP rtsp://{addr}/{path}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    );
    stream.write_all(setup.as_bytes()).unwrap();
    let setup_resp = read_rtsp_head(&mut stream);
    assert!(setup_resp.starts_with("RTSP/1.0 200 OK"));
    let play =
        format!("PLAY rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 3\r\nSession: fake-session\r\n\r\n");
    stream.write_all(play.as_bytes()).unwrap();
    assert!(read_rtsp_head(&mut stream).starts_with("RTSP/1.0 200 OK"));
}

fn tapo_camera_config(ip: IpAddr, onvif_port: Option<u16>, tapo: TapoCameraConfig) -> CameraConfig {
    CameraConfig {
        ip,
        name: Some("tapo-test".to_owned()),
        display_name: Some("Tapo Test".to_owned()),
        manufacturer: None,
        username: "Admin1".to_owned(),
        password: "cam-account-secret".to_owned(),
        onvif_port,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Auto,
        transport: CameraTransport::Tcp,
        events: EventConfig::default(),
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::EventBoost,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: EventRecordingStream::Main,
        recorded_audio: RecordedAudioSettings::default(),
        live_audio: LiveAudioSettings::default(),
        tapo: Some(tapo),
    }
}

fn write_tapo_secret_fixture(cfg_path: &Path, pin: &str) {
    let config_toml = format!(
        r#"
[cameras.front_tapo]
ip = "192.0.2.50"
username = "{{secret:TAPO_CAM_USER}}"
password = "{{secret:TAPO_CAM_PASS}}"

[cameras.front_tapo.tapo]
protocol = "legacy_https"
control_port = 443
media_port = 8800
media_backend = "rtsp"
account_username = "{{secret:TAPO_CAM_USER}}"
account_password = "{{secret:TAPO_CAM_PASS}}"
cloud_email = "{{secret:TAPO_CLOUD_EMAIL}}"
cloud_password = "{{secret:TAPO_CLOUD_PASS}}"
tls_mode = "pinned_sha256"
tls_sha256 = "{pin}"
event_poll_interval_secs = 30
ptz_step_ms = 250
doorbell_listen_udp = false
dual_lens = true
"#
    );
    let secrets_toml = concat!(
        "TAPO_CAM_USER = 'Admin1'\n",
        "TAPO_CAM_PASS = 'camera-secret-99'\n",
        "TAPO_CLOUD_EMAIL = 'cloud@example.invalid'\n",
        "TAPO_CLOUD_PASS = 'cloud-secret-99'\n",
    );
    write_private_file(cfg_path, config_toml.as_bytes()).unwrap();
    write_private_file(&secrets_path(cfg_path), secrets_toml.as_bytes()).unwrap();
}

#[test]
fn tapo_config_round_trip_preserves_secret_refs_redacts_and_rolls_back_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let pin = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    write_tapo_secret_fixture(&cfg_path, pin);

    let loaded = load_cameras(&cfg_path).unwrap();
    let mut cam = loaded["cameras"][0].clone();
    let tapo = cam.tapo.as_ref().unwrap();
    assert_eq!(tapo.account_username.as_deref(), Some("Admin1"));
    assert_eq!(tapo.cloud_password.as_deref(), Some("cloud-secret-99"));
    assert_eq!(tapo.dual_lens, Some(true));

    let debug_str = format!("{cam:?}");
    let tapo_display = format!("{tapo}");
    for secret in [
        "camera-secret-99",
        "cloud-secret-99",
        "cloud@example.invalid",
        pin,
    ] {
        assert!(!debug_str.contains(secret));
        assert!(!tapo_display.contains(secret));
    }

    cam.display_name = Some("Front Tapo Updated".to_owned());
    upsert_camera(&cfg_path, &cam).unwrap();
    let persisted = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(persisted.contains("{secret:TAPO_CAM_PASS}"));
    assert!(persisted.contains("{secret:TAPO_CLOUD_PASS}"));
    assert!(!persisted.contains("camera-secret-99"));
    assert!(!persisted.contains("cloud-secret-99"));

    let before_bytes = std::fs::read(&cfg_path).unwrap();
    let mut invalid = cam.clone();
    invalid.tapo.as_mut().unwrap().account_username = Some("none".to_owned());
    assert!(upsert_camera(&cfg_path, &invalid).is_err());
    assert_eq!(std::fs::read(&cfg_path).unwrap(), before_bytes);

    let mut bad_pin = cam;
    bad_pin.tapo.as_mut().unwrap().tls_sha256 = Some("bad-hex".to_owned());
    assert!(upsert_camera(&cfg_path, &bad_pin).is_err());
    assert_eq!(std::fs::read(&cfg_path).unwrap(), before_bytes);
}

#[test]
fn tapo_conservative_identification_excludes_tplink_routers_and_generic_models() {
    assert!(is_tapo_identity(
        Some("tp-link"),
        Some("Tapo C121"),
        &[],
        None
    ));
    assert!(is_tapo_identity(Some("TP-Link"), Some("C225"), &[], None));
    assert!(is_tapo_identity(Some("TP-Link"), Some("C200"), &[], None));
    assert!(is_tapo_identity(Some("TP-Link"), Some("H200"), &[], None));
    assert!(is_tapo_identity(Some("TP-Link"), Some("D210"), &[], None));
    assert!(is_tapo_identity(Some("TP-Link"), Some("D235"), &[], None));
    assert!(is_tapo_identity(
        None,
        None,
        &[String::from(
            "s=Session streamed by \"TP-Link RTSP Server\""
        )],
        None
    ));
    assert!(!is_tapo_identity(
        Some("TP-Link"),
        Some("Archer AX73"),
        &[],
        None
    ));
    assert!(!is_tapo_identity(
        Some("TP-Link"),
        Some("TL-SG108E"),
        &[],
        None
    ));
    assert!(!is_tapo_identity(
        Some("TP-Link"),
        Some("VIGI C300"),
        &[],
        None
    ));
    assert!(!is_tapo_identity(
        Some("OtherBrand"),
        Some("C200"),
        &[],
        None
    ));
    assert!(!is_tapo_identity(Some("TP-Link"), None, &[], None));
}

#[test]
fn tapo_manual_and_onvif_urls_precedence_and_battery_8800_fallback() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::ptz(), &mp4, &mp4)
        .credentials("Admin1", "cam-account-secret")
        .start()
        .unwrap();
    let onvif_port = cam.onvif_port().unwrap();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cfg = tapo_camera_config(
        ip,
        Some(onvif_port),
        TapoCameraConfig {
            protocol: Some(TapoControlProtocol::LegacyHttps),
            control_port: Some(cam.fake().legacy_address().port()),
            cloud_email: Some("Admin1".to_owned()),
            cloud_password: Some("cam-account-secret".to_owned()),
            tls_mode: Some(TapoTlsMode::PinnedSha256),
            tls_sha256: Some(cam.fake().tls_cert().sha256_hex.clone()),
            ..TapoCameraConfig::default()
        },
    );
    cfg.main_rtsp_url = Some("rtsp://127.0.0.1:8554/manual/main".to_owned());

    let queried = query_cameras(&HashMap::from([("cameras".to_owned(), vec![cfg])]));
    let resolved = queried.get(&ip).unwrap();
    assert_eq!(
        resolved.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:8554/manual/main")
    );
    assert_eq!(resolved.profiles[1].stream_uri, cam.rtsp_url("stream2"));
    assert_eq!(resolved.config.backend, CameraBackend::Auto);

    let battery = TapoCamera::builder(DeviceProfile::battery())
        .credentials("Admin1", "bat-secret")
        .start()
        .unwrap();
    let bat_cfg = tapo_camera_config(
        ip,
        None,
        TapoCameraConfig {
            protocol: Some(TapoControlProtocol::LegacyHttps),
            control_port: Some(battery.fake().legacy_address().port()),
            media_port: Some(battery.fake().media_address().port()),
            media_backend: Some(TapoMediaBackend::Tapo8800),
            cloud_email: Some("Admin1".to_owned()),
            cloud_password: Some("bat-secret".to_owned()),
            tls_mode: Some(TapoTlsMode::InsecureLocal),
            ..TapoCameraConfig::default()
        },
    );
    let bat_map = query_cameras(&HashMap::from([("cameras".to_owned(), vec![bat_cfg])]));
    let bat_cam = bat_map.get(&ip).unwrap();
    assert_eq!(
        bat_cam.ports.media,
        Some(battery.fake().media_address().port())
    );
    assert_eq!(bat_cam.device.model.as_deref(), Some("Tapo C420"));
}

#[test]
fn tapo_wrong_cloud_password_preserves_onvif_and_rtsp_streams() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::ptz(), &mp4, &mp4)
        .credentials("Admin1", "cam-account-secret")
        .start()
        .unwrap();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let cfg = tapo_camera_config(
        ip,
        cam.onvif_port(),
        TapoCameraConfig {
            protocol: Some(TapoControlProtocol::LegacyHttps),
            control_port: Some(cam.fake().legacy_address().port()),
            cloud_email: Some("cloud@example.invalid".to_owned()),
            cloud_password: Some("wrong-cloud-password".to_owned()),
            tls_mode: Some(TapoTlsMode::PinnedSha256),
            tls_sha256: Some(cam.fake().tls_cert().sha256_hex.clone()),
            ..TapoCameraConfig::default()
        },
    );
    let queried = query_cameras(&HashMap::from([("cameras".to_owned(), vec![cfg])]));
    let resolved = queried.get(&ip).unwrap();
    assert_eq!(resolved.profiles[0].stream_uri, cam.rtsp_url("stream1"));
    assert_eq!(resolved.profiles[1].stream_uri, cam.rtsp_url("stream2"));
    assert!(!format!("{resolved:?}").contains("wrong-cloud-password"));
}

#[test]
fn tapo_tls_pinning_enforces_strict_mismatch_pin_and_insecure_local() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::ptz())
        .credentials("Admin1", "secret-pass")
        .start()
        .unwrap();
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let port = fake.legacy_address().port();
    let make_cam = |tls_mode, tls_sha256| Camera {
        config: tapo_camera_config(
            ip,
            None,
            TapoCameraConfig {
                protocol: Some(TapoControlProtocol::LegacyHttps),
                control_port: Some(port),
                cloud_email: Some("Admin1".to_owned()),
                cloud_password: Some("secret-pass".to_owned()),
                tls_mode,
                tls_sha256,
                ..TapoCameraConfig::default()
            },
        ),
        device: DeviceInfo::default(),
        reported_manufacturer: None,
        hostname: None,
        mac_address: None,
        ports: CameraPorts::default(),
        capabilities: CameraCapabilities::default(),
        event_service: None,
        profiles: Vec::new(),
        is_reolink: false,
        ptz: None,
        imaging: None,
    };

    let pool = TapoControlPool::new();
    let mut strict_cam = make_cam(Some(TapoTlsMode::Strict), None);
    let strict_out = enrich_camera_with_pool(&mut strict_cam, &pool);
    assert!(!strict_out.enriched);
    assert!(strict_out.diagnostic.is_some());

    let mut wrong_pin_cam = make_cam(Some(TapoTlsMode::PinnedSha256), Some("f".repeat(64)));
    let wrong_out = enrich_camera_with_pool(&mut wrong_pin_cam, &pool);
    assert!(!wrong_out.enriched);
    assert!(wrong_out.diagnostic.is_some());

    let mut pinned_cam = make_cam(
        Some(TapoTlsMode::PinnedSha256),
        Some(fake.tls_cert().sha256_hex.clone()),
    );
    let pinned_out = enrich_camera_with_pool(&mut pinned_cam, &pool);
    assert!(pinned_out.enriched);
    assert_eq!(pinned_cam.device.model.as_deref(), Some("Tapo C520WS"));

    let mut local_cam = make_cam(Some(TapoTlsMode::InsecureLocal), None);
    let local_out = enrich_camera_with_pool(&mut local_cam, &pool);
    assert!(local_out.enriched);
    assert_eq!(local_cam.device.model.as_deref(), Some("Tapo C520WS"));
}

#[test]
fn tapo_h200_pool_shares_client_and_child_identity_survives_reorder() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .credentials("Admin1", "hub-secret")
        .start()
        .unwrap();
    let profile = fake.profile();
    let children = profile.children();
    assert!(children.len() >= 2);
    let child_a_id = children[0].device_id.clone();
    let child_b_id = children[1].device_id.clone();

    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let make_child_cam = |child_id: &str| Camera {
        config: tapo_camera_config(
            ip,
            None,
            TapoCameraConfig {
                protocol: Some(TapoControlProtocol::LegacyHttps),
                control_port: Some(fake.legacy_address().port()),
                cloud_email: Some("Admin1".to_owned()),
                cloud_password: Some("hub-secret".to_owned()),
                tls_mode: Some(TapoTlsMode::PinnedSha256),
                tls_sha256: Some(fake.tls_cert().sha256_hex.clone()),
                child_device_id: Some(child_id.to_owned()),
                ..TapoCameraConfig::default()
            },
        ),
        device: DeviceInfo::default(),
        reported_manufacturer: None,
        hostname: None,
        mac_address: None,
        ports: CameraPorts::default(),
        capabilities: CameraCapabilities::default(),
        event_service: None,
        profiles: Vec::new(),
        is_reolink: false,
        ptz: None,
        imaging: None,
    };

    let pool = TapoControlPool::new();
    let mut cam1 = make_child_cam(&child_a_id);
    let mut cam2 = make_child_cam(&child_b_id);
    let out1 = enrich_camera_with_pool(&mut cam1, &pool);
    let out2 = enrich_camera_with_pool(&mut cam2, &pool);
    assert!(out1.enriched && out2.enriched);
    assert_eq!(pool.len(), 1);
    let id_before = out2.child_identity.unwrap();

    let key = TapoControlKey::from_camera_config(&cam1.config, cam1.config.tapo.as_ref().unwrap());
    let (_, _, c1) = pool.get_or_create_for_camera(&cam1.config).unwrap();
    let (_, _, c2) = pool.get_or_create_for_camera(&cam2.config).unwrap();
    assert!(Arc::ptr_eq(&c1, &c2));
    assert_eq!(key.control_port, fake.legacy_address().port());

    fake.reverse_children_order();
    let mut cam2_reordered = make_child_cam(&child_b_id);
    let out2_after = enrich_camera_with_pool(&mut cam2_reordered, &pool);
    let id_after = out2_after.child_identity.unwrap();
    assert_eq!(id_before.stable_key(), id_after.stable_key());
    assert_ne!(id_before.tapo_index, id_after.tapo_index);

    let live_children = c1.child_devices(0).unwrap();
    let (direct_match, _) = resolve_hub_child(&live_children, &child_b_id, None, None).unwrap();
    assert_eq!(direct_match.device_id, child_b_id);
}

fn start_mock_rtsp_describe_server(allow_dual_lens: bool) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_mock_http_request(&mut stream);
            let first_line = req.lines().next().unwrap_or_default();
            let cseq = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("cseq").then(|| v.trim())
                })
                .unwrap_or("1");
            let is_known_stream = first_line.contains("/stream1")
                || first_line.contains("/stream2")
                || (allow_dual_lens
                    && (first_line.contains("/stream6") || first_line.contains("/stream7")));
            let resp = if is_known_stream {
                let sdp = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=Session streamed by \"TP-Link RTSP Server\"\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n";
                format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\nServer: TP-Link RTSP Server\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                    sdp.len()
                )
            } else {
                format!("RTSP/1.0 404 Not Found\r\nCSeq: {cseq}\r\nContent-Length: 0\r\n\r\n")
            };
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (port, handle)
}

#[test]
fn tapo_dual_lens_probes_stream6_7_only_when_opted_in_and_available() {
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (dual_rtsp_port, dual_handle) = start_mock_rtsp_describe_server(true);
    let make_cfg = |rtsp_port: u16, dual_lens: Option<bool>| {
        let mut cfg = tapo_camera_config(
            ip,
            None,
            TapoCameraConfig {
                dual_lens,
                ..TapoCameraConfig::default()
            },
        );
        cfg.main_rtsp_url = Some(format!("rtsp://127.0.0.1:{rtsp_port}/stream1"));
        cfg.sub_rtsp_url = Some(format!("rtsp://127.0.0.1:{rtsp_port}/stream2"));
        cfg
    };

    let map_off = query_cameras(&HashMap::from([(
        "cameras".to_owned(),
        vec![make_cfg(dual_rtsp_port, None)],
    )]));
    let cam_off = map_off.get(&ip).unwrap();
    assert!(!cam_off.profiles.iter().any(|p| {
        p.stream_uri
            .as_deref()
            .is_some_and(|u| u.contains("/stream6"))
    }));

    let map_on = query_cameras(&HashMap::from([(
        "cameras".to_owned(),
        vec![make_cfg(dual_rtsp_port, Some(true))],
    )]));
    let cam_on = map_on.get(&ip).unwrap();
    assert!(cam_on.profiles.iter().any(|p| {
        p.stream_uri
            .as_deref()
            .is_some_and(|u| u.contains("/stream6"))
    }));
    assert!(cam_on.profiles.iter().any(|p| {
        p.stream_uri
            .as_deref()
            .is_some_and(|u| u.contains("/stream7"))
    }));
    drop(dual_handle);

    let (single_rtsp_port, single_handle) = start_mock_rtsp_describe_server(false);
    let map_single = query_cameras(&HashMap::from([(
        "cameras".to_owned(),
        vec![make_cfg(single_rtsp_port, Some(true))],
    )]));
    let cam_single = map_single.get(&ip).unwrap();
    assert!(!cam_single.profiles.iter().any(|p| {
        p.stream_uri
            .as_deref()
            .is_some_and(|u| u.contains("/stream6"))
    }));
    assert!(!cam_single.profiles.iter().any(|p| {
        p.stream_uri
            .as_deref()
            .is_some_and(|u| u.contains("/stream7"))
    }));
    drop(single_handle);
}

fn read_mock_http_request(stream: &mut std::net::TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 1024];
    let mut expected_total = None;
    for _ in 0..64 {
        let Ok(n) = stream.read(&mut chunk) else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if expected_total.is_none()
            && let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&buf[..hdr_end]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0)
                .min(64 * 1024);
            expected_total = Some(hdr_end + 4 + content_len);
        }
        if let Some(total) = expected_total
            && buf.len() >= total
        {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[test]
fn tapo_onvif_probe_captures_ptz_tokens_and_16000hz_audio_rate() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        for _ in 0..7 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_mock_http_request(&mut stream);
            let body = mock_tapo_onvif_response(&req, port);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let cfg = tapo_camera_config(ip, Some(port), TapoCameraConfig::default());
    let queried = query_cameras(&HashMap::from([("cameras".to_owned(), vec![cfg])]));
    drop(handle);

    let camera = queried.get(&ip).unwrap();
    assert_eq!(camera.device.model.as_deref(), Some("Tapo C200"));
    assert_eq!(
        camera.profiles[0].audio.as_ref().unwrap().sample_rate,
        Some(16_000)
    );
    assert!(camera.capabilities.ptz);
    let onvif_ptz = camera.ptz.as_ref().unwrap().onvif.as_ref().unwrap();
    assert_eq!(
        onvif_ptz.service_url,
        format!("http://127.0.0.1:{port}/onvif/ptz_service")
    );
    assert_eq!(onvif_ptz.profile_token, "profile_1");
    assert_eq!(onvif_ptz.node_token.as_deref(), Some("PTZNODETOKEN"));
}

fn mock_tapo_onvif_response(req: &str, port: u16) -> String {
    let inner = if req.contains("GetServices") {
        format!(
            "<tds:GetServicesResponse>\
             <tds:Service><tds:Namespace>http://www.onvif.org/ver10/media/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{port}/onvif/media_service</tds:XAddr><tds:Version><tt:Major>1</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>\
             <tds:Service><tds:Namespace>http://www.onvif.org/ver20/ptz/wsdl</tds:Namespace><tds:XAddr>http://127.0.0.1:{port}/onvif/ptz_service</tds:XAddr><tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>\
             </tds:GetServicesResponse>"
        )
    } else if req.contains("GetDeviceInformation") {
        "<tds:GetDeviceInformationResponse><tds:Manufacturer>tp-link</tds:Manufacturer><tds:Model>Tapo C200</tds:Model><tds:FirmwareVersion>1.4.6</tds:FirmwareVersion><tds:SerialNumber>74614d71</tds:SerialNumber><tds:HardwareId>5.0</tds:HardwareId></tds:GetDeviceInformationResponse>".to_owned()
    } else if req.contains("GetProfiles") {
        "<trt:GetProfilesResponse><trt:Profiles token=\"profile_1\"><tt:Name>mainStream</tt:Name>\
         <tt:AudioEncoderConfiguration token=\"audio_1\"><tt:Name>G711</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>G711</tt:Encoding><tt:Bitrate>64</tt:Bitrate><tt:SampleRate>16000</tt:SampleRate><tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type></tt:Address><tt:Port>0</tt:Port><tt:TTL>0</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT60S</tt:SessionTimeout></tt:AudioEncoderConfiguration>\
         <tt:PTZConfiguration token=\"PTZTOKEN\"><tt:Name>PTZ</tt:Name><tt:UseCount>1</tt:UseCount><tt:NodeToken>PTZNODETOKEN</tt:NodeToken><tt:DefaultContinuousPanTiltVelocitySpace>http://www.onvif.org/ver10/tptz/PanTiltSpaces/VelocityGenericSpace</tt:DefaultContinuousPanTiltVelocitySpace></tt:PTZConfiguration>\
         </trt:Profiles></trt:GetProfilesResponse>".to_owned()
    } else if req.contains("GetStreamUri") {
        "<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://127.0.0.1:554/stream1</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetStreamUriResponse>".to_owned()
    } else if req.contains("GetNetworkInterfaces") {
        "<tds:GetNetworkInterfacesResponse/>".to_owned()
    } else if req.contains("GetHostname") {
        "<tds:GetHostnameResponse><tds:HostnameInformation><tt:FromDHCP>false</tt:FromDHCP><tt:Name>tapo-c200</tt:Name></tds:HostnameInformation></tds:GetHostnameResponse>".to_owned()
    } else {
        "<tds:GetScopesResponse/>".to_owned()
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><s:Envelope xmlns:s=\"http://www.onvif.org/2003/05/soap-envelope\" xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\" xmlns:trt=\"http://www.onvif.org/ver10/media/wsdl\" xmlns:tt=\"http://www.onvif.org/ver10/schema\"><s:Body>{inner}</s:Body></s:Envelope>"
    )
}
