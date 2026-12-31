//! End-to-end verification of `keeppeek-fake-cameras` protocols, event timelines, and Compose config.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use keeppeek::{
    cameras::{CameraConfig, CameraRecordingMode, configured_cameras},
    config::{load_cameras, load_config, load_secrets},
    keeppeek::KeepPeekLoop,
    shutdown::Shutdown,
    stats::HealthRegistry,
    storage::{
        RecordingCatalog, StorageConfig, StorageEngine,
        events::EventStore,
        metadata::{EventSource, TimelineEvent},
    },
};
use reo_proto::{
    BcSession, Command, EncryptionMode, Event, Input, LoginParams, Output, StreamSubscription,
    StreamType,
    alarm::{AlarmCommand, AlertEvent},
};
use test_camera::fake_fleet::{
    CameraPorts, CameraProtocol, EventInterval, EventKind, EventSample, EventTimeline,
    FakeCameraSpec, RunningFakeCamera, SampleDetection, default_events_path, parse_protocol,
};

#[cfg(not(windows))]
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(45);

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn fixture_mp4() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/cc-4k-640x360-h264.mp4")
}

fn synthetic_timeline() -> EventTimeline {
    EventTimeline {
        schema_version: 1,
        clip: "cc-4k-640x360-h264.mp4".to_owned(),
        duration_ms: 4_000,
        intervals: vec![
            EventInterval {
                kind: EventKind::Person,
                start_ms: 200,
                end_ms: 1_400,
                confidence: 0.91,
                bbox: [0.2, 0.15, 0.25, 0.5],
            },
            EventInterval {
                kind: EventKind::Vehicle,
                start_ms: 1_800,
                end_ms: 3_000,
                confidence: 0.87,
                bbox: [0.35, 0.4, 0.4, 0.35],
            },
        ],
        samples: vec![
            EventSample {
                time_ms: 200,
                detections: vec![SampleDetection {
                    kind: EventKind::Person,
                    confidence: 0.91,
                    bbox: [0.2, 0.15, 0.25, 0.5],
                }],
            },
            EventSample {
                time_ms: 1_800,
                detections: vec![SampleDetection {
                    kind: EventKind::Vehicle,
                    confidence: 0.87,
                    bbox: [0.35, 0.4, 0.4, 0.35],
                }],
            },
        ],
    }
}

fn storage_config(root: &Path) -> StorageConfig {
    StorageConfig {
        medium_term_path: root.join("recordings"),
        long_term_path: root.join("recordings"),
        recording_catalog_path: root.join("recordings.db"),
        event_thumbnail_path: root.join("thumbnails"),
        event_thumbnail_max_bytes: 1024 * 1024,
        pre_recording_stream_max_bytes: 64 * 1024 * 1024,
        pre_recording_global_max_bytes: 256 * 1024 * 1024,
        short_term_duration: Duration::ZERO,
        medium_term_duration: Duration::from_secs(30),
        flush_interval: Duration::ZERO,
        write_buffer_bytes: 8 * 1024,
        long_term_max_bytes: 0,
        minimum_free_bytes: 0,
        maximum_used_percent: None,
        warning_free_bytes: 0,
        critical_free_bytes: 0,
        cleanup_hysteresis_bytes: 0,
        ..StorageConfig::default()
    }
}

fn load_single_camera(root: &Path, toml_entry: &str) -> CameraConfig {
    let config_path = root.join("config.toml");
    fs::write(&config_path, toml_entry).expect("write generated camera config");
    let mut groups = load_cameras(&config_path).expect("parse generated camera config");
    let mut list = groups
        .remove("cameras")
        .expect("generated config uses [cameras.<id>]");
    assert_eq!(list.len(), 1);
    let mut cfg = list.remove(0);
    cfg.recording_mode = CameraRecordingMode::Both;
    cfg.record_generic_motion_events = false;
    cfg
}

fn start_fake_camera(protocol: CameraProtocol) -> RunningFakeCamera {
    let mp4 = fixture_mp4();
    let spec = FakeCameraSpec {
        protocol,
        id: protocol.default_id().to_owned(),
        name: protocol.default_name().to_owned(),
        bind_ip: Ipv4Addr::LOCALHOST,
        advertise_ip: Ipv4Addr::LOCALHOST,
        allow_non_loopback: false,
        main_media: mp4.clone(),
        sub_media: mp4,
        timeline: synthetic_timeline(),
        username: "admin".to_owned(),
        password: "keeppeek-demo".to_owned(),
        uid: "KEEPPEEKTEST0001".to_owned(),
        ports: CameraPorts::ephemeral(),
        event_speed_scale: 1.0,
    };
    RunningFakeCamera::start(spec).expect("start fake camera")
}

fn assert_keeppeek_ingests_video_and_events(protocol: CameraProtocol, expected_kinds: &[&str]) {
    let root = tempfile::tempdir().expect("create tempdir");
    let fake = start_fake_camera(protocol);
    let mut config = load_single_camera(root.path(), &fake.endpoints().keeppeek_toml());
    config.events.snapshots = false;
    let camera_ip = config.ip;
    let camera_name = config.name.clone().expect("camera name");
    let camera = configured_cameras(&HashMap::from([("cameras".to_owned(), vec![config])]))
        .remove(&camera_ip)
        .expect("build runtime camera");

    let catalog = RecordingCatalog::open(&root.path().join("recordings.db")).unwrap();
    let store = EventStore::new(
        catalog.handle(),
        &root.path().join("thumbnails"),
        1024 * 1024,
    )
    .unwrap();
    let storage = StorageEngine::start_with_catalog(storage_config(root.path()), catalog.handle());
    let shutdown = Shutdown::new();
    let mut recorder = KeepPeekLoop::new(shutdown.clone(), Some(storage.handle()));
    recorder.set_event_store(store.clone());
    recorder.set_health_registry(HealthRegistry::new());
    recorder.add_camera(&camera, true, true).unwrap();
    let worker = thread::spawn(move || recorder.run());

    let deadline = Instant::now() + OBSERVATION_TIMEOUT;
    let camera_id = camera_ip.to_string();
    let mut observed_kinds: BTreeSet<String> = BTreeSet::new();
    let mut video_ready = false;
    let mut last_main_frags = 0usize;
    let mut last_sub_frags = 0usize;

    while Instant::now() < deadline {
        let events: Vec<TimelineEvent> = store.events_in_range(&camera_id, 0, i64::MAX).unwrap();
        for ev in &events {
            if ev.source == EventSource::Camera {
                observed_kinds.insert(ev.kind.clone());
            }
        }
        let main_frags = catalog
            .handle()
            .fragments_in_range(&format!("{camera_name}/main"), 0, i64::MAX)
            .unwrap();
        let sub_frags = catalog
            .handle()
            .fragments_in_range(&format!("{camera_name}/sub"), 0, i64::MAX)
            .unwrap();
        last_main_frags = main_frags.len();
        last_sub_frags = sub_frags.len();
        video_ready = !main_frags.is_empty() && !sub_frags.is_empty();
        if video_ready
            && expected_kinds
                .iter()
                .all(|kind| observed_kinds.contains(*kind))
        {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    shutdown.cancel();
    worker.join().expect("recorder thread panicked");
    storage.shutdown();

    assert!(
        video_ready,
        "{} did not record both main and sub fragments before timeout (main_frags={last_main_frags}, sub_frags={last_sub_frags}, observed_kinds={observed_kinds:?})",
        protocol.as_str()
    );
    for kind in expected_kinds {
        assert!(
            observed_kinds.contains(*kind),
            "{} missing expected camera event kind '{kind}'; observed: {observed_kinds:?}",
            protocol.as_str()
        );
    }
}

#[test]
fn committed_event_timelines_and_compose_config_validate() {
    let events_dir = repo_root().join("examples/fake-cameras/events");
    let expected = [
        (CameraProtocol::Dahua, &["person", "vehicle"][..]),
        (CameraProtocol::Hikvision, &["vehicle"][..]),
        (CameraProtocol::ReoProto, &["person"][..]),
        (CameraProtocol::Rtsp, &["person"][..]),
        (CameraProtocol::Tapo, &["person"][..]),
    ];

    for (protocol, required_kinds) in expected {
        assert_eq!(parse_protocol(protocol.as_str()).unwrap(), protocol);
        let clip_name = Path::new(protocol.default_clip());
        let path = default_events_path(&events_dir, clip_name)
            .unwrap_or_else(|| panic!("missing timeline for {}", protocol.default_clip()));
        let timeline = EventTimeline::load(&path).expect("load committed timeline");
        assert!(!timeline.intervals.is_empty(), "{path:?} has no intervals");
        assert!(!timeline.samples.is_empty(), "{path:?} has no samples");
        let kinds: BTreeSet<&str> = timeline
            .intervals
            .iter()
            .map(|interval| match interval.kind {
                EventKind::Person => "person",
                EventKind::Vehicle => "vehicle",
            })
            .collect();
        for kind in required_kinds {
            assert!(
                kinds.contains(kind),
                "{path:?} missing required class '{kind}': {kinds:?}"
            );
        }
    }

    let mut invalid = synthetic_timeline();
    invalid.schema_version = 2;
    assert!(invalid.validate().is_err());

    let mut bad_interval = synthetic_timeline();
    bad_interval.intervals[0].start_ms = bad_interval.intervals[0].end_ms;
    assert!(bad_interval.validate().is_err());

    let mut bad_conf = synthetic_timeline();
    bad_conf.intervals[0].confidence = 1.25;
    assert!(bad_conf.validate().is_err());

    let mut bad_bbox = synthetic_timeline();
    bad_bbox.samples[0].detections[0].bbox = [0.0, 0.0, 1.5, 0.2];
    assert!(bad_bbox.validate().is_err());

    let staging = tempfile::tempdir().expect("create staging tempdir");
    let fake_dir = repo_root().join("examples/fake-cameras");
    let cfg_path = staging.path().join("config.toml");
    let sec_path = staging.path().join("secrets.toml");
    fs::copy(fake_dir.join("config.toml"), &cfg_path).unwrap();
    fs::copy(fake_dir.join("secrets.toml.example"), &sec_path).unwrap();

    let secrets = load_secrets(&cfg_path).expect("load fake-cameras secrets");
    assert!(
        secrets.keys().iter().any(|k| k == "DEMO_CAMERA_PASSWORD"),
        "missing DEMO_CAMERA_PASSWORD in secrets"
    );
    let config = load_config(&cfg_path).expect("load fake-cameras config");
    assert_eq!(config.port, 8081);
    let cameras = load_cameras(&cfg_path).expect("load fake-cameras camera list");
    let list = cameras.get("cameras").expect("cameras section");
    assert_eq!(list.len(), 5, "compose config must declare all 5 cameras");
    for cam in list {
        assert_eq!(cam.password, "keeppeek-demo");
        cam.events
            .validate(cam.ip)
            .unwrap_or_else(|err| panic!("invalid events config for {:?}: {err}", cam.name));
    }
}

#[test]
fn dahua_fake_camera_streams_video_and_native_events() {
    assert_keeppeek_ingests_video_and_events(CameraProtocol::Dahua, &["person", "vehicle"]);
}

#[test]
fn hikvision_fake_camera_streams_video_and_native_events() {
    assert_keeppeek_ingests_video_and_events(CameraProtocol::Hikvision, &["person", "vehicle"]);
}

#[test]
fn rtsp_fake_camera_streams_video_and_onvif_events() {
    assert_keeppeek_ingests_video_and_events(CameraProtocol::Rtsp, &["person", "vehicle"]);
}

#[test]
fn tapo_fake_camera_streams_video_and_onvif_events() {
    assert_keeppeek_ingests_video_and_events(CameraProtocol::Tapo, &["person", "vehicle"]);
}

#[test]
fn reolink_fake_camera_streams_baichuan_video_and_live_ai_alarms() {
    let root = tempfile::tempdir().expect("create tempdir");
    let fake = start_fake_camera(CameraProtocol::ReoProto);
    let _parsed = load_single_camera(root.path(), &fake.endpoints().keeppeek_toml());

    let port = fake
        .endpoints()
        .baichuan_port
        .expect("reolink exposes baichuan TCP port");
    let mut socket =
        TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let mut session = BcSession::default_client(Instant::now());
    session
        .handle_input(Input::Command(Command::Login(LoginParams::new(
            "admin",
            "keeppeek-demo",
            EncryptionMode::BcEncrypt,
        ))))
        .unwrap();

    let mut out = vec![0_u8; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
    let mut recv_buf = [0_u8; 32 * 1024];
    let mut subscribed = false;
    let mut saw_video = false;
    let mut saw_people = false;
    let mut saw_vehicle = false;
    let deadline = Instant::now() + OBSERVATION_TIMEOUT;

    while Instant::now() < deadline && !(saw_video && saw_people && saw_vehicle) {
        loop {
            match session.poll_output(&mut out).unwrap() {
                Output::TcpSend { data } => socket.write_all(data).unwrap(),
                Output::Event(Event::LoggedIn(_)) if !subscribed => {
                    subscribed = true;
                    session
                        .handle_input(Input::Command(Command::Alarm(
                            AlarmCommand::StartMotionAlarm { channel: 0 },
                        )))
                        .unwrap();
                    session
                        .handle_input(Input::Command(Command::SubscribeStream(
                            StreamSubscription {
                                channel: 0,
                                stream_type: StreamType::Main,
                                expected_width: 640,
                                expected_height: 360,
                            },
                        )))
                        .unwrap();
                }
                Output::Event(Event::VideoFrame { .. }) => saw_video = true,
                Output::Event(Event::Alarm(AlertEvent::AlarmEventList(list))) => {
                    for alarm in &list.events {
                        if alarm.ai_types.contains("people") {
                            saw_people = true;
                        }
                        if alarm.ai_types.contains("vehicle") {
                            saw_vehicle = true;
                        }
                    }
                }
                Output::Event(_) => {}
                Output::Timeout(_) => break,
            }
        }
        match socket.read(&mut recv_buf) {
            Ok(0) => break,
            Ok(n) => {
                session
                    .handle_input(Input::TcpData(Instant::now(), &recv_buf[..n]))
                    .unwrap();
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => panic!("unexpected Baichuan TCP error: {err}"),
        }
    }

    assert!(saw_video, "Reolink fake camera did not stream H.264 video");
    assert!(
        saw_people,
        "Reolink fake camera did not push AlarmEventList with people"
    );
    assert!(
        saw_vehicle,
        "Reolink fake camera did not push AlarmEventList with vehicle"
    );
}
