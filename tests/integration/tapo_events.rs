use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use keeppeek::cameras::tapo::TapoControlPool;
use keeppeek::cameras::{Camera, CameraConfig, configured_cameras};
use keeppeek::keeppeek::{KeepPeekEvent, KeepPeekLoop};
use keeppeek::shutdown::Shutdown;
use keeppeek::storage::metadata::{EventSource, TimelineEvent, event_icon};
use keeppeek::tapo::doorbell::{
    DoorbellListener, DoorbellManager, UNTRUSTED_RING_TAG, is_doorbell_udp_opted_in,
};
use keeppeek::tapo::events::{
    PullPointDedupIndex, TAPO_RECONCILE_ORIGIN, is_reconciled_event, poll_detections_once,
    spawn_poller_with_pool,
};
use serde_json::json;
use tapo::events::DetectionWatermark;
use test_tapo::{DeviceProfile, FakeTapo, Reply, emit_doorbell_ring};

fn build_tapo_camera(
    ip: Ipv4Addr,
    control_port: u16,
    media_port: u16,
    tls_sha256: &str,
    doorbell_udp: Option<bool>,
    poll_interval_secs: Option<u64>,
    with_rtsp: bool,
) -> Camera {
    let rtsp_block = if with_rtsp {
        format!(
            "main_rtsp_url = \"rtsp://{ip}:554/stream1\"\n\
             sub_rtsp_url = \"rtsp://{ip}:554/stream2\"\n"
        )
    } else {
        String::new()
    };
    let udp_line =
        doorbell_udp.map_or_else(String::new, |v| format!("doorbell_listen_udp = {v}\n"));
    let poll_line = poll_interval_secs
        .map_or_else(String::new, |v| format!("event_poll_interval_secs = {v}\n"));
    let toml_text = format!(
        "ip = \"{ip}\"\n\
         name = \"tapo-{ip}\"\n\
         manufacturer = \"TP-Link\"\n\
         username = \"admin\"\n\
         password = \"secret123\"\n\
         {rtsp_block}\
         [events]\n\
         mode = \"auto\"\n\
         [tapo]\n\
         protocol = \"legacy_https\"\n\
         control_port = {control_port}\n\
         media_port = {media_port}\n\
         tls_mode = \"pinned_sha256\"\n\
         tls_sha256 = \"{tls_sha256}\"\n\
         {udp_line}\
         {poll_line}"
    );
    let config: CameraConfig = toml::from_str(&toml_text).expect("valid Tapo CameraConfig TOML");
    let mut map = HashMap::new();
    map.insert("tapo".to_owned(), vec![config]);
    configured_cameras(&map)
        .remove(&IpAddr::V4(ip))
        .expect("configured Tapo camera")
}

fn synthetic_pullpoint_event(
    camera_id: &str,
    kind: &str,
    start_ms: i64,
    end_ms: i64,
) -> TimelineEvent {
    let icon = event_icon(None, kind);
    TimelineEvent {
        id: format!("pullpoint-{kind}-{start_ms}"),
        revision: 1,
        camera_id: camera_id.to_owned(),
        stream: None,
        source: EventSource::Camera,
        kind: kind.to_owned(),
        start_time_ms: start_ms,
        end_time_ms: Some(end_ms),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: None,
        payload: None,
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: icon.key.to_owned(),
        rejected_icon_key: icon.rejected,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    }
}

#[test]
fn search_detection_list_reconciles_unknown_fields_and_deduplicates_pullpoint() {
    let payload = json!({
        "error_code": 0,
        "result": {
            "playback": {
                "search_detection_list": [
                    {
                        "start_time": 1_700_000_000_i64,
                        "end_time": 1_700_000_010_i64,
                        "alarm_type": "person",
                        "vendor_zone_tag": "porch-west"
                    },
                    {
                        "start_time": 1_700_000_030_i64,
                        "end_time": 1_700_000_040_i64,
                        "alarm_type": "pet",
                        "custom_meta": { "score": 91 }
                    }
                ]
            }
        }
    });
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::doorbell().with_timezone_offset_secs(0))
        .credentials("admin", "secret123")
        .endpoint_reply(
            "searchDetectionList",
            Reply::raw(serde_json::to_vec(&payload).unwrap()),
        )
        .start()
        .unwrap();

    let cam = build_tapo_camera(
        Ipv4Addr::LOCALHOST,
        fake.legacy_address().port(),
        fake.media_address().port(),
        &fake.tls_cert().sha256_hex,
        None,
        Some(15),
        true,
    );
    let pool = TapoControlPool::global();
    let (_key, is_klap, client) = pool.get_or_create_for_camera(&cam.config).unwrap();
    assert!(!is_klap);

    let dedup = PullPointDedupIndex::new();
    dedup.record_primary_event(&synthetic_pullpoint_event(
        "127.0.0.1",
        "person",
        1_700_000_002_000,
        1_700_000_011_000,
    ));

    let mut watermark = DetectionWatermark::new(60).unwrap();
    let emitted =
        poll_detections_once(&cam.config, &client, &mut watermark, &dedup, 1_700_000_120).unwrap();

    assert_eq!(emitted.len(), 1);
    let pet = &emitted[0];
    assert_eq!(pet.kind, "animal");
    assert!(is_reconciled_event(pet));
    let payload_map = pet.payload.as_ref().expect("reconciled payload");
    assert_eq!(
        payload_map.get("origin").and_then(|v| v.as_str()),
        Some(TAPO_RECONCILE_ORIGIN)
    );
    assert_eq!(
        payload_map
            .get("custom_meta")
            .and_then(|v| v.get("score"))
            .and_then(serde_json::Value::as_i64),
        Some(91)
    );
}

#[test]
fn search_detection_list_backs_off_cleanly_on_40404_suspended() {
    let suspended_reply = json!({
        "error_code": -40404,
        "result": {}
    });
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed().with_timezone_offset_secs(0))
        .credentials("admin", "secret123")
        .endpoint_reply(
            "searchDetectionList",
            Reply::raw(serde_json::to_vec(&suspended_reply).unwrap()),
        )
        .start()
        .unwrap();

    let cam = build_tapo_camera(
        Ipv4Addr::LOCALHOST,
        fake.legacy_address().port(),
        fake.media_address().port(),
        &fake.tls_cert().sha256_hex,
        None,
        Some(1),
        true,
    );
    let pool = TapoControlPool::global();
    let (_key, _is_klap, client) = pool.get_or_create_for_camera(&cam.config).unwrap();
    let mut watermark = DetectionWatermark::new(60).unwrap();
    let dedup = Arc::new(PullPointDedupIndex::new());

    let err = poll_detections_once(&cam.config, &client, &mut watermark, &dedup, 1_700_000_120)
        .expect_err("-40404 must surface as ErrorKind::Suspended");
    assert!(matches!(
        err.kind(),
        tapo::error::ErrorKind::Suspended { .. }
    ));

    fake.reset_records();
    let (tx, rx) = mpsc::sync_channel(8);
    let shutdown = Shutdown::new();
    let handle = spawn_poller_with_pool(
        &cam,
        pool,
        tx,
        None,
        None,
        Arc::clone(&dedup),
        shutdown.clone(),
    )
    .unwrap()
    .expect("poller spawned");

    // Wait for the spawned poller's initial clock + searchDetectionList pass before measuring backoff.
    let req_count_after_first_poll = fake
        .wait_for_requests(2, Duration::from_secs(5))
        .expect("poller runs initial poll before entering suspended backoff")
        .len();
    std::thread::sleep(Duration::from_millis(350));
    let req_count_after_wait = fake.requests().len();
    assert_eq!(
        req_count_after_first_poll, req_count_after_wait,
        "poller must stay in suspended backoff instead of hammering the camera"
    );
    assert!(rx.try_recv().is_err());

    shutdown.cancel();
    handle.join().expect("poller exits cleanly on shutdown");
}

#[test]
fn doorbell_udp_listener_routes_opted_in_cameras_and_tags_unauthenticated_best_effort() {
    let opted_in_cam = build_tapo_camera(
        Ipv4Addr::LOCALHOST,
        443,
        8800,
        "0000000000000000000000000000000000000000000000000000000000000000",
        Some(true),
        None,
        true,
    );
    let opted_out_cam = build_tapo_camera(
        Ipv4Addr::new(127, 0, 0, 2),
        443,
        8800,
        "0000000000000000000000000000000000000000000000000000000000000000",
        Some(false),
        None,
        true,
    );
    assert!(is_doorbell_udp_opted_in(&opted_in_cam));
    assert!(!is_doorbell_udp_opted_in(&opted_out_cam));

    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let mut manager = DoorbellManager::new(tx, None, None, shutdown.clone());
    manager.set_bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
    manager.sync_camera(&opted_out_cam);
    assert!(
        !manager.is_active(),
        "listener stays off until opted-in camera is added"
    );

    manager.sync_camera(&opted_in_cam);
    assert!(manager.is_active());
    let listen_addr = manager.local_addr().expect("listener bound");

    emit_doorbell_ring(listen_addr, b"ring-pulse").unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    let started = loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(KeepPeekEvent::TimelineEventStarted { event }) => break event,
            Ok(_) => {}
            Err(_) if Instant::now() < deadline => {}
            Err(err) => panic!("expected doorbell event, got {err}"),
        }
    };
    assert_eq!(started.kind, "doorbell_press");
    assert_eq!(started.camera_id, "127.0.0.1");
    let payload = started.payload.as_ref().expect("doorbell payload");
    assert_eq!(
        payload.get("trust").and_then(|v| v.as_str()),
        Some(UNTRUSTED_RING_TAG)
    );
    assert_eq!(
        payload
            .get("unauthenticated_best_effort")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );

    manager.remove_camera(IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(
        !manager.is_active(),
        "listener stops cleanly when last opted-in camera is removed"
    );

    // Standalone DoorbellListener also ignores unregistered source IPs.
    let (tx2, rx2) = mpsc::sync_channel(8);
    let listener = DoorbellListener::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        tx2,
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    listener.register_camera(&opted_out_cam).unwrap_err();
    emit_doorbell_ring(listener.local_addr(), b"unregistered").unwrap();
    std::thread::sleep(Duration::from_millis(120));
    assert!(rx2.try_recv().is_err());

    listener.stop();
    shutdown.cancel();
    let _loop_guard = KeepPeekLoop::new(Shutdown::new(), None);
}
