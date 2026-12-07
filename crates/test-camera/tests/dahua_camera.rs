use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use keeppeek::cameras::{
    CameraBackend, CameraConfig, CameraRecordingMode, CameraTransport, EventRecordingStream,
    LiveAudioSettings, RecordedAudioSettings, VideoEncoding, events::EventConfig, query_cameras,
};
use test_camera::TestCameraBuilder;
use test_camera::dahua::{DeviceProfile, FakeDahua, Reply};

const TEST_SECRET: &str = "camera-secret-phrase-93";

fn fixture_mp4() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("cc-4k-640x360-h265.mp4")
}

fn config_for(
    conn: &test_camera::ConnectionInfo,
    manufacturer: Option<&str>,
    main_rtsp_url: Option<String>,
    sub_rtsp_url: Option<String>,
) -> CameraConfig {
    CameraConfig {
        ip: IpAddr::V4(conn.ip()),
        name: Some("dahua-test".to_owned()),
        display_name: None,
        manufacturer: manufacturer.map(str::to_owned),
        username: "operator".to_owned(),
        password: TEST_SECRET.to_owned(),
        onvif_port: Some(conn.onvif_port()),
        http_port: conn.http_port(),
        main_rtsp_url,
        sub_rtsp_url,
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
        tapo: None,
    }
}

#[test]
fn end_to_end_onvif_and_dahua_cgi_enrichment_preserves_urls_and_falls_back_on_cgi_error() {
    let mp4 = fixture_mp4();

    // 1) EmpireTech IPC-T54IR-ZE-S3 reporting Manufacturer="General" is claimed and enriched without replacing ONVIF URIs.
    let cam = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("operator", TEST_SECRET)
        .dahua_http(DeviceProfile::ipc_t54ir_ze_s3())
        .start()
        .unwrap();
    let conn = cam.connection();
    let mut configs = HashMap::new();
    configs.insert(
        "cameras".to_owned(),
        vec![config_for(conn, None, None, None)],
    );
    let queried = query_cameras(&configs);
    let camera = queried.get(&IpAddr::V4(conn.ip())).unwrap();

    assert_eq!(camera.reported_manufacturer.as_deref(), Some("General"));
    assert_eq!(camera.device.model.as_deref(), Some("IPC-T54IR-ZE-S3"));
    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some(conn.main_stream_url())
    );
    assert_eq!(
        camera.profiles[1].stream_uri.as_deref(),
        Some(conn.sub_stream_url())
    );
    assert!(!camera.capabilities.two_way_audio);
    assert!(!camera.capabilities.ptz);
    assert!(camera.capabilities.events);
    assert!(camera.capabilities.imaging);
    assert!(cam.dahua_http().unwrap().config_writes().is_empty());
    assert!(!format!("{camera:?}").contains(TEST_SECRET));
    assert!(
        !camera
            .profiles
            .iter()
            .filter_map(|profile| profile.stream_uri.as_deref())
            .any(|uri| uri.contains(TEST_SECRET))
    );

    // 2) Failing CGI still leaves ONVIF camera fully usable.
    let failing = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("operator", TEST_SECRET)
        .dahua_http(
            FakeDahua::builder()
                .profile(DeviceProfile::ipc_t54ir_ze_s3())
                .endpoint_reply(
                    "/cgi-bin/magicBox.cgi",
                    Reply::http(500, "text/plain", "Internal Error"),
                )
                .endpoint_reply(
                    "/cgi-bin/configManager.cgi",
                    Reply::http(500, "text/plain", "Internal Error"),
                )
                .endpoint_reply(
                    "/cgi-bin/encode.cgi",
                    Reply::http(500, "text/plain", "Internal Error"),
                ),
        )
        .start()
        .unwrap();
    let fconn = failing.connection();
    let mut failing_configs = HashMap::new();
    failing_configs.insert(
        "cameras".to_owned(),
        vec![config_for(fconn, None, None, None)],
    );
    let queried_failing = query_cameras(&failing_configs);
    let fallback_cam = queried_failing.get(&IpAddr::V4(fconn.ip())).unwrap();
    assert_eq!(
        fallback_cam.profiles[0].stream_uri.as_deref(),
        Some(fconn.main_stream_url())
    );
    assert_eq!(
        fallback_cam.profiles[1].stream_uri.as_deref(),
        Some(fconn.sub_stream_url())
    );
}

#[test]
fn manual_rtsp_urls_and_nvr_channel_three_survive_enrichment_with_zero_disk_writes() {
    let mp4 = fixture_mp4();
    let nvr = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("operator", TEST_SECRET)
        .dahua_http(DeviceProfile::nvr(4))
        .start()
        .unwrap();
    let conn = nvr.connection();
    let manual_main = format!(
        "rtsp://{}:{}/cam/realmonitor?channel=3&subtype=0",
        conn.ip(),
        8554
    );
    let manual_sub = format!(
        "rtsp://{}:{}/cam/realmonitor?channel=3&subtype=1",
        conn.ip(),
        8554
    );
    let mut configs = HashMap::new();
    configs.insert(
        "cameras".to_owned(),
        vec![config_for(
            conn,
            Some("Dahua"),
            Some(manual_main.clone()),
            Some(manual_sub.clone()),
        )],
    );
    let queried = query_cameras(&configs);
    let camera = queried.get(&IpAddr::V4(conn.ip())).unwrap();

    assert_eq!(
        camera.profiles[0].stream_uri.as_deref(),
        Some(manual_main.as_str())
    );
    assert_eq!(
        camera.profiles[1].stream_uri.as_deref(),
        Some(manual_sub.as_str())
    );
    assert_eq!(
        camera.profiles[0].video.as_ref().unwrap().encoding,
        VideoEncoding::H265
    );
    assert_eq!(
        keeppeek::dahua::Route::for_camera(camera)
            .unwrap()
            .channel
            .one_based(),
        3
    );
    assert!(nvr.dahua_http().unwrap().config_writes().is_empty());
    assert!(!format!("{camera:?}").contains(TEST_SECRET));
}
