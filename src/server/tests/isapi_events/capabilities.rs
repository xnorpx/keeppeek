use super::*;
use crate::webrtc::test_queue::ApiEventQueue;

mod guards;
mod permissions;

fn live_state() -> ServerState {
    let state = media_test_state();
    {
        let mut cameras = state.cameras.write().unwrap();
        cameras[0].info.id = "native-front".to_owned();
        cameras[0].info.is_reolink = false;
        cameras[0].info.capabilities.events = false;
        cameras[0].info.capabilities.analytics = false;
    }
    publish_video(&state, Ipv4Addr::LOCALHOST.into());
    state
}

fn publish_video(state: &ServerState, camera_ip: IpAddr) {
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip,
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
}

fn event_queue(state: &ServerState, session_id: SessionId, capacity: usize) -> ApiEventQueue {
    state
        .api_session_owners
        .lock()
        .unwrap()
        .entry(session_id)
        .or_insert_with(local_test_session);
    ApiEventQueue::new(&state.webrtc, session_id, capacity)
}

fn assert_snapshot(actual: &proto::ServerCapabilities, mut expected: proto::ServerCapabilities) {
    if let (Some(actual), Some(expected)) = (&actual.access_session, &mut expected.access_session) {
        assert!(expected.last_activity_at_ms >= actual.last_activity_at_ms);
        expected.last_activity_at_ms = actual.last_activity_at_ms;
    }
    assert_eq!(actual, &expected);
}

#[test]
fn new_native_kind_queues_complete_snapshot_before_event() {
    let state = live_state();
    let session_id = SessionId::from_u64(96);
    let queue = event_queue(&state, session_id, 4);
    let handler = test_control_handler(state.clone());
    let initial = handler.initial_capabilities(session_id).unwrap();
    assert_eq!(
        initial.source_sessions[1]
            .event_types
            .iter()
            .map(|kind| kind.event_type.as_str())
            .collect::<Vec<_>>(),
        ["person", "vehicle"]
    );
    assert!(
        !initial.cameras[0]
            .device_capabilities
            .as_ref()
            .unwrap()
            .events
    );
    state
        .event_subscriptions
        .subscribe(
            &state,
            session_id,
            proto::SubscribeEvents {
                subscription_id: "native-events".to_owned(),
                source_ids: vec!["native-front".to_owned()],
                ..Default::default()
            },
        )
        .unwrap();
    let mut event = timeline();
    event.kind = "digital_input".to_owned();

    state.publish_camera_event(&event);

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 2);
    let Some(proto::notification::Event::InitialCapabilities(snapshot)) = &notifications[0].event
    else {
        panic!("the complete snapshot must precede the new event type");
    };
    assert_snapshot(snapshot, handler.initial_capabilities(session_id).unwrap());
    let source = snapshot
        .source_sessions
        .iter()
        .find(|source| source.source_id == "native-front")
        .unwrap();
    assert_eq!(source.event_types[0].event_type, "digital_input");
    assert!(source.video.is_some());
    let Some(proto::notification::Event::LiveEvent(delivered)) = &notifications[1].event else {
        panic!("the camera event must follow its capability snapshot");
    };
    assert_eq!(delivered.source_id, "native-front");
    assert_eq!(
        delivered.source_session_id.as_deref(),
        Some(source.source_session_id.as_str())
    );
    assert_eq!(delivered.origin, proto::EventOrigin::Camera as i32);
    assert_eq!(delivered.event_type, "digital_input");
}

fn subscribe(state: &ServerState, session_id: SessionId, subscription_id: &str) {
    state
        .event_subscriptions
        .subscribe(
            state,
            session_id,
            proto::SubscribeEvents {
                subscription_id: subscription_id.to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
}

fn native_event(kind: &str) -> TimelineEvent {
    let mut event = timeline();
    event.kind = kind.to_owned();
    event
}

#[test]
fn capacity_one_sheds_the_subscription_without_sending_the_new_event() {
    let state = live_state();
    let session_id = SessionId::from_u64(97);
    let queue = event_queue(&state, session_id, 1);
    subscribe(&state, session_id, "native-events");

    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 1);
    assert!(matches!(
        notifications[0].event,
        Some(proto::notification::Event::InitialCapabilities(_))
    ));
    let metrics = state.event_subscriptions.metrics_snapshot();
    assert_eq!(metrics.deliveries, 1);
    assert_eq!(metrics.sheds, 1);
    assert_eq!(metrics.active, 0);
    assert_eq!(
        state
            .webrtc
            .api_event_queue_metrics_snapshot()
            .pending_bytes,
        0
    );
    assert!(queue.is_closed());
}

#[test]
fn a_full_snapshot_queue_sheds_without_enqueuing_an_event() {
    let state = live_state();
    let session_id = SessionId::from_u64(98);
    let queue = event_queue(&state, session_id, 1);
    assert!(
        state
            .webrtc
            .try_enqueue_api_notification(session_id, proto::Notification::default())
            .unwrap()
    );
    subscribe(&state, session_id, "native-events");

    state.publish_camera_event(&native_event("digital_input"));

    assert_eq!(queue.drain(), [proto::Notification::default()]);
    assert_eq!(state.event_subscriptions.metrics_snapshot().sheds, 1);
    assert_eq!(state.event_subscriptions.metrics_snapshot().active, 0);
    assert_eq!(
        state
            .webrtc
            .api_event_queue_metrics_snapshot()
            .deliveries_queued,
        0
    );
}

#[test]
fn downstream_snapshot_backpressure_never_allows_the_dependent_event() {
    let state = live_state();
    let session_id = SessionId::from_u64(99);
    let queue = event_queue(&state, session_id, 2);
    subscribe(&state, session_id, "native-events");
    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain_with_control_capacity(256);

    assert!(notifications.is_empty());
    assert!(queue.is_closed());
    assert!(queue.drain().is_empty());
    assert_eq!(
        state
            .webrtc
            .api_event_queue_metrics_snapshot()
            .pending_bytes,
        0
    );
}

#[test]
fn metadata_only_camera_waits_for_an_advertised_live_source() {
    let state = media_test_state();
    let session_id = SessionId::from_u64(100);
    let queue = event_queue(&state, session_id, 4);
    let handler = test_control_handler(state.clone());
    assert_eq!(
        handler
            .initial_capabilities(session_id)
            .unwrap()
            .source_sessions
            .len(),
        1
    );
    subscribe(&state, session_id, "native-events");

    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 1);
    let Some(proto::notification::Event::InitialCapabilities(snapshot)) = &notifications[0].event
    else {
        panic!("metadata evidence must update the complete camera snapshot");
    };
    assert!(
        snapshot.cameras[0]
            .device_capabilities
            .as_ref()
            .unwrap()
            .events
    );
    assert_eq!(snapshot.source_sessions.len(), 1);
    assert!(snapshot.source_sessions[0].video.is_none());
    assert!(snapshot.source_sessions[0].audio.is_none());
    publish_video(&state, Ipv4Addr::LOCALHOST.into());

    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 2);
    let Some(proto::notification::Event::InitialCapabilities(snapshot)) = &notifications[0].event
    else {
        panic!("newly active media must be advertised before live events");
    };
    assert!(snapshot.source_sessions[1].video.is_some());
    assert_eq!(
        snapshot.source_sessions[1].event_types[0].event_type,
        "digital_input"
    );
    let Some(proto::notification::Event::LiveEvent(event)) = &notifications[1].event else {
        panic!("an advertised native source must deliver its event");
    };
    assert_eq!(
        event.source_session_id.as_ref(),
        Some(&snapshot.source_sessions[1].source_session_id)
    );
}

fn snapshot(notification: &proto::Notification) -> &proto::ServerCapabilities {
    let Some(proto::notification::Event::InitialCapabilities(snapshot)) = &notification.event
    else {
        panic!("expected a complete capability snapshot");
    };
    snapshot
}

fn delivered_event(notification: &proto::Notification) -> &proto::Event {
    let Some(proto::notification::Event::LiveEvent(event)) = &notification.event else {
        panic!("expected a live event after its snapshot");
    };
    event
}

#[test]
fn complete_snapshots_keep_receiving_identity_and_unrelated_sources() {
    let state = live_state();
    let mut other_camera = state.camera_entries().remove(0);
    other_camera.info.id = "native-back".to_owned();
    other_camera.info.ip = "192.0.2.2".to_owned();
    other_camera.configuration.ip = "192.0.2.2".parse().unwrap();
    publish_video(&state, other_camera.configuration.ip);
    state.upsert_camera(other_camera);
    let session_ids = [SessionId::from_u64(101), SessionId::from_u64(102)];
    let queues = session_ids.map(|session_id| event_queue(&state, session_id, 4));
    let observer = event_queue(&state, SessionId::from_u64(103), 4);
    let handler = test_control_handler(state.clone());
    for session_id in session_ids {
        state
            .api_session_owners
            .lock()
            .unwrap()
            .insert(session_id, local_test_session());
        handler.initial_capabilities(session_id).unwrap();
        subscribe(&state, session_id, "native-events");
    }

    state.publish_camera_event(&native_event("digital_input"));

    for (session_id, queue) in session_ids.into_iter().zip(queues) {
        let notifications = queue.drain();
        assert_eq!(notifications.len(), 2);
        let snapshot = snapshot(&notifications[0]);
        assert_snapshot(snapshot, handler.initial_capabilities(session_id).unwrap());
        assert_eq!(
            snapshot.self_source_session_id,
            format!("webrtc-client-{session_id}")
        );
        assert_eq!(
            snapshot.access_session.as_ref().unwrap().session_id,
            session_id.to_string()
        );
        assert_eq!(snapshot.cameras.len(), 2);
        assert_eq!(snapshot.source_sessions.len(), 3);
        assert!(
            snapshot
                .source_sessions
                .iter()
                .any(|source| source.source_id == "native-back" && source.video.is_some())
        );
        assert_eq!(
            delivered_event(&notifications[1]).event_type,
            "digital_input"
        );
    }
    assert!(observer.drain().is_empty());
}

#[test]
fn a_known_kind_uses_the_initial_snapshot_and_is_not_resent_per_subscription() {
    let state = live_state();
    state.publish_camera_event(&native_event("digital_input"));
    let session_id = SessionId::from_u64(104);
    let queue = event_queue(&state, session_id, 4);
    let handler = test_control_handler(state.clone());
    let initial = handler.initial_capabilities(session_id).unwrap();
    assert_eq!(
        initial.source_sessions[1].event_types[0].event_type,
        "digital_input"
    );
    subscribe(&state, session_id, "first-events");

    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 1);
    assert_eq!(
        delivered_event(&notifications[0])
            .subscription_id
            .as_deref(),
        Some("first-events")
    );
    subscribe(&state, session_id, "second-events");

    state.publish_camera_event(&native_event("digital_input"));

    let notifications = queue.drain();
    assert_eq!(notifications.len(), 2);
    assert_eq!(
        delivered_event(&notifications[0])
            .subscription_id
            .as_deref(),
        Some("first-events")
    );
    assert_eq!(
        delivered_event(&notifications[1])
            .subscription_id
            .as_deref(),
        Some("second-events")
    );
}

#[test]
fn sleeping_battery_camera_publishes_ingest_image_event_to_live_subscriber_and_all_streams() {
    let temp = std::env::temp_dir().join(format!("kp-sleep-pub-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&temp.join("cat.db")).unwrap();
    let store = EventStore::new(catalog.handle(), &temp.join("thumbs"), 10 * 1024 * 1024).unwrap();

    let mut state = media_test_state();
    state.catalog = Some(catalog.handle());
    state.events = Some(store.clone());
    let cam_ip: IpAddr = "192.168.6.142".parse().unwrap();
    {
        let mut cameras = state.cameras.write().unwrap();
        cameras[0].configuration.ip = cam_ip;
        cameras[0].info.id = "192.168.6.142".to_owned();
        cameras[0].info.ip = "192.168.6.142".to_owned();
        cameras[0].info.is_reolink = true;
        cameras[0].sleep_when_idle = true;
    }

    let session_id = SessionId::from_u64(105);
    let queue = event_queue(&state, session_id, 4);
    state
        .event_subscriptions
        .subscribe(
            &state,
            session_id,
            proto::SubscribeEvents {
                subscription_id: "argus-motion".to_owned(),
                source_ids: vec!["192.168.6.142".to_owned()],
                event_types: vec!["motion".to_owned()],
                attachment_routes: vec![proto::EventAttachmentRoute {
                    attachment_type: "snapshot".to_owned(),
                    content_type: "image/jpeg".to_owned(),
                    channel: proto::DataChannelKind::ReliableData as i32,
                }],
                ..Default::default()
            },
        )
        .unwrap();

    let mut jpeg = Vec::new();
    let img = image::RgbImage::from_pixel(4, 4, image::Rgb([100, 150, 200]));
    img.write_to(
        &mut std::io::Cursor::new(&mut jpeg),
        image::ImageFormat::Jpeg,
    )
    .unwrap();
    let event = TimelineEvent {
        id: "smtp-sleep-1".to_owned(),
        revision: 1,
        camera_id: "192.168.6.142".to_owned(),
        stream: None,
        source: EventSource::Camera,
        kind: "motion".to_owned(),
        start_time_ms: 5_000,
        end_time_ms: Some(5_000),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: Some("Motion Detected".to_owned()),
        payload: None,
        attachments: vec![crate::storage::metadata::EventAttachment {
            id: "ingest-0".to_owned(),
            attachment_type: "snapshot".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: Some(u64::try_from(jpeg.len()).unwrap()),
            ordinal: 0,
            timestamp_ms: Some(5_000),
            text: None,
        }],
        canonical_attachment_id: Some("ingest-0".to_owned()),
        icon_key: "motion".to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    let committed = store
        .commit_native_images(event, &[("ingest-0".to_owned(), Arc::from(jpeg))])
        .unwrap();

    for stream_id in ["main", "sub"] {
        let page = catalog
            .handle()
            .search_event_metadata(crate::storage::EventMetadataQuery {
                event_ids: Vec::new(),
                source_ids: vec!["192.168.6.142".to_owned()],
                event_types: Vec::new(),
                origins: Vec::new(),
                zones: Vec::new(),
                include_missing_zone: false,
                minimum_confidence: None,
                confidence_bands: Vec::new(),
                image: crate::storage::EventImageFilter::Any,
                text: None,
                stream_id: stream_id.to_owned(),
                start_time_ms: 0,
                end_time_ms: 10_000,
                preview_before_ms: 0,
                preview_after_ms: 0,
                page_size: 10,
                page_token: None,
                include_preview_keyframes: false,
                workflow: None,
            })
            .unwrap();
        assert_eq!(page.hits.len(), 1, "missing event on {stream_id} stream");
        assert!(page.hits[0].image_available);
    }

    state.publish_camera_event(&committed);
    let notifications = queue.drain();
    assert_eq!(notifications.len(), 2);
    assert!(matches!(
        notifications[0].event,
        Some(proto::notification::Event::InitialCapabilities(_))
    ));
    let delivered = delivered_event(&notifications[1]);
    assert_eq!(delivered.source_id, "192.168.6.142");
    assert_eq!(delivered.event_type, "motion");
    assert_eq!(
        delivered.image_availability,
        proto::EventImageAvailability::Available as i32
    );

    drop(store);
    catalog.shutdown();
    let _ = std::fs::remove_dir_all(&temp);
}
