use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ::dahua::{Channel, Credentials};
use test_dahua::{DeviceProfile, EventPart, EventScript, FakeDahua, Reply};

use super::{Route, Tracker, spawn_with_context};
use crate::camera_events::Registry;
use crate::cameras::events::EventMode;
use crate::cameras::{
    Camera, CameraCapabilities, CameraConfig, CameraPorts, DeviceInfo, MediaProfile,
};
use crate::keeppeek::KeepPeekEvent;
use crate::privacy::{PrivacyRegistry, PrivacySchedule, PrivacyWindow};
use crate::shutdown::Shutdown;

fn camera(http_port: u16) -> Camera {
    Camera {
        config: toml::from_str::<CameraConfig>(&format!(
            "ip='127.0.0.1'\nmanufacturer='Dahua'\nusername='operator'\npassword='test-secret'\nhttp_port={http_port}\n"
        ))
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
            stream_uri: Some("rtsp://127.0.0.1/cam/realmonitor?channel=1&subtype=0".to_owned()),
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
fn saturated_event_queue_is_bounded_and_recovers_in_order() {
    let mut cam = camera(80);
    cam.config.events.snapshots = false;
    let (sender, receiver) = mpsc::sync_channel(1);
    sender
        .try_send(KeepPeekEvent::TimelineEventEnded {
            id: "existing".to_owned(),
            end_time_ms: 1,
        })
        .unwrap();
    let mut worker = super::Worker {
        tracker: Tracker::new(cam.config.ip, Channel::new(1).unwrap(), true),
        route: Route::for_camera(&cam).unwrap(),
        camera: cam.config,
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
    let before = Instant::now();
    assert!(worker.publish(vec![clear]).is_err());
    assert!(before.elapsed() < Duration::from_secs(2));
    assert_eq!(worker.pending.len(), 1);
    assert_eq!(worker.counts.dropped, 0);

    let KeepPeekEvent::TimelineEventEnded { id, .. } = receiver.try_recv().unwrap() else {
        panic!("expected existing event")
    };
    assert_eq!(id, "existing");

    worker.publish(Vec::new()).unwrap();
    let KeepPeekEvent::TimelineEventEnded { id, end_time_ms } = receiver.try_recv().unwrap() else {
        panic!("expected delayed clear")
    };
    assert_eq!(id, "delayed-clear");
    assert_eq!(end_time_ms, 2000);
    assert!(worker.pending.is_empty());
    assert_eq!(worker.counts.transitions, 1);
}

#[test]
fn registry_records_live_vendor_evidence_and_snapshot_metrics() {
    let server = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .credentials("operator", "test-secret")
        .event_scripts([EventScript::new()
            .part(EventPart::smart_motion_human(0, true))
            .hold_open(true)])
        .start()
        .unwrap();
    let cam = camera(server.address().port());
    let events = Registry::default();
    let privacy = Arc::new(PrivacyRegistry::default());
    let shutdown = Shutdown::new();
    let (sender, receiver) = mpsc::sync_channel(16);
    let worker = spawn_with_context(
        &cam,
        sender,
        None,
        Some(events.clone()),
        Some(privacy),
        shutdown.clone(),
        || {},
    )
    .unwrap()
    .unwrap();

    let KeepPeekEvent::TimelineEventStarted { event } =
        receiver.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventStarted")
    };
    assert_eq!(event.kind, "person");
    let KeepPeekEvent::TimelineEventThumbnail {
        camera_id,
        event_id,
        jpeg,
    } = receiver.recv_timeout(Duration::from_secs(5)).unwrap()
    else {
        panic!("expected TimelineEventThumbnail")
    };
    assert_eq!(camera_id, "127.0.0.1");
    assert_eq!(event_id, event.id);
    assert!(crate::storage::events::jpeg_dimensions(&jpeg).is_ok());

    let deadline = Instant::now() + Duration::from_secs(3);
    let evidence = loop {
        if let Some(ev) = events.snapshot(cam.config.ip)
            && ev.snapshots >= 1
            && ev.notifications >= 1
            && ev.kinds.iter().any(|kind| kind == "person")
        {
            break ev;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Dahua Registry evidence"
        );
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(evidence.mode, "vendor");
    assert_eq!(evidence.state, "subscribed");

    shutdown.cancel();
    worker.join().unwrap();
}

#[test]
fn vendor_mode_unsupported_preserves_vendor_evidence_instead_of_clearing_it() {
    let server = FakeDahua::builder()
        .credentials("operator", "test-secret")
        .endpoint_reply(
            "/cgi-bin/eventManager.cgi",
            Reply::http(404, "text/plain", "Not Found"),
        )
        .start()
        .unwrap();
    let mut cam = camera(server.address().port());
    cam.config.events.mode = EventMode::Vendor;
    cam.config.events.snapshots = false;
    let events = Registry::default();
    let shutdown = Shutdown::new();
    let (sender, _receiver) = mpsc::sync_channel(16);
    let worker = spawn_with_context(
        &cam,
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
    let evidence = events.snapshot(cam.config.ip).unwrap();
    assert_eq!(evidence.mode, "vendor");
    assert_eq!(evidence.state, "unsupported");
    shutdown.cancel();
}

#[test]
fn snapshot_worker_honors_privacy_prefetch_and_inflight_revocation() {
    let server = FakeDahua::builder()
        .credentials("operator", "test-secret")
        .start()
        .unwrap();
    let origin = server.origin();
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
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
        channel: Channel::new(1).unwrap(),
        ip,
        tx: tx.clone(),
        events: Some(events.clone()),
        privacy: Some(privacy),
        shutdown: shutdown.clone(),
    };
    let mut client =
        ::dahua::blocking::Client::new(&origin, Credentials::new("operator", "test-secret"))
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

    let open_privacy = Arc::new(PrivacyRegistry::default());
    open_privacy.set_alias("127.0.0.1".to_owned(), "front".to_owned());
    let permit = open_privacy.media_permit("127.0.0.1".into()).unwrap();
    open_privacy.set_alias("127.0.0.1".to_owned(), "other".to_owned());
    let suppressed_config = super::snapshot::SnapshotWorkerConfig {
        origin,
        username: "operator".to_owned(),
        password: "test-secret".to_owned(),
        channel: Channel::new(1).unwrap(),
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
}
