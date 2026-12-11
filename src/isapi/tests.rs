use super::{Route, spawn_with_context};
use crate::cameras::{
    Camera, CameraCapabilities, CameraConfig, CameraPorts, DeviceInfo, MediaProfile,
};
use crate::keeppeek::KeepPeekEvent;
use crate::shutdown::Shutdown;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use test_hikvision::{EventPart, FakeHikvision, Reply};

fn camera() -> Camera {
    Camera {
        config: toml::from_str::<CameraConfig>(
            "ip='127.0.0.1'\nmanufacturer='ANNKE'\nusername='operator'\npassword='test-secret'\n",
        )
        .unwrap(),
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
            stream_uri: Some("rtsp://127.0.0.1/Streaming/Channels/101".to_owned()),
            snapshot_uri: None,
            video: None,
            audio: None,
        }],
        is_reolink: false,
        ptz: None,
        imaging: None,
    }
}

#[test]
fn route_uses_known_identity_or_channel_path_but_never_duplicates_reolink_events() {
    let mut camera = camera();
    camera.config.http_port = Some(8080);
    let route = Route::for_camera(&camera).unwrap();
    assert!(!camera.capabilities.events);
    assert_eq!(route.channel, 1);
    assert_eq!(route.origin, "http://127.0.0.1:8080");
    camera.config.manufacturer = None;
    camera.profiles[0].stream_uri = Some("rtsp://127.0.0.1/Streaming/Channels/201".to_owned());
    assert_eq!(Route::for_camera(&camera).unwrap().channel, 2);
    camera.profiles[0].stream_uri = Some("rtsp://127.0.0.1/main".to_owned());
    assert!(Route::for_camera(&camera).is_none());
    assert!(!camera.capabilities.events);
    camera.config.manufacturer = Some("Hikvision".to_owned());
    assert!(Route::for_camera(&camera).is_some());
    camera.is_reolink = true;
    assert!(Route::for_camera(&camera).is_none());
}

#[test]
fn worker_reconnects_coalesces_events_and_stops_without_waiting_for_camera_data() {
    let server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .alert_streams([
            Reply::alert(
                [
                    EventPart::motion(true),
                    EventPart::motion(true),
                    EventPart::motion(false),
                ],
                false,
            ),
            Reply::alert([EventPart::motion(true)], false).hold_open(),
        ])
        .start()
        .unwrap();
    let mut camera = camera();
    camera.config.http_port = Some(server.address().port());
    camera.config.events.snapshots = false;
    let shutdown = Shutdown::new();
    let (sender, receiver) = mpsc::sync_channel(16);
    let worker = spawn_with_context(&camera, sender, None, None, None, shutdown.clone(), || {})
        .unwrap()
        .unwrap();
    let first = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let clear = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let KeepPeekEvent::TimelineEventStarted { event: first } = first else {
        panic!("expected first start")
    };
    let KeepPeekEvent::TimelineEventEnded { id, .. } = clear else {
        panic!("expected explicit clear")
    };
    let KeepPeekEvent::TimelineEventStarted { event: second } = second else {
        panic!("expected reconnected start")
    };
    assert_eq!(first.kind, "person");
    assert_eq!(first.id, id);
    assert_ne!(first.id, second.id);
    let before = Instant::now();
    shutdown.cancel();
    worker.join().unwrap();
    assert!(before.elapsed() < Duration::from_secs(2));
    assert_eq!(
        server
            .requests()
            .iter()
            .filter(|request| request.authenticated())
            .count(),
        2
    );
}

#[test]
fn saturated_event_queue_is_bounded_and_counted() {
    let camera = camera();
    let (sender, _receiver) = mpsc::sync_channel(0);
    let mut worker = super::Worker {
        tracker: super::Tracker::new(camera.config.ip, 1, true),
        route: Route::for_camera(&camera).unwrap(),
        camera: camera.config,
        tx: sender,
        storage: None,
        events: None,
        privacy: None,
        snapshots: None,
        shutdown: Shutdown::new(),
        counts: super::Counts::default(),
        pending: std::collections::VecDeque::new(),
    };
    let before = Instant::now();
    assert!(
        worker
            .publish(vec![KeepPeekEvent::TimelineEventEnded {
                id: "test".to_owned(),
                end_time_ms: 1
            }])
            .is_err()
    );
    assert_eq!(worker.counts.dropped, 0);
    assert_eq!(worker.pending.len(), 1);
    assert!(before.elapsed() < Duration::from_secs(2));
}

#[test]
fn delayed_clear_is_delivered_in_order_after_queue_pressure_recovers() {
    let camera = camera();
    let (sender, receiver) = mpsc::sync_channel(1);
    sender
        .try_send(KeepPeekEvent::TimelineEventEnded {
            id: "existing".to_owned(),
            end_time_ms: 1,
        })
        .unwrap_or_else(|_| panic!("fixture queue should have capacity"));
    let mut worker = super::Worker {
        tracker: super::Tracker::new(camera.config.ip, 1, true),
        route: Route::for_camera(&camera).unwrap(),
        camera: camera.config,
        tx: sender,
        storage: None,
        events: None,
        privacy: None,
        snapshots: None,
        shutdown: Shutdown::new(),
        counts: super::Counts::default(),
        pending: std::collections::VecDeque::new(),
    };
    let clear = KeepPeekEvent::TimelineEventEnded {
        id: "delayed-clear".to_owned(),
        end_time_ms: 2000,
    };
    assert!(worker.publish(vec![clear]).is_err());
    assert_eq!(worker.pending.len(), 1);
    let KeepPeekEvent::TimelineEventEnded { id, .. } = receiver.try_recv().unwrap() else {
        panic!("expected existing event")
    };
    assert_eq!(id, "existing");
    worker.publish(Vec::new()).unwrap();
    let KeepPeekEvent::TimelineEventEnded { id, end_time_ms } = receiver.try_recv().unwrap() else {
        panic!("expected retained clear")
    };
    assert_eq!(id, "delayed-clear");
    assert_eq!(end_time_ms, 2000);
    assert!(worker.pending.is_empty());
    assert_eq!(worker.counts.transitions, 1);
    assert_eq!(worker.counts.dropped, 0);
}

#[test]
fn invalid_credentials_stop_the_worker_without_a_reconnect_loop() {
    let server = FakeHikvision::builder()
        .credentials("operator", "different-secret")
        .start()
        .unwrap();
    let mut camera = camera();
    camera.config.http_port = Some(server.address().port());
    camera.config.events.snapshots = false;
    let shutdown = Shutdown::new();
    let (sender, _receiver) = mpsc::sync_channel(16);
    let worker = spawn_with_context(&camera, sender, None, None, None, shutdown.clone(), || {})
        .unwrap()
        .unwrap();
    server.wait_for_requests(2, Duration::from_secs(3)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::park_timeout(Duration::from_millis(5));
    }
    let stopped = worker.is_finished();
    shutdown.cancel();
    worker.join().unwrap();
    assert!(
        stopped,
        "invalid credentials must not be retried by the worker"
    );
}

#[test]
fn worker_reports_live_evidence_and_attaches_fallback_snapshot_for_xml_only_events() {
    use crate::camera_events::Registry;
    use crate::privacy::PrivacyRegistry;
    use std::sync::Arc;

    let xml_only_vmd = EventPart::new(
        "application/xml",
        b"<EventNotificationAlert><eventType>VMD</eventType><eventState>active</eventState><channelID>1</channelID></EventNotificationAlert>",
    );
    let server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .alert_streams([Reply::alert([xml_only_vmd], false).hold_open()])
        .start()
        .unwrap();
    let mut camera = camera();
    camera.config.http_port = Some(server.address().port());
    camera.config.record_generic_motion_events = true;
    camera.config.events.snapshots = true;
    let events = Registry::default();
    let privacy = Arc::new(PrivacyRegistry::default());
    let shutdown = Shutdown::new();
    let (sender, receiver) = mpsc::sync_channel(16);
    let worker = super::spawn_with_context(
        &camera,
        sender,
        None,
        Some(events.clone()),
        Some(privacy),
        shutdown.clone(),
        || {},
    )
    .unwrap()
    .unwrap();

    let first = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let KeepPeekEvent::TimelineEventStarted { event } = first else {
        panic!("expected XML-only VMD TimelineEventStarted");
    };
    assert_eq!(event.kind, "motion");
    assert!(event.thumbnail_filename.is_none());

    let thumb = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    let KeepPeekEvent::TimelineEventThumbnail {
        camera_id,
        event_id,
        jpeg,
    } = thumb
    else {
        panic!("expected TimelineEventThumbnail for XML-only VMD event");
    };
    assert_eq!(camera_id, "127.0.0.1");
    assert_eq!(event_id, event.id);
    assert!(crate::storage::events::jpeg_dimensions(&jpeg).is_ok());

    let deadline = Instant::now() + Duration::from_secs(3);
    let evidence = loop {
        if let Some(ev) = events.snapshot(camera.config.ip)
            && ev.snapshots >= 1
            && ev.notifications >= 1
            && ev.kinds.iter().any(|k| k == "motion")
        {
            break ev;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for ISAPI Registry evidence"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(evidence.mode, "vendor");
    assert_eq!(evidence.state, "subscribed");
    assert_eq!(evidence.snapshots, 1);
    assert_eq!(evidence.snapshot_failures, 0);

    shutdown.cancel();
    worker.join().unwrap();
}

#[test]
fn vendor_mode_unsupported_preserves_vendor_evidence_instead_of_clearing_it() {
    use crate::camera_events::Registry;
    use crate::cameras::events::EventMode;

    let server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .alert_streams([Reply::http(
            404,
            "application/xml",
            "<ResponseStatus><statusCode>4</statusCode><subStatusCode>notSupport</subStatusCode></ResponseStatus>",
        )])
        .start()
        .unwrap();
    let mut camera = camera();
    camera.config.http_port = Some(server.address().port());
    camera.config.events.mode = EventMode::Vendor;
    camera.config.events.snapshots = false;
    let events = Registry::default();
    let shutdown = Shutdown::new();
    let (sender, _receiver) = mpsc::sync_channel(16);
    let worker = super::spawn_with_context(
        &camera,
        sender,
        None,
        Some(events.clone()),
        None,
        shutdown.clone(),
        || panic!("EventMode::Vendor must never invoke ONVIF fallback"),
    )
    .unwrap()
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(worker.is_finished());
    worker.join().unwrap();
    let evidence = events.snapshot(camera.config.ip).unwrap();
    assert_eq!(evidence.mode, "vendor");
    assert_eq!(evidence.state, "unsupported");
    shutdown.cancel();
}

#[test]
fn snapshot_worker_honors_privacy_prefetch_inflight_revocation_and_sub_to_main_fallback() {
    use crate::camera_events::Registry;
    use crate::privacy::{PrivacyRegistry, PrivacySchedule, PrivacyWindow};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    // 1) Pre-fetch privacy block skips HTTP snapshot and does not count snapshot_failures.
    let server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .start()
        .unwrap();
    let origin = server.origin();
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    let events = Registry::default();
    let privacy = Arc::new(PrivacyRegistry::default());
    privacy
        .replace_schedules(BTreeMap::from([(
            "127.0.0.1".to_owned(),
            PrivacySchedule {
                enabled: true,
                timezone: "UTC".to_owned(),
                windows: vec![
                    PrivacyWindow {
                        weekdays: (1..=7).collect(),
                        start: "00:00".to_owned(),
                        end: "12:00".to_owned(),
                    },
                    PrivacyWindow {
                        weekdays: (1..=7).collect(),
                        start: "12:00".to_owned(),
                        end: "00:00".to_owned(),
                    },
                ],
                temporary_override: None,
                keep_camera_connected: true,
            },
        )]))
        .unwrap();
    let (tx, rx) = mpsc::sync_channel(4);
    let shutdown = Shutdown::new();
    let config = super::snapshot::SnapshotWorkerConfig {
        origin: origin.clone(),
        username: "operator".to_owned(),
        password: "test-secret".to_owned(),
        channel: 1,
        ip,
        tx: tx.clone(),
        events: Some(events.clone()),
        privacy: Some(privacy),
        shutdown: shutdown.clone(),
    };
    let mut client = ::isapi::blocking::Client::new(
        &origin,
        ::isapi::Credentials::new("operator", "test-secret"),
    )
    .unwrap();
    super::snapshot::process_job(
        &mut client,
        &config,
        super::snapshot::SnapshotJob {
            camera_id: "127.0.0.1".to_owned(),
            event_id: "ev-prefetch".to_owned(),
        },
    );
    assert!(rx.try_recv().is_err());
    assert!(server.requests().is_empty());
    assert!(events.snapshot(ip).is_none());

    // 2) In-flight privacy alias change drops delivery without incrementing snapshot_failures.
    let open_privacy = Arc::new(PrivacyRegistry::default());
    open_privacy.set_alias("127.0.0.1".to_owned(), "front".to_owned());
    let permit = open_privacy.media_permit("127.0.0.1".into()).unwrap();
    open_privacy.set_alias("127.0.0.1".to_owned(), "other".to_owned());
    let suppressed_config = super::snapshot::SnapshotWorkerConfig {
        origin,
        username: "operator".to_owned(),
        password: "test-secret".to_owned(),
        channel: 1,
        ip,
        tx,
        events: Some(events.clone()),
        privacy: Some(open_privacy),
        shutdown,
    };
    super::snapshot::deliver_with_permit(
        &suppressed_config,
        Some(permit),
        super::snapshot::SnapshotJob {
            camera_id: "127.0.0.1".to_owned(),
            event_id: "ev-inflight".to_owned(),
        },
        vec![0xff, 0xd8, 0xff, 0xd9],
    );
    assert!(rx.try_recv().is_err());
    assert!(events.snapshot(ip).is_none());

    // 3) Substream (102) 404 falls back to mainstream (101) valid JPEG.
    let fallback_server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .replies([Reply::http(404, "application/xml", "<ResponseStatus><statusCode>4</statusCode><subStatusCode>notFound</subStatusCode></ResponseStatus>")])
        .start()
        .unwrap();
    let mut fallback_client = ::isapi::blocking::Client::new(
        fallback_server.origin(),
        ::isapi::Credentials::new("operator", "test-secret"),
    )
    .unwrap();
    let jpeg = super::snapshot::fetch_valid_jpeg(&mut fallback_client, 1).unwrap();
    assert!(crate::storage::events::jpeg_dimensions(&jpeg).is_ok());
    let targets: Vec<_> = fallback_server
        .requests()
        .iter()
        .map(|req| req.target().to_owned())
        .collect();
    assert!(
        targets
            .iter()
            .any(|t| t == "/ISAPI/Streaming/channels/102/picture")
    );
    assert!(
        targets
            .iter()
            .any(|t| t == "/ISAPI/Streaming/channels/101/picture")
    );
}

#[test]
fn lts_oem_route_and_not_activated_worker_stops_without_retries() {
    use crate::camera_events::Registry;

    // LTS manufacturer without /Streaming/Channels path still resolves an ISAPI route, while unrelated substring matches do not.
    for (brand, expected_some) in [
        ("LTS", true),
        ("LTS Security", true),
        ("Defaults", false),
        ("Volts", false),
        ("Results", false),
    ] {
        let mut cam = camera();
        cam.config.manufacturer = Some(brand.to_owned());
        cam.profiles[0].stream_uri = Some("rtsp://127.0.0.1/main".to_owned());
        assert_eq!(
            Route::for_camera(&cam).map(|route| route.channel),
            expected_some.then_some(1),
            "manufacturer {brand}"
        );
    }

    let not_activated_body = concat!(
        r#"<ResponseStatus version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">"#,
        r#"<requestURL>/ISAPI/Event/notification/alertStream</requestURL>"#,
        r#"<statusCode>4</statusCode><statusString>Invalid Operation</statusString>"#,
        r#"<subStatusCode>notActivated</subStatusCode></ResponseStatus>"#,
    );
    let server = FakeHikvision::builder()
        .credentials("operator", "test-secret")
        .alert_streams([Reply::http(403, "application/xml", not_activated_body)])
        .start()
        .unwrap();
    let mut unactivated = camera();
    unactivated.config.http_port = Some(server.address().port());
    unactivated.config.events.snapshots = false;
    let events = Registry::default();
    let shutdown = Shutdown::new();
    let (sender, _receiver) = mpsc::sync_channel(16);
    let fallback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fallback_flag = std::sync::Arc::clone(&fallback_called);
    let worker = spawn_with_context(
        &unactivated,
        sender,
        None,
        Some(events.clone()),
        None,
        shutdown.clone(),
        move || fallback_flag.store(true, std::sync::atomic::Ordering::Release),
    )
    .unwrap()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !worker.is_finished() && Instant::now() < deadline {
        thread::park_timeout(Duration::from_millis(5));
    }
    let stopped = worker.is_finished();
    shutdown.cancel();
    worker.join().unwrap();
    assert!(
        stopped,
        "notActivated response must stop worker without retrying"
    );
    assert_eq!(
        events.snapshot(unactivated.config.ip).unwrap().state,
        "not-activated"
    );
    assert!(
        !fallback_called.load(std::sync::atomic::Ordering::Acquire),
        "notActivated must not fall back to generic ONVIF events"
    );
    let auth_stream_attempts = server
        .requests()
        .into_iter()
        .filter(|req| {
            req.target() == "/ISAPI/Event/notification/alertStream" && req.authenticated()
        })
        .count();
    assert_eq!(auth_stream_attempts, 1);
}

#[test]
fn clean_stream_close_does_not_count_failure_and_failure_logs_reset_retry_seconds() {
    use std::collections::VecDeque;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::prelude::*;

    #[derive(Clone, Default)]
    struct LogBuf(Arc<Mutex<Vec<u8>>>);
    impl Write for LogBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let cam = camera();
    let route = Route::for_camera(&cam).unwrap();
    let (tx, _rx) = mpsc::sync_channel(8);
    let mut worker = super::Worker {
        camera: cam.config.clone(),
        tracker: super::Tracker::new(cam.config.ip, route.channel, false),
        route,
        tx,
        storage: None,
        events: None,
        privacy: None,
        snapshots: None,
        shutdown: Shutdown::new(),
        counts: super::Counts::default(),
        pending: VecDeque::new(),
    };

    let logs = LogBuf::default();
    let writer_buf = logs.clone();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || writer_buf.clone()),
    );

    tracing::subscriber::with_default(subscriber, || {
        let mut backoff = Duration::from_secs(16);
        worker.counts.notifications = 3;
        let (stop, _, state) = worker.record_worker_failure(None, 0, &mut backoff);
        assert!(!stop);
        assert_eq!(state, "reconnecting");
        assert_eq!(worker.counts.failures, 0);
        assert_eq!(backoff, super::RECONNECT_MIN);

        backoff = Duration::from_secs(16);
        worker.counts.notifications = 5;
        let (stop, _, _) =
            worker.record_worker_failure(Some(anyhow::anyhow!("transient drop")), 3, &mut backoff);
        assert!(!stop);
        assert_eq!(worker.counts.failures, 1);
        assert_eq!(backoff, super::RECONNECT_MIN);
    });

    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        !captured.contains("ISAPI event connection closed"),
        "clean EOF must not synthesize a failure message: {captured}"
    );
    assert!(
        captured.contains("retry_seconds=1"),
        "warning must log reset retry_seconds=1 instead of stale 16: {captured}"
    );
    assert!(!captured.contains("retry_seconds=16"), "{captured}");
}
