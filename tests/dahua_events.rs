use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use dahua::Channel;
use dahua::events::Event;
use keeppeek::cameras::events::EventMode;
use keeppeek::cameras::{
    Camera, CameraBackend, CameraCapabilities, CameraConfig, CameraPorts, DeviceInfo, MediaProfile,
};
use keeppeek::dahua::{Route, lifecycle::Tracker, spawn};
use keeppeek::keeppeek::KeepPeekEvent;
use keeppeek::shutdown::Shutdown;
use test_dahua::{DeviceProfile, EventPart, EventScript, FakeDahua, Reply};

fn test_camera(http_port: u16, channel: u32, generic_motion: bool) -> Camera {
    let mut config: CameraConfig = toml::from_str(&format!(
        "ip = '127.0.0.1'\nmanufacturer = 'Dahua'\nusername = 'operator'\npassword = 'test-secret'\nhttp_port = {http_port}\n"
    ))
    .unwrap();
    config.record_generic_motion_events = generic_motion;
    Camera {
        config,
        device: DeviceInfo::default(),
        reported_manufacturer: None,
        hostname: None,
        mac_address: None,
        ports: CameraPorts::default(),
        capabilities: CameraCapabilities::default(),
        event_service: None,
        profiles: vec![MediaProfile {
            token: "main".to_owned(),
            name: "Main".to_owned(),
            stream_uri: Some(format!(
                "rtsp://127.0.0.1/cam/realmonitor?channel={channel}&subtype=0"
            )),
            snapshot_uri: None,
            video: None,
            audio: None,
        }],
        is_reolink: false,
        ptz: None,
        imaging: None,
    }
}

fn parse_event(raw: &str) -> Event {
    Event::parse(raw.as_bytes()).unwrap()
}

#[test]
fn route_selection_handles_brands_channels_conflicts_and_exclusions() {
    let mut cam = test_camera(8080, 3, false);
    let route = Route::for_camera(&cam).unwrap();
    assert_eq!(route.origin, "http://127.0.0.1:8080");
    assert_eq!(route.channel.one_based(), 3);

    cam.config.sub_rtsp_url =
        Some("rtsp://127.0.0.1/cam/realmonitor?channel=2&subtype=1".to_owned());
    assert!(Route::for_camera(&cam).is_none());

    cam.config.sub_rtsp_url = None;
    cam.config.manufacturer = Some("Hikvision".to_owned());
    assert!(Route::for_camera(&cam).is_none());

    cam.config.manufacturer = Some("EmpireTech".to_owned());
    assert!(Route::for_camera(&cam).is_some());

    cam.config.backend = CameraBackend::ReoProto;
    assert!(Route::for_camera(&cam).is_none());
    cam.config.backend = CameraBackend::Auto;

    cam.is_reolink = true;
    assert!(Route::for_camera(&cam).is_none());
    cam.is_reolink = false;

    cam.config.username.clear();
    assert!(Route::for_camera(&cam).is_none());
}

#[test]
fn lifecycle_normalizes_all_supported_codes_and_respects_generic_motion_gate() {
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20));
    let ch1 = Channel::new(1).unwrap();
    let now = Instant::now();

    let mut gated = Tracker::new(ip, ch1, false);
    let motion =
        parse_event("Code=VideoMotion;action=Start;index=0;data={\"RegionName\":[\"R1\"]}");
    assert!(!gated.apply(&motion, now, 1000).unwrap().activity);
    assert!(gated.active_count() == 0);

    let cases = [
        (
            "Code=VideoMotionInfo;action=Start;index=0;data={\"SmartMotion\":[\"Human\"],\"UTC\":1700000001}",
            "person",
        ),
        ("Code=AudioMutation;action=Start;index=0", "sound"),
        ("Code=SmartMotionHuman;action=Start;index=0", "person"),
        ("Code=SmartMotionVehicle;action=Start;index=0", "vehicle"),
        (
            "Code=CrossLineDetection;action=Start;index=0;data={\"RuleName\":\"Gate\"}",
            "line_crossing",
        ),
        (
            "Code=CrossRegionDetection;action=Start;index=0;data={\"RuleName\":\"Yard\"}",
            "intrusion",
        ),
        (
            "Code=FaceDetection;action=Start;index=0;data={\"ObjectID\":42}",
            "face",
        ),
        ("Code=VideoBlind;action=Start;index=0", "tamper"),
        ("Code=VideoLoss;action=Start;index=0", "video_loss"),
        ("Code=AlarmLocal;action=Start;index=0", "alarm"),
        (
            "Code=Invite;action=Start;index=0;data={\"CallID\":\"101\"}",
            "doorbell",
        ),
        (
            "Code=CallNoAnswered;action=Pulse;index=0;data={\"CallID\":\"102\"}",
            "doorbell",
        ),
        (
            "Code=Hangup;action=Pulse;index=0;data={\"CallID\":\"101\"}",
            "doorbell",
        ),
        ("Code=BackKeyLight;action=Pulse;index=0", "doorbell"),
        (
            "Code=AccessControl;action=Start;index=0;data={\"Method\":1}",
            "access_control",
        ),
    ];

    for (index, (raw, expected_kind)) in cases.iter().enumerate() {
        let outcome = gated
            .apply(&parse_event(raw), now, 2000 + i64::try_from(index).unwrap())
            .unwrap();
        assert!(outcome.activity, "expected activity for {raw}");
        let KeepPeekEvent::TimelineEventStarted { event } = &outcome.changes[0] else {
            panic!("expected TimelineEventStarted for {raw}");
        };
        assert_eq!(event.kind, *expected_kind, "for {raw}");
    }

    let unknown = parse_event("Code=FutureVendorMagic;action=Start;index=0");
    let unknown_outcome = gated.apply(&unknown, now, 9000).unwrap();
    assert!(!unknown_outcome.activity);
    assert!(unknown_outcome.changes.is_empty());
}

#[test]
fn reconnect_dedupe_prevents_duplicate_starts_for_replayed_events() {
    let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 21));
    let ch1 = Channel::new(1).unwrap();
    let mut tracker = Tracker::new(ip, ch1, true);
    let now = Instant::now();

    let start_t1 = parse_event(
        "Code=VideoMotion;action=Start;index=0;data={\"RegionName\":[\"ZoneA\"],\"UTC\":1700000100}",
    );
    let first = tracker.apply(&start_t1, now, 1_000).unwrap();
    assert_eq!(first.changes.len(), 1);
    let KeepPeekEvent::TimelineEventStarted { event } = &first.changes[0] else {
        panic!("expected start");
    };
    assert_eq!(event.payload.as_ref().unwrap()["camera_time"], "1700000100");

    // Disconnect closes active span cleanly.
    let closed = tracker.disconnect();
    assert_eq!(closed.len(), 1);
    assert!(matches!(
        closed[0],
        KeepPeekEvent::TimelineEventEnded { .. }
    ));

    // Replaying the same camera_time on reconnect must not emit a duplicate start.
    let replay = tracker
        .apply(&start_t1, now + Duration::from_secs(2), 2_000)
        .unwrap();
    assert!(replay.changes.is_empty());

    // A newer camera_time opens a fresh span.
    let start_t2 = parse_event(
        "Code=VideoMotion;action=Start;index=0;data={\"RegionName\":[\"ZoneA\"],\"UTC\":1700000200}",
    );
    let fresh = tracker
        .apply(&start_t2, now + Duration::from_secs(3), 3_000)
        .unwrap();
    assert_eq!(fresh.changes.len(), 1);
}

#[test]
fn worker_handles_multipart_quirks_nvr_channel_isolation_and_clean_shutdown() {
    let script = EventScript::new()
        .boundary("myboundary", true)
        .inject_http_10_ok()
        // Channel 1 (index=0) must be ignored by a channel 2 worker.
        .part(EventPart::smart_motion_human(0, true))
        // Channel 2 (index=1) with omitted blank line quirk must be delivered.
        .part(EventPart::smart_motion_human(1, true).omit_header_blank_line(true))
        .inject_http_11_ok()
        .part(EventPart::smart_motion_human(1, false).omit_header_blank_line(true))
        .fragmented(1)
        .unwrap()
        .hold_open(true);

    let server = FakeDahua::builder()
        .profile(DeviceProfile::nvr(4))
        .credentials("operator", "test-secret")
        .event_scripts([script])
        .start()
        .unwrap();

    let mut cam = test_camera(server.address().port(), 2, false);
    cam.config.events.snapshots = false;
    let shutdown = Shutdown::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let worker = spawn(&cam, tx, None, shutdown.clone(), || {})
        .unwrap()
        .unwrap();

    let KeepPeekEvent::TimelineEventStarted { event: started } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected channel 2 TimelineEventStarted");
    };
    assert_eq!(started.kind, "person");
    assert_eq!(started.payload.as_ref().unwrap()["channel_id"], 2);

    let KeepPeekEvent::TimelineEventEnded { id, .. } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected channel 2 TimelineEventEnded");
    };
    assert_eq!(id, started.id);
    assert!(rx.try_recv().is_err());

    let before = Instant::now();
    shutdown.cancel();
    worker.join().unwrap();
    assert!(before.elapsed() < Duration::from_secs(2));
}

#[test]
fn worker_404_in_auto_mode_closes_active_spans_and_invokes_fallback() {
    let stream1 = EventScript::new()
        .part(EventPart::smart_motion_human(0, true))
        .hold_open(false);
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials("operator", "test-secret")
        .event_scripts([stream1])
        .start()
        .unwrap();

    let mut cam = test_camera(server.address().port(), 1, false);
    cam.config.events.mode = EventMode::Auto;
    cam.config.events.snapshots = false;
    let fallback_called = Arc::new(AtomicBool::new(false));
    let fallback_flag = Arc::clone(&fallback_called);
    let shutdown = Shutdown::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let worker = spawn(&cam, tx, None, shutdown.clone(), move || {
        fallback_flag.store(true, Ordering::Release);
    })
    .unwrap()
    .unwrap();

    // First connection emits Start, then disconnects cleanly -> worker emits Ended.
    let KeepPeekEvent::TimelineEventStarted { event } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventStarted");
    };
    let KeepPeekEvent::TimelineEventEnded { id, .. } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventEnded on disconnect");
    };
    assert_eq!(id, event.id);

    // Override eventManager.cgi to 404 before reconnect completes.
    server
        .set_endpoint_reply(
            "/cgi-bin/eventManager.cgi",
            Reply::http(404, "text/plain", "Not Found"),
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(worker.is_finished());
    worker.join().unwrap();
    assert!(fallback_called.load(Ordering::Acquire));
    shutdown.cancel();
}

#[test]
fn invalid_credentials_stop_worker_without_retrying_or_calling_fallback() {
    let server = FakeDahua::builder()
        .credentials("operator", "wrong-secret")
        .start()
        .unwrap();

    let mut cam = test_camera(server.address().port(), 1, false);
    cam.config.events.snapshots = false;
    let fallback_called = Arc::new(AtomicBool::new(false));
    let fallback_flag = Arc::clone(&fallback_called);
    let shutdown = Shutdown::new();
    let (tx, _rx) = mpsc::sync_channel(16);
    let worker = spawn(&cam, tx, None, shutdown.clone(), move || {
        fallback_flag.store(true, Ordering::Release);
    })
    .unwrap()
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(worker.is_finished());
    worker.join().unwrap();
    assert!(!fallback_called.load(Ordering::Acquire));
    shutdown.cancel();
}

#[test]
fn snapshot_failure_does_not_drop_or_halt_event_stream() {
    let script = EventScript::new()
        .part(EventPart::smart_motion_human(0, true))
        .part(EventPart::smart_motion_human(0, false))
        .hold_open(true);
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials("operator", "test-secret")
        .endpoint_reply(
            "/cgi-bin/snapshot.cgi",
            Reply::http(500, "text/plain", "snapshot failed"),
        )
        .event_scripts([script])
        .start()
        .unwrap();

    let mut cam = test_camera(server.address().port(), 1, false);
    cam.config.events.snapshots = true;
    let shutdown = Shutdown::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let worker = spawn(&cam, tx, None, shutdown.clone(), || {})
        .unwrap()
        .unwrap();

    let KeepPeekEvent::TimelineEventStarted { event } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventStarted");
    };
    let KeepPeekEvent::TimelineEventEnded { id, .. } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventEnded even when snapshot fails");
    };
    assert_eq!(id, event.id);

    // Wait briefly to confirm snapshot failure did not emit invalid thumbnail.
    thread::sleep(Duration::from_millis(150));
    assert!(rx.try_recv().is_err());

    shutdown.cancel();
    worker.join().unwrap();
}

#[test]
fn valid_snapshot_attaches_thumbnail_for_started_event() {
    let script = EventScript::new()
        .part(EventPart::smart_motion_human(0, true))
        .hold_open(true);
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials("operator", "test-secret")
        .event_scripts([script])
        .start()
        .unwrap();

    let mut cam = test_camera(server.address().port(), 1, false);
    cam.config.events.snapshots = true;
    let shutdown = Shutdown::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let worker = spawn(&cam, tx, None, shutdown.clone(), || {})
        .unwrap()
        .unwrap();

    let KeepPeekEvent::TimelineEventStarted { event } =
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventStarted");
    };
    let KeepPeekEvent::TimelineEventThumbnail {
        camera_id,
        event_id,
        jpeg,
    } = rx.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventThumbnail");
    };
    assert_eq!(camera_id, "127.0.0.1");
    assert_eq!(event_id, event.id);
    let decoded = image::ImageReader::with_format(Cursor::new(&jpeg), image::ImageFormat::Jpeg)
        .decode()
        .unwrap();
    assert!(decoded.width() > 0 && decoded.height() > 0);

    shutdown.cancel();
    worker.join().unwrap();
}
