use std::net::IpAddr;

use keeppeek::cameras::dahua::enrich_camera;
use keeppeek::cameras::{
    Camera, CameraBackend, CameraCapabilities, CameraConfig, CameraPorts, DeviceInfo, MediaProfile,
    VideoEncoding,
};
use test_dahua::{DeviceProfile, FakeDahua, Reply};

const TEST_SECRET: &str = "super-secret-password-93";

fn base_camera(http_port: Option<u16>, manufacturer: Option<&str>) -> Camera {
    let mut config: CameraConfig = toml::from_str(&format!(
        "ip = '127.0.0.1'\nusername = 'operator'\npassword = '{TEST_SECRET}'\n"
    ))
    .unwrap();
    config.http_port = http_port;
    config.manufacturer = manufacturer.map(str::to_owned);
    Camera {
        config,
        device: DeviceInfo {
            manufacturer: Some("General".to_owned()),
            model: Some("IPC-T54IR-ZE-S3".to_owned()),
            firmware_version: Some("onvif-fw".to_owned()),
            serial_number: Some("onvif-serial".to_owned()),
            hardware_id: None,
            p2p_uid: None,
        },
        reported_manufacturer: Some("General".to_owned()),
        hostname: None,
        mac_address: None,
        ports: CameraPorts {
            rtsp: Some(554),
            onvif: Some(8000),
            ..CameraPorts::default()
        },
        capabilities: CameraCapabilities::default(),
        event_service: None,
        profiles: vec![
            MediaProfile {
                token: "Profile000_MainStream".to_owned(),
                name: "mainStream".to_owned(),
                stream_uri: Some("rtsp://127.0.0.1:554/onvif/main".to_owned()),
                snapshot_uri: None,
                video: None,
                audio: None,
            },
            MediaProfile {
                token: "Profile001_SubStream".to_owned(),
                name: "subStream".to_owned(),
                stream_uri: Some("rtsp://127.0.0.1:554/onvif/sub".to_owned()),
                snapshot_uri: None,
                video: None,
                audio: None,
            },
        ],
        is_reolink: false,
        ptz: None,
        imaging: None,
    }
}

#[test]
fn onvif_fallback_preserved_when_cgi_fails_and_no_secrets_leak() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .credentials("operator", "different-password")
        .start()
        .unwrap();

    let mut camera = base_camera(Some(server.address().port()), None);
    enrich_camera(&mut camera);

    assert_eq!(camera.device.manufacturer.as_deref(), Some("General"));
    assert_eq!(camera.device.model.as_deref(), Some("IPC-T54IR-ZE-S3"));
    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:554/onvif/main")
    );
    assert_eq!(
        camera.profiles[1].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:554/onvif/sub")
    );
    assert!(!camera.capabilities.two_way_audio);
    assert!(!camera.capabilities.ptz);

    let debug = format!("{camera:?}");
    assert!(!debug.contains(TEST_SECRET));
}

#[test]
fn cgi_enrichment_preserves_valid_onvif_urls_and_respects_capabilities() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .credentials("operator", TEST_SECRET)
        .start()
        .unwrap();

    let mut camera = base_camera(Some(server.address().port()), None);
    enrich_camera(&mut camera);

    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:554/onvif/main")
    );
    assert_eq!(
        camera.profiles[1].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:554/onvif/sub")
    );
    assert_eq!(
        camera.profiles[0].video.as_ref().unwrap().encoding,
        VideoEncoding::H265
    );
    assert_eq!(camera.profiles[0].video.as_ref().unwrap().width, 2688);
    assert_eq!(camera.profiles[0].video.as_ref().unwrap().height, 1520);
    assert!(camera.capabilities.audio);
    assert!(camera.capabilities.events);
    assert!(camera.capabilities.imaging);
    assert!(!camera.capabilities.two_way_audio);
    assert!(!camera.capabilities.ptz);
    assert!(server.config_writes().is_empty());

    let serialized_device = serde_json::to_string(&camera.device).unwrap();
    assert!(!serialized_device.contains(TEST_SECRET));
}

#[test]
fn manual_rtsp_urls_take_precedence_and_nvr_channel_gt_one_is_enriched() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::nvr(4))
        .credentials("operator", TEST_SECRET)
        .start()
        .unwrap();

    let mut camera = base_camera(Some(server.address().port()), Some("Dahua"));
    camera.profiles.clear();
    camera.config.main_rtsp_url =
        Some("rtsp://127.0.0.1:8554/cam/realmonitor?channel=3&subtype=0".to_owned());
    camera.config.sub_rtsp_url = None;
    enrich_camera(&mut camera);

    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:8554/cam/realmonitor?channel=3&subtype=0")
    );
    assert_eq!(
        camera.profiles[1].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:8554/cam/realmonitor?channel=3&subtype=1")
    );
    assert_eq!(camera.ports.rtsp, Some(8554));
    assert!(server.config_writes().is_empty());
    let debug = format!("{camera:?}");
    assert!(!debug.contains(TEST_SECRET));

    // Manual NVR channel URL takes precedence even when stale ONVIF profiles report channel=1.
    let mut override_cam = base_camera(Some(server.address().port()), Some("Dahua"));
    override_cam.profiles[0].stream_uri =
        Some("rtsp://127.0.0.1:554/cam/realmonitor?channel=1&subtype=0".to_owned());
    override_cam.profiles[1].stream_uri =
        Some("rtsp://127.0.0.1:554/cam/realmonitor?channel=1&subtype=1".to_owned());
    override_cam.config.main_rtsp_url =
        Some("rtsp://127.0.0.1:8554/cam/realmonitor?channel=3&subtype=0".to_owned());
    enrich_camera(&mut override_cam);
    assert_eq!(
        override_cam.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1:8554/cam/realmonitor?channel=3&subtype=0")
    );
    assert!(override_cam.capabilities.events);
}

#[test]
fn non_fatal_endpoint_failures_still_enrich_surviving_capabilities() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ptz())
        .credentials("operator", TEST_SECRET)
        .endpoint_reply(
            "/cgi-bin/configManager.cgi",
            Reply::http(404, "text/plain", "Not Found"),
        )
        .endpoint_reply(
            "/cgi-bin/devAudioOutput.cgi",
            Reply::http(404, "text/plain", "Not Found"),
        )
        .start()
        .unwrap();

    let mut camera = base_camera(Some(server.address().port()), Some("Dahua"));
    camera.device.model = None;
    camera.profiles.clear();
    enrich_camera(&mut camera);

    assert_eq!(camera.device.model.as_deref(), Some("SD49225XA-HNR"));
    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some("rtsp://127.0.0.1/cam/realmonitor?channel=1&subtype=0")
    );
    assert!(camera.capabilities.ptz);
    assert_eq!(camera.ptz.as_ref().unwrap().presets.len(), 2);
    assert!(!camera.capabilities.two_way_audio);
    assert!(!camera.capabilities.imaging);
    assert!(server.config_writes().is_empty());
}

#[test]
fn reolink_and_unknown_amcrest_without_probe_are_not_enriched() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials("operator", TEST_SECRET)
        .start()
        .unwrap();

    let mut reolink = base_camera(Some(server.address().port()), Some("Dahua"));
    reolink.is_reolink = true;
    reolink.config.backend = CameraBackend::ReoProto;
    enrich_camera(&mut reolink);
    assert!(server.requests().is_empty());

    // Amcrest/Lorex/Imou must not be claimed solely from ONVIF names.
    let route_unknown = keeppeek::dahua::Route::for_control(
        &CameraConfig {
            ip: "127.0.0.1".parse::<IpAddr>().unwrap(),
            name: None,
            display_name: None,
            manufacturer: Some("Amcrest".to_owned()),
            username: "operator".to_owned(),
            password: TEST_SECRET.to_owned(),
            onvif_port: None,
            http_port: Some(server.address().port()),
            main_rtsp_url: Some("rtsp://127.0.0.1/live".to_owned()),
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Auto,
            transport: keeppeek::cameras::CameraTransport::Tcp,
            events: Default::default(),
            record_generic_motion_events: false,
            recording_mode: Default::default(),
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        },
        None,
        Some("Amcrest"),
    );
    assert!(route_unknown.is_none());
}
