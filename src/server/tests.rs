mod isapi_events;
mod session_authorization;

use super::*;
use crate::{
    api::proto::{health_command, stored_media_command},
    health::CameraHealthReason,
    profiles::{CameraProfileOverride, RuntimeProfile},
};

fn spawn_router_query_worker(mut router: crate::runtime::Router) -> std::thread::JoinHandle<usize> {
    std::thread::spawn(move || {
        // A wakeup can be empty, and request setup can precede the actual router query.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "test request never reached the router"
            );
            let handled = router.wait_and_drain(Some(remaining)).unwrap();
            if handled != 0 {
                return handled;
            }
        }
    })
}

#[test]
fn pending_scheduled_camera_acknowledgement_leaves_configuration_writable() {
    let state = media_test_state();
    let camera = state.cameras.read().unwrap()[0].info.id.clone();
    state
        .privacy
        .replace_profile_overrides(std::collections::BTreeMap::from([(camera.clone(), true)]))
        .unwrap();
    let runtime = crate::keeppeek::KeepPeekLoop::new(crate::shutdown::Shutdown::new(), None);
    let receipt = state
        .submit_scheduled_camera(&camera, true, &runtime.control())
        .unwrap()
        .unwrap();
    let guard = state
        .config_update
        .try_lock()
        .expect("camera acknowledgement must not hold configuration writes");
    assert!(matches!(
        receipt.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    drop(guard);
    assert!(
        state
            .submit_scheduled_camera(&camera, false, &runtime.control())
            .unwrap()
            .is_none()
    );
}

#[test]
fn persisted_active_profile_privacy_is_restored_into_the_server_media_gate() {
    let camera_identity = uuid::Uuid::new_v4().to_string();
    let camera_ip = "192.0.2.10";
    let config = Config {
        runtime_profiles: crate::profiles::ProfileRegistry {
            revision: 1,
            active_profile_id: Some("away".to_owned()),
            profiles: BTreeMap::from([(
                "away".to_owned(),
                RuntimeProfile {
                    id: "away".to_owned(),
                    name: "Away".to_owned(),
                    revision: 1,
                    cameras: BTreeMap::from([(
                        camera_identity.clone(),
                        CameraProfileOverride {
                            privacy_enforced: Some(true),
                            ..CameraProfileOverride::default()
                        },
                    )]),
                },
            )]),
        },
        ..Config::default()
    };
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-active-profile-restart-{}",
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let config_path = directory.join("config.toml");
    let mut root: toml::Table = toml::Value::try_from(&config)
        .unwrap()
        .as_table()
        .unwrap()
        .clone();
    root.extend(
        toml::from_str::<toml::Table>(&format!(
            "[cameras.front]\nip = '{camera_ip}'\nprofile_identity = '{camera_identity}'\n"
        ))
        .unwrap(),
    );
    crate::config::write_configuration_table(&config_path, &root).unwrap();
    let config = crate::config::load_config(&config_path).unwrap();
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );

    let (active, epoch) = state
        .privacy_registry()
        .decision(camera_ip, chrono::Utc::now())
        .unwrap();

    assert!(active);
    assert!(
        !state
            .privacy_registry()
            .gate(camera_ip)
            .unwrap()
            .allows(epoch)
    );
    assert_eq!(
        state
            .runtime_profiles
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_profile_id
            .as_deref(),
        Some("away")
    );
    std::fs::remove_dir_all(directory).unwrap();
}

pub(super) fn fixture_video_keyframe(name: &str, media_type: mp4::MediaType) -> bytes::Bytes {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata")
        .join(name);
    let mut reader = mp4::read_mp4(std::fs::File::open(path).unwrap()).unwrap();
    let (&track_id, track) = reader
        .tracks()
        .iter()
        .find(|(_, track)| track.media_type().ok() == Some(media_type))
        .unwrap();
    let config = track.media_config_for_description(1).unwrap();
    let sample = (1..=track.sample_count())
        .find_map(|sample_id| {
            let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
            sample.is_sync.then_some(sample)
        })
        .unwrap();
    let mut data = Vec::new();
    let mut append = |nal: &[u8]| {
        data.extend_from_slice(&u32::try_from(nal.len()).unwrap().to_be_bytes());
        data.extend_from_slice(nal);
    };
    match config {
        mp4::MediaConfig::AvcConfig(config) => {
            append(&config.seq_param_set);
            append(&config.pic_param_set);
        }
        mp4::MediaConfig::HevcConfig(config) => {
            append(&config.vps);
            append(&config.sps);
            append(&config.pps);
        }
        _ => panic!("fixture must use H.264 or H.265"),
    }
    data.extend_from_slice(&sample.bytes);
    bytes::Bytes::from(data)
}

#[test]
fn indexed_video_format_reports_coded_dimensions() {
    let initialization = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4"),
    )
    .unwrap();

    let format = indexed_video_format(&initialization, None).unwrap();

    assert_eq!((format.decoder.width, format.decoder.height), (640, 368));

    let h265 = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4"),
    )
    .unwrap();
    let h265_format = indexed_video_format(&h265, None).unwrap();
    assert_eq!(h265_format.decoder.codec, "hvc1.1.6.L63.90");
    assert_eq!(
        h265_format.mp4_content_type,
        "video/mp4; codecs=\"hvc1.1.6.L63.90\""
    );
    assert_eq!(
        (h265_format.decoder.width, h265_format.decoder.height),
        (640, 360)
    );
}

#[test]
fn indexed_video_format_follows_the_fragment_codec_description() {
    fn fixture(name: &str, media_type: mp4::MediaType) -> (mp4::MediaConfig, mp4::Mp4Sample) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata")
            .join(name);
        let mut reader = mp4::read_mp4(std::fs::File::open(path).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(media_type))
            .unwrap();
        let config = track.media_config_for_description(1).unwrap();
        let mut sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample)
            })
            .unwrap();
        sample.start_time = 0;
        sample.duration = 3_000;
        (config, sample)
    }

    let (h264, h264_sample) = fixture("cc-4k-640x360-h264.mp4", mp4::MediaType::H264);
    let (h265, mut h265_sample) = fixture("cc-4k-640x360-h265.mp4", mp4::MediaType::H265);
    h265_sample.start_time = 9_000;
    let config = mp4::Mp4Config {
        major_brand: "iso6".parse().unwrap(),
        minor_version: 1,
        compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
        timescale: 1_000,
    };
    let track = mp4::FragmentedTrackConfig {
        track_type: mp4::TrackType::Video,
        timescale: 90_000,
        language: "und".to_owned(),
        sample_descriptions: vec![h264, h265],
    };
    let mut writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
        Cursor::new(Vec::new()),
        &config,
        &[track],
    )
    .unwrap();
    let initialization = writer.initialization();
    writer
        .write_sample_with_description(1, 1, h264_sample)
        .unwrap();
    writer.flush_fragment().unwrap();
    writer
        .write_sample_with_description(1, 2, h265_sample)
        .unwrap();
    let h265_fragment = writer.write_end().unwrap().unwrap();
    let buffer = writer.into_writer().into_inner();
    let initialization = &buffer
        [initialization.offset as usize..(initialization.offset + initialization.size) as usize];
    let fragment = &buffer[h265_fragment.range.offset as usize
        ..(h265_fragment.range.offset + h265_fragment.range.size) as usize];

    let content_type = fragmented_mp4_content_type(initialization).unwrap();
    assert!(content_type.contains("avc1"));
    assert!(content_type.contains("hev1"));
    let format = indexed_video_format(initialization, Some(fragment)).unwrap();
    assert!(format.decoder.codec.starts_with("hev1"));
    assert_eq!((format.decoder.width, format.decoder.height), (640, 360));
    assert_eq!(format.keyframe_content_type, "video/h265; format=hvcc");
}

#[test]
fn stored_media_periods_normalize_h264_h265_h264_archive_gops() {
    fn fixture(name: &str, media_type: mp4::MediaType) -> (mp4::MediaConfig, mp4::Mp4Sample) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata")
            .join(name);
        let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(media_type))
            .unwrap();
        let config = track.media_config_for_description(1).unwrap();
        let mut sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample)
            })
            .unwrap();
        sample.start_time = 0;
        sample.duration = 90_000;
        (config, sample)
    }

    let (h264, mut h264_sample) = fixture("cc-4k-640x360-h264.mp4", mp4::MediaType::H264);
    let (h265, mut h265_sample) = fixture("cc-4k-640x360-h265.mp4", mp4::MediaType::H265);
    let track = mp4::FragmentedTrackConfig {
        track_type: mp4::TrackType::Video,
        timescale: 90_000,
        language: "und".to_owned(),
        sample_descriptions: vec![h264, h265],
    };
    let mut writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
        Cursor::new(Vec::new()),
        &mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        },
        &[track],
    )
    .unwrap();
    let initialization = writer.initialization();
    writer
        .write_sample_with_description(1, 1, h264_sample.clone())
        .unwrap();
    let first = writer.flush_fragment().unwrap().unwrap();
    h265_sample.start_time = 90_000;
    writer
        .write_sample_with_description(1, 2, h265_sample)
        .unwrap();
    let second = writer.flush_fragment().unwrap().unwrap();
    h264_sample.start_time = 180_000;
    writer
        .write_sample_with_description(1, 1, h264_sample)
        .unwrap();
    let third = writer.write_end().unwrap().unwrap();
    let bytes = writer.into_writer().into_inner();
    let initialization = &bytes
        [initialization.offset as usize..(initialization.offset + initialization.size) as usize];
    let periods = [first, second, third]
        .into_iter()
        .map(|fragment| {
            stored_media_period(
                initialization,
                bytes[fragment.range.offset as usize
                    ..(fragment.range.offset + fragment.range.size) as usize]
                    .to_vec(),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        periods
            .iter()
            .map(|period| period.sample_descriptions.as_slice())
            .collect::<Vec<_>>(),
        vec![&[1][..], &[2][..], &[1][..]]
    );
    assert!(periods[0].content_type.contains("avc1"));
    assert!(periods[1].content_type.contains("hev1"));
    assert!(periods[2].content_type.contains("avc1"));
    for period in periods {
        let mut media = period.initialization;
        media.extend_from_slice(&period.fragment);
        let reader =
            mp4::Mp4Reader::read_header(Cursor::new(media.clone()), media.len() as u64).unwrap();
        let video = reader.tracks()[&1].sample_description_count();
        assert_eq!(video, 1);
        assert_eq!(reader.tracks()[&1].sample_description_index(1).unwrap(), 1);
    }
}

#[test]
fn stored_media_batch_allows_codec_changes_between_recordings() {
    fn write_source(
        fixture_name: &str,
        media_type: mp4::MediaType,
        path: &Path,
        recording_id: &str,
        start_ms: i64,
    ) -> CatalogMediaFragment {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata")
            .join(fixture_name);
        let mut reader = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(media_type))
            .unwrap();
        let config = track.media_config_for_description(1).unwrap();
        let mut sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample)
            })
            .unwrap();
        sample.start_time = 0;
        sample.duration = 90_000;
        let track = mp4::TrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            media_conf: config,
        };
        let mut writer = mp4::FragmentedMp4Writer::write_start(
            File::create(path).unwrap(),
            &mp4::Mp4Config {
                major_brand: "iso6".parse().unwrap(),
                minor_version: 1,
                compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
                timescale: 1_000,
            },
            &[track],
        )
        .unwrap();
        let initialization = writer.initialization();
        writer.write_sample(1, sample).unwrap();
        let fragment = writer.write_end().unwrap().unwrap();
        CatalogMediaFragment {
            archive: None,
            recording_id: recording_id.to_owned(),
            recording_started_at_ms: start_ms,
            path: path.to_string_lossy().into_owned(),
            init_offset: initialization.offset,
            init_len: initialization.size,
            sequence: 1,
            start_ms,
            duration_ms: 1_000,
            byte_offset: fragment.range.offset,
            byte_len: fragment.range.size,
        }
    }

    let directory =
        std::env::temp_dir().join(format!("keeppeek-stored-periods-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&directory).unwrap();
    let fragments = vec![
        write_source(
            "cc-4k-640x360-h264.mp4",
            mp4::MediaType::H264,
            &directory.join("h264.mp4"),
            "h264",
            0,
        ),
        write_source(
            "cc-4k-640x360-h265.mp4",
            mp4::MediaType::H265,
            &directory.join("h265.mp4"),
            "h265",
            1_000,
        ),
    ];

    let batch = encode_stored_media_fragments(
        "mixed-recordings",
        1,
        0,
        DataChannelTarget::Reliable,
        fragments,
        StoredMediaIdentifiers::default(),
    )
    .unwrap();
    let content_types = batch
        .messages
        .iter()
        .filter_map(|message| match message.message.message.as_ref() {
            Some(proto::message::Message::StoredMedia(stored)) => match stored.message.as_ref() {
                Some(proto::stored_media_message::Message::Initialization(init)) => {
                    Some(init.content_type.as_str())
                }
                _ => None,
            },
            _ => None,
        })
        .collect::<HashSet<_>>();
    assert_eq!(content_types.len(), 2);
    assert!(
        content_types
            .iter()
            .any(|content_type| content_type.contains("avc1"))
    );
    assert!(
        content_types
            .iter()
            .any(|content_type| content_type.contains("hev1"))
    );
    std::fs::remove_dir_all(directory).unwrap();
}

use crate::logging::LogFilterFile;
use crate::storage::RecordingCatalog;
use crate::test_support::TestCameraCatalog;
use std::net::SocketAddr;
fn response_data(response: Response) -> Vec<u8> {
    let (mut reader, _) = response.data.into_reader_and_size();
    let mut data = Vec::new();
    reader.read_to_end(&mut data).unwrap();
    data
}

fn gzip_json(value: &impl Serialize) -> Vec<u8> {
    let json = serde_json::to_vec(value).unwrap();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json).unwrap();
    encoder.finish().unwrap()
}

fn assert_independent_player_accepts(path: &Path) {
    if std::env::var_os("KEEPPEEK_VALIDATE_EXPORT_MEDIA").is_none() {
        return;
    }
    let probe = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
        .expect("ffprobe must be installed for media validation");
    assert!(
        probe.status.success(),
        "ffprobe rejected export: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let probe: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let video = &probe["streams"][0];
    assert_eq!(video["codec_name"], "h264");
    assert!(video["width"].as_u64().is_some_and(|value| value > 0));
    assert!(video["height"].as_u64().is_some_and(|value| value > 0));

    let decode = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "null", "-"])
        .output()
        .expect("ffmpeg must be installed for media validation");
    assert!(
        decode.status.success() && decode.stderr.is_empty(),
        "ffmpeg rejected export: {}",
        String::from_utf8_lossy(&decode.stderr)
    );
}

pub(super) fn test_control_handler(state: ServerState) -> ServerControlHandler {
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    ServerControlHandler::new(state, router_tx)
}

#[test]
fn event_workflow_server_enforces_principal_and_camera_boundaries() {
    let directory = std::env::temp_dir().join(format!("workflow-server-{}", Uuid::new_v4()));
    let catalog = crate::storage::RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let mut event = crate::storage::catalog::tests::test_event("workflow-server", 1_000);
    event.camera_id = "127.0.0.1".to_owned();
    handle.insert_event(event).unwrap();
    let mut state = media_test_state();
    state.catalog = Some(handle.clone());
    let alice = state
        .access_manager
        .create_credential("Alice", None, AccessRole::User, None, 1_000)
        .unwrap();
    let bob = restricted_test_user(&state);
    bind_credential_test_session(&state, SessionId::from_u64(1211), alice.access_key);
    bind_credential_test_session(&state, SessionId::from_u64(1212), bob.access_key);
    let handler = test_control_handler(state.clone());
    let target = proto::EventWorkflowTarget {
        source_id: "127.0.0.1".to_owned(),
        event_id: "workflow-server".to_owned(),
    };
    let request = workflow_test_request(proto::event_workflow_command::Action::Review(
        proto::MutateEventReviews {
            changes: vec![proto::EventReviewChange {
                target: Some(target.clone()),
                expected_revision: 0,
                reviewed: true,
                dismissed: false,
            }],
        },
    ));
    let accepted = handler.handle_for_session(SessionId::from_u64(1211), request.clone());
    assert!(matches!(
        accepted.response.result,
        Some(control_response::Result::Ok(_))
    ));
    let denied = handler.handle_for_session(SessionId::from_u64(1212), request.clone());
    assert!(matches!(
        denied.response.result,
        Some(control_response::Result::Error(_))
    ));
    let key = crate::storage::catalog::workflow::EventKey {
        source_id: target.source_id.clone(),
        event_id: target.event_id.clone(),
    };
    assert!(
        !handle
            .event_workflow(&bob.metadata.id.to_string(), vec![key.clone()])
            .unwrap()[0]
            .reviewed
    );
    let stale = handler.handle_for_session(SessionId::from_u64(1211), request);
    let Some(control_response::Result::Error(error)) = stale.response.result else {
        panic!("stale workflow write must fail");
    };
    let detail = proto::EventWorkflowError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::EventWorkflowErrorCode::Conflict as i32);
    assert_eq!(detail.current.unwrap().review_revision, 1);
    let bookmark_request = workflow_test_request(proto::event_workflow_command::Action::Bookmark(
        proto::EventBookmarkChange {
            target: Some(target),
            expected_revision: 0,
            active: true,
            note: "Shared".to_owned(),
        },
    ));
    let created = handler.handle_for_session(SessionId::from_u64(1211), bookmark_request);
    assert!(matches!(
        created.response.result,
        Some(control_response::Result::Ok(_))
    ));
    state
        .access_manager
        .set_camera_access(
            bob.metadata.id,
            bob.metadata.revision,
            crate::access::CameraAccess::unrestricted(),
        )
        .unwrap();
    bind_credential_test_session(&state, SessionId::from_u64(1212), bob.access_key);
    let principal = state
        .api_session_owners
        .lock()
        .unwrap()
        .get(&SessionId::from_u64(1212))
        .unwrap()
        .principal
        .clone();
    assert!(
        event_workflow::dispatch(
            &state,
            &principal,
            proto::EventWorkflowCommand {
                local_workspace_id: String::new(),
                expected_actor_id: principal.id(),
                action: Some(proto::event_workflow_command::Action::Bookmark(
                    proto::EventBookmarkChange {
                        target: Some(proto::EventWorkflowTarget {
                            source_id: key.source_id.clone(),
                            event_id: key.event_id.clone()
                        }),
                        expected_revision: 1,
                        active: false,
                        note: String::new(),
                    }
                )),
            }
        )
        .is_err()
    );
    assert!(
        handle
            .event_workflow(&bob.metadata.id.to_string(), vec![key])
            .unwrap()[0]
            .bookmark
            .as_ref()
            .unwrap()
            .active
    );
    drop(handler);
    drop(state);
    drop(handle);
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

fn workflow_test_request(action: proto::event_workflow_command::Action) -> proto::Request {
    proto::Request {
        request_id: 121,
        command: Some(control_request::Command::EventWorkflowCommand(
            proto::EventWorkflowCommand {
                local_workspace_id: String::new(),
                expected_actor_id: String::new(),
                action: Some(action),
            },
        )),
    }
}

pub(super) fn secured_test_state() -> ServerState {
    let mut state = ServerState::empty();
    let access_key = AccessKey::parse("550e8400-e29b-41d4-a716-446655440000").unwrap();
    state.access_key = Arc::new(RwLock::new(access_key));
    state.access_manager = AccessManager::ephemeral(access_key);
    state.require_secure_remote = false;
    state.allowed_origins = Arc::new(HashSet::from(["https://home.example.net".to_owned()]));
    state
}

#[test]
fn api_request_origin_allows_local_and_mdns_same_origin_but_rejects_unlisted_public_ip() {
    let state = secured_test_state();
    for (host, origin, secure, allowed) in [
        ("127.0.0.1:8081", "http://127.0.0.1:8081", false, true),
        ("192.168.1.25:8081", "http://192.168.1.25:8081", false, true),
        ("localhost:8081", "http://localhost:8081", false, true),
        ("keeppeek.local", "https://keeppeek.local", true, true),
        (
            "198.51.100.4:8081",
            "http://198.51.100.4:8081",
            false,
            false,
        ),
        ("evil.example", "https://evil.example", true, false),
    ] {
        let headers = vec![
            ("Host".into(), host.into()),
            ("Origin".into(), origin.into()),
        ];
        let req = if secure {
            Request::fake_https_from(
                "127.0.0.1:50000".parse().unwrap(),
                "POST",
                "/create",
                headers,
                vec![],
            )
        } else {
            Request::fake_http("POST", "/create", headers, vec![])
        };
        let res = api_request_origin(&req, &state);
        assert_eq!(res.is_ok(), allowed, "host={host} origin={origin}");
    }
}

pub(super) fn test_session_record(
    principal: ApiPrincipal,
    address: IpAddr,
    reason: ClientClassificationReason,
) -> ApiSessionRecord {
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    ApiSessionRecord {
        lifecycle: Arc::default(),
        principal,
        classification: ClientClassification {
            peer_address: address,
            effective_address: address,
            local: matches!(
                reason,
                ClientClassificationReason::DirectLocal
                    | ClientClassificationReason::TrustedProxyLocal
            ),
            reason,
        },
        created_at_ms: now_ms,
        last_activity_at_ms: now_ms,
        absolute_expires_at_ms: now_ms.saturating_add(60_000),
        last_activity: Instant::now(),
    }
}

pub(super) fn local_test_session() -> ApiSessionRecord {
    test_session_record(
        ApiPrincipal::local(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        ClientClassificationReason::DirectLocal,
    )
}

fn restricted_test_user(state: &ServerState) -> IssuedCredential {
    let mut issued = state
        .access_manager
        .create_credential("Restricted viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    issued.metadata = state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess::default(),
        )
        .unwrap();
    issued
}

pub(super) fn bind_credential_test_session(
    state: &ServerState,
    session_id: SessionId,
    key: AccessKey,
) {
    let address = "203.0.113.7".parse().unwrap();
    let authorization = format!("Bearer {}", key.canonical());
    let authenticated = state
        .access_manager
        .authenticate(address, &[&authorization], 2_000, Instant::now())
        .unwrap();
    state.api_session_owners.lock().unwrap().insert(
        session_id,
        test_session_record(
            ApiPrincipal::credential(authenticated),
            address,
            ClientClassificationReason::DirectRemote,
        ),
    );
}

fn bearer_header() -> (String, String) {
    (
        "Authorization".to_owned(),
        "Bearer 550e8400-e29b-41d4-a716-446655440000".to_owned(),
    )
}

pub(super) fn media_test_state() -> ServerState {
    let config = CameraConfig {
        events: Default::default(),
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        name: Some("front-door".to_owned()),
        display_name: Some("Front Door".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let mut state = ServerState::empty();
    state.cameras = Arc::new(RwLock::new(vec![camera_entry(&config, None)]));
    state
}

fn media_intent_test_value() -> prost_types::Struct {
    use prost_types::{Value, value::Kind};
    let fields = std::collections::BTreeMap::from([
        (
            "role".to_owned(),
            Value {
                kind: Some(Kind::StringValue("publish".to_owned())),
            },
        ),
        (
            "source_id".to_owned(),
            Value {
                kind: Some(Kind::StringValue("front-door".to_owned())),
            },
        ),
        (
            "media_kind".to_owned(),
            Value {
                kind: Some(Kind::StringValue("video".to_owned())),
            },
        ),
        (
            "desired".to_owned(),
            Value {
                kind: Some(Kind::BoolValue(true)),
            },
        ),
        (
            "recording_mode".to_owned(),
            Value {
                kind: Some(Kind::StringValue("disabled".to_owned())),
            },
        ),
    ]);
    prost_types::Struct { fields }
}

#[test]
fn connected_stream_identities_remain_unknown_when_router_omits_them() {
    let aggregate_only = CameraStatus {
        id: crate::api::CameraId::new("front-door"),
        lifecycle: CameraLifecycle::Connected,
        expected_streams: Vec::new(),
        connected_streams: Vec::new(),
        last_error: None,
    };
    assert_eq!(connected_video_stream_ids(Some(&aggregate_only)), None);

    let known_empty = CameraStatus {
        expected_streams: vec!["main".to_owned()],
        ..aggregate_only
    };
    assert_eq!(
        connected_video_stream_ids(Some(&known_empty)),
        Some(Vec::new())
    );
}

#[test]
fn local_audio_health_uses_its_own_transport_without_counting_video() {
    use crate::stats::{CameraReport, IngressStats, audio_report};

    let state = media_test_state();
    let mut ingress = IngressStats::new();
    let previous = ingress.snapshot();
    ingress.on_audio_frame(160);
    let received = ingress.snapshot();
    let audio = audio_report(&received, &received.rates_since(&previous), Some("AAC")).unwrap();
    for source in [StreamKind::Main, StreamKind::Sub] {
        state.health.publish_from(
            CameraReport {
                ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                name: None,
                brand: None,
                port: 554,
                streams: vec![audio.clone()],
            },
            source,
        );
    }
    let router_status = CameraStatus {
        id: crate::api::CameraId::new("front-door"),
        lifecycle: CameraLifecycle::Reconnecting,
        expected_streams: vec!["main".into(), "sub".into()],
        connected_streams: vec!["main".into()],
        last_error: None,
    };
    let context = CameraProjectionContext {
        router_status: Some(&router_status),
        recording_health: &HashMap::new(),
        battery_wake: None,
        storage_config: &state.storage_config,
        uptime_seconds: 60,
        session_grace: false,
    };
    let camera = state.camera_entries().remove(0);
    let project = |mut reports: Vec<crate::stats::CameraHealthReport>| {
        project_camera_snapshot(
            &camera,
            state.camera_info(&camera),
            reports.remove(0).streams,
            &context,
        )
    };
    let local = project(state.health.local_stream_snapshot());
    let main = local
        .streams
        .iter()
        .find(|s| s.ingress.report.kind == "audio_main")
        .unwrap();
    let sub = local
        .streams
        .iter()
        .find(|s| s.ingress.report.kind == "audio_sub")
        .unwrap();
    assert_eq!(main.dimensions.transport_connected, Some(true));
    assert_eq!(main.reason, CameraHealthReason::Healthy);
    assert_eq!(sub.dimensions.transport_connected, Some(false));
    assert_eq!(sub.reason, CameraHealthReason::TransportReconnecting);
    assert!(!main.dimensions.recording_requested && !sub.dimensions.recording_requested);
    assert_eq!(local.dimensions.reporting_video_streams, 0);
    assert_eq!(local.dimensions.fresh_video_streams, 0);
    assert_eq!(local.dimensions.decodable_video_streams, 0);

    let public = project(state.health.snapshot());
    assert_eq!(public.streams.len(), 1);
    assert_eq!(public.streams[0].ingress.report.kind, "audio");
    assert_eq!(
        public.streams[0].dimensions.transport_connected,
        Some(false)
    );
}

#[test]
fn woken_battery_camera_projects_starting_then_healthy_without_stale_flash() {
    let state = media_test_state();
    let mut camera = state.camera_entries().remove(0);
    camera.sleep_when_idle = true;
    camera.configuration.recording_mode = CameraRecordingMode::EventOnly;
    camera.info.profiles = vec![crate::api::ProfileSummary {
        name: "mainStream".into(),
        stream: "main".into(),
        encoding: Some("h265".into()),
        resolution: Some("2880x1616".into()),
        framerate: Some(15.0),
        bitrate_kbps: None,
        gop: None,
        h264_profile: None,
        audio: None,
    }];
    let ip = camera.info.ip.parse::<IpAddr>().unwrap();
    state.health.note_session_started(ip);

    let router_status = CameraStatus {
        id: crate::api::CameraId::new("front-door"),
        lifecycle: CameraLifecycle::Connected,
        expected_streams: vec!["main".into()],
        connected_streams: vec!["main".into()],
        last_error: None,
    };
    let context = CameraProjectionContext {
        router_status: Some(&router_status),
        recording_health: &HashMap::new(),
        battery_wake: None,
        storage_config: &state.storage_config,
        uptime_seconds: 3_600,
        session_grace: state.health.in_session_grace(ip),
    };
    assert!(context.session_grace);

    let starting =
        project_camera_snapshot(&camera, state.camera_info(&camera), Vec::new(), &context);
    assert_eq!(starting.state, CameraHealthState::Starting);
    assert_eq!(starting.dimensions.battery_sleeping, Some(false));

    state.health.publish_from(
        crate::stats::CameraReport {
            ip,
            name: Some("Front Door".into()),
            brand: Some("Reolink".into()),
            port: 9000,
            streams: vec![crate::stats::StreamReport {
                kind: "video_main".into(),
                session_duration_ms: 2_000,
                codec: Some("h265".into()),
                resolution: Some("2880x1616".into()),
                fps: 15.0,
                expected_fps: 15.0,
                kf_fps: 0.5,
                kbps: 360.0,
                max_frame_kb: 80.0,
                gap_min_ms: 0.0,
                gap_avg_ms: 67.0,
                gap_max_ms: 100.0,
                jitter_samples: 30,
                jitter_p50_ms: 15.0,
                jitter_p99_ms: 40.0,
                frames: Some(30),
                bytes: Some(90_000),
                keyframes: Some(1),
                reconnects: Some(1),
                drops: Some(0),
                errors: Some(0),
            }],
        },
        crate::keeppeek::StreamKind::Main,
    );
    let healthy = project_camera_snapshot(
        &camera,
        state.camera_info(&camera),
        state.health.snapshot().remove(0).streams,
        &context,
    );
    assert_eq!(healthy.state, CameraHealthState::Healthy);
}

#[test]
fn manual_single_stream_rtsp_camera_entry_exposes_only_configured_stream() {
    let base_config = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.91".parse().unwrap(),
        name: Some("public-demo".to_owned()),
        display_name: Some("UC San Diego".to_owned()),
        manufacturer: None,
        username: "guest".to_owned(),
        password: "guest".to_owned(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: Some("rtsp://192.0.2.91/axis-media/media.amp".to_owned()),
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::EventOnly,
        event_recording_duration_secs: 30,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };

    let configured = crate::cameras::configured_cameras(&HashMap::from([(
        "demo".to_owned(),
        vec![base_config.clone()],
    )]));
    let runtime_camera = configured.get(&base_config.ip).unwrap();

    let with_camera = camera_entry(&base_config, Some(runtime_camera));
    assert_eq!(
        with_camera
            .info
            .profiles
            .iter()
            .map(|profile| profile.stream.as_str())
            .collect::<Vec<_>>(),
        vec!["main"]
    );
    let without_camera = camera_entry(&base_config, None);
    assert_eq!(
        without_camera
            .info
            .profiles
            .iter()
            .map(|profile| profile.stream.as_str())
            .collect::<Vec<_>>(),
        vec!["main"]
    );

    let sub_only_config = CameraConfig {
        main_rtsp_url: None,
        sub_rtsp_url: Some("rtsp://192.0.2.91/sub".to_owned()),
        ..base_config.clone()
    };
    let sub_configured = crate::cameras::configured_cameras(&HashMap::from([(
        "demo".to_owned(),
        vec![sub_only_config.clone()],
    )]));
    let sub_entry = camera_entry(&sub_only_config, sub_configured.get(&sub_only_config.ip));
    assert_eq!(
        sub_entry
            .info
            .profiles
            .iter()
            .map(|profile| profile.stream.as_str())
            .collect::<Vec<_>>(),
        vec!["sub"]
    );

    let auto_config = CameraConfig {
        main_rtsp_url: None,
        sub_rtsp_url: None,
        ..base_config
    };
    let auto_entry = camera_entry(&auto_config, None);
    assert_eq!(
        auto_entry
            .info
            .profiles
            .iter()
            .map(|profile| profile.stream.as_str())
            .collect::<Vec<_>>(),
        vec!["main", "sub"]
    );
}

#[test]
fn detector_failure_does_not_demote_healthy_camera_recording() {
    let camera = project_camera_health(&CameraHealthEvidence {
        expected: true,
        lifecycle: Some(CameraLifecycle::Connected),
        startup_grace: false,
        report_age_ms: Some(100),
        frames_fresh: Some(true),
        decodable: Some(true),
        frame_rate_healthy: Some(true),
        recent_reconnects: 0,
        recent_drops: 0,
        recent_errors: 0,
        recording_requested: true,
        recording_progressing: Some(true),
        battery_sleeping: None,
    });
    let external_findings = [HealthIssue {
        severity: "warning".to_owned(),
        scope: "object-detector".to_owned(),
        message: "External detector is unavailable".to_owned(),
        camera_id: None,
        operational_event_id: None,
        timeline_start_ms: None,
        timeline_end_ms: None,
    }];

    assert_eq!(camera.state, CameraHealthState::Healthy);
    assert_eq!(camera.reason, CameraHealthReason::Healthy);
    assert_eq!(server_health_status(&external_findings), "degraded");
}

#[test]
fn server_health_emits_mcp_warning_issue_only_when_camera_debugging_enabled() {
    let base_state = media_test_state();
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let default_health = server_health(&tx, &base_state);
    assert_eq!(worker.join().unwrap(), 1);
    assert!(
        !default_health
            .issues
            .iter()
            .any(|issue| issue.scope == "mcp")
    );

    let debug_state = media_test_state().with_mcp_config(crate::config::mcp::McpConfig {
        enabled: true,
        allow_camera_debugging: true,
        debug_camera_ids: vec!["192.0.2.10".to_owned()],
        ..crate::config::mcp::McpConfig::default()
    });
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let debug_health = server_health(&tx, &debug_state);
    assert_eq!(worker.join().unwrap(), 1);
    assert_eq!(debug_health.status, "degraded");
    let mcp_issue = debug_health
        .issues
        .iter()
        .find(|issue| issue.scope == "mcp")
        .expect("mcp warning issue should be present");
    assert_eq!(mcp_issue.severity, "warning");
    assert!(mcp_issue.message.contains("PCAPNG"));
    assert!(mcp_issue.message.contains("camera credentials"));
    assert!(mcp_issue.message.contains("192.0.2.10"));
    assert_eq!(mcp_issue.camera_id, None);
    let proto = health_snapshot::proto_health_snapshot(&debug_state, debug_health);
    let proto_mcp = proto
        .issues
        .iter()
        .find(|issue| issue.scope == "mcp")
        .expect("proto mcp warning issue should be present");
    assert_eq!(proto_mcp.camera_id, None);
}

#[test]
fn health_issues_preserve_camera_id_for_camera_issues_only() {
    let state = media_test_state();
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let mut health = server_health(&tx, &state);
    assert_eq!(worker.join().unwrap(), 1);
    let camera_id = health.cameras[0].id.clone();
    health.issues.push(HealthIssue {
        severity: "warning".to_owned(),
        scope: "camera".to_owned(),
        message: "stream stalled".to_owned(),
        camera_id: Some(camera_id.clone()),
        operational_event_id: None,
        timeline_start_ms: None,
        timeline_end_ms: None,
    });
    let proto = health_snapshot::proto_health_snapshot(&state, health);
    let camera_issue = proto
        .issues
        .iter()
        .find(|issue| issue.scope == "camera")
        .expect("camera issue should be present");
    assert_eq!(camera_issue.camera_id.as_deref(), Some(camera_id.as_str()));
}

#[test]
fn format_byte_count_formats_human_readable_si_units_and_rounding_boundaries() {
    assert_eq!(format_byte_count(0), "0 B");
    assert_eq!(format_byte_count(999), "999 B");
    assert_eq!(format_byte_count(1_000), "1.00 kB");
    assert_eq!(format_byte_count(9_994_999), "9.99 MB");
    assert_eq!(format_byte_count(9_995_000), "10.0 MB");
    assert_eq!(format_byte_count(99_949_999), "99.9 MB");
    assert_eq!(format_byte_count(99_950_000), "100 MB");
    assert_eq!(format_byte_count(512_000_000), "512 MB");
    assert_eq!(format_byte_count(999_499_999), "999 MB");
    assert_eq!(format_byte_count(999_500_000), "1.00 GB");
    assert_eq!(format_byte_count(11_260_157_952), "11.3 GB");
    assert_eq!(format_byte_count(26_843_545_600), "26.8 GB");
    assert_eq!(format_byte_count(u64::MAX), "18.4 EB");
}

#[test]
fn storage_safety_health_issue_formats_pressure_and_paused_states() {
    use crate::storage::safety::{
        StoragePressure, StorageRecordingState, StorageSafetyHealthSnapshot,
    };

    let normal = StorageSafetyHealthSnapshot::default();
    assert!(storage_safety_health_issue(&normal).is_none());

    let warning = StorageSafetyHealthSnapshot {
        pressure: StoragePressure::Warning,
        recording_state: StorageRecordingState::Degraded,
        available_bytes: Some(11_260_157_952),
        recovery_free_bytes: 26_843_545_600,
        ..StorageSafetyHealthSnapshot::default()
    };
    let warning_issue =
        storage_safety_health_issue(&warning).expect("warning pressure should emit issue");
    assert_eq!(warning_issue.severity, "warning");
    assert_eq!(warning_issue.scope, "storage");
    assert_eq!(
        warning_issue.message,
        "Recording storage has 11.3 GB available; cleanup recovery target is 26.8 GB"
    );

    let critical = StorageSafetyHealthSnapshot {
        pressure: StoragePressure::Critical,
        recording_state: StorageRecordingState::Degraded,
        available_bytes: Some(512_000_000),
        recovery_free_bytes: 2_500_000_000,
        ..StorageSafetyHealthSnapshot::default()
    };
    let critical_issue =
        storage_safety_health_issue(&critical).expect("critical pressure should emit issue");
    assert_eq!(critical_issue.severity, "critical");
    assert_eq!(
        critical_issue.message,
        "Recording storage has 512 MB available; cleanup recovery target is 2.50 GB"
    );

    let paused = StorageSafetyHealthSnapshot {
        pressure: StoragePressure::Critical,
        recording_state: StorageRecordingState::Paused,
        last_failure: None,
        ..StorageSafetyHealthSnapshot::default()
    };
    let paused_issue =
        storage_safety_health_issue(&paused).expect("paused state should emit issue");
    assert_eq!(paused_issue.severity, "critical");
    assert_eq!(
        paused_issue.message,
        "Recording is paused because storage cleanup could not restore headroom"
    );

    let blocked = StorageSafetyHealthSnapshot {
        pressure: StoragePressure::Warning,
        recording_state: StorageRecordingState::Degraded,
        available_bytes: Some(11_260_157_952),
        recovery_free_bytes: 26_843_545_600,
        blocked_by_retention: true,
        retention_held_files: 3,
        ..StorageSafetyHealthSnapshot::default()
    };
    let blocked_issue =
        storage_safety_health_issue(&blocked).expect("retention-blocked warning should emit issue");
    assert_eq!(
        blocked_issue.message,
        "Recording storage has 11.3 GB available; cleanup recovery target is 26.8 GB, but 3 recording(s) are held by active retention policies"
    );
}

#[test]
fn proto_camera_source_session_with_wake_advertises_rtp_variants_while_sleeping() {
    let state = media_test_state();
    let camera = state.cameras.read().unwrap()[0].info.clone();
    assert!(proto_camera_source_session(&camera, &state.webrtc).is_none());
    let wake_session = proto_camera_source_session_with_wake(&camera, &state.webrtc, true)
        .expect("sleep_when_idle camera must advertise a wakeable source session");
    assert_eq!(wake_session.source_id, camera.id);
    let variants = wake_session
        .video
        .expect("video capability present")
        .variants;
    let ids = variants
        .iter()
        .map(|variant| variant.variant_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["main", "sub"]);
    for variant in variants {
        assert_eq!(
            variant.delivery_transports,
            vec![proto::DeliveryTransport::Rtp as i32]
        );
    }
}

#[test]
fn sleep_when_idle_gates_to_reolink_battery_capable_and_survives_upsert() {
    let battery_ip: IpAddr = "192.0.2.21".parse().unwrap();
    let wired_ip: IpAddr = "192.0.2.22".parse().unwrap();
    let config = Config {
        camera_ingest: Some(crate::camera_ingest::Config {
            sources: vec![
                crate::camera_ingest::SourceConfig {
                    ip: battery_ip,
                    username: "admin".to_owned(),
                    password: "secret".to_owned(),
                    protocols: vec![crate::camera_ingest::IngestProtocol::Ftp],
                    sleep_when_idle: true,
                    smtp_wake_snapshot: true,
                    smtp_wake_record_secs: 0,
                },
                crate::camera_ingest::SourceConfig {
                    ip: wired_ip,
                    username: "admin".to_owned(),
                    password: "secret".to_owned(),
                    protocols: vec![crate::camera_ingest::IngestProtocol::Ftp],
                    sleep_when_idle: true,
                    smtp_wake_snapshot: true,
                    smtp_wake_record_secs: 0,
                },
            ],
            ..Default::default()
        }),
        ..Default::default()
    };

    let make_camera = |ip: IpAddr,
                       backend: CameraBackend,
                       transport: CameraTransport,
                       recording_mode: CameraRecordingMode| CameraConfig {
        events: Default::default(),
        ip,
        name: None,
        display_name: None,
        manufacturer: None,
        username: "admin".to_owned(),
        password: "secret".to_owned(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend,
        transport,
        record_generic_motion_events: false,
        recording_mode,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let battery_cfg = make_camera(
        battery_ip,
        CameraBackend::ReoProto,
        CameraTransport::Udp,
        CameraRecordingMode::EventOnly,
    );
    let wired_cfg = make_camera(
        wired_ip,
        CameraBackend::Retina,
        CameraTransport::Tcp,
        CameraRecordingMode::EventOnly,
    );
    let camera_configs =
        HashMap::from([("cameras".to_owned(), vec![battery_cfg.clone(), wired_cfg])]);
    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    );

    let battery_entry = state.camera(&battery_ip.to_string()).unwrap();
    assert!(battery_entry.sleep_when_idle);
    let wired_entry = state.camera(&wired_ip.to_string()).unwrap();
    assert!(!wired_entry.sleep_when_idle);

    // Runtime camera rebuild (as in start_runtime_camera) preserves sleep_when_idle on Reolink battery.
    let rebuilt_battery = camera_entry(&battery_cfg, None);
    assert!(!rebuilt_battery.sleep_when_idle);
    state.upsert_camera(rebuilt_battery);
    assert!(
        state
            .camera(&battery_ip.to_string())
            .unwrap()
            .sleep_when_idle
    );

    // Default backend="auto", transport="tcp" Reolink camera is eligible when not continuously recording.
    let mut auto_tcp_cfg = make_camera(
        battery_ip,
        CameraBackend::Auto,
        CameraTransport::Tcp,
        CameraRecordingMode::EventOnly,
    );
    auto_tcp_cfg.manufacturer = Some("Reolink".to_owned());
    let auto_tcp_entry = camera_entry(&auto_tcp_cfg, None);
    assert!(ServerState::is_reolink_battery_capable(&auto_tcp_entry));

    // Manual RTSP URL on backend="auto" routes to Retina, so it must NOT be sleep-eligible.
    let mut manual_rtsp_cfg = auto_tcp_cfg;
    manual_rtsp_cfg.main_rtsp_url = Some("rtsp://192.0.2.21/h264Preview_01_main".to_owned());
    let manual_rtsp_entry = camera_entry(&manual_rtsp_cfg, None);
    assert!(!ServerState::is_reolink_battery_capable(&manual_rtsp_entry));

    // backend="retina", transport="udp" Reolink camera must NOT be sleep-eligible.
    let mut retina_udp_cfg = make_camera(
        battery_ip,
        CameraBackend::Retina,
        CameraTransport::Udp,
        CameraRecordingMode::EventOnly,
    );
    retina_udp_cfg.manufacturer = Some("Reolink".to_owned());
    let retina_udp_entry = camera_entry(&retina_udp_cfg, None);
    assert!(!ServerState::is_reolink_battery_capable(&retina_udp_entry));

    // Continuous recording modes must never enable sleep_when_idle.
    for continuous_mode in [
        CameraRecordingMode::Sub,
        CameraRecordingMode::Main,
        CameraRecordingMode::Both,
        CameraRecordingMode::EventBoost,
    ] {
        let continuous_cfg = make_camera(
            battery_ip,
            CameraBackend::ReoProto,
            CameraTransport::Udp,
            continuous_mode,
        );
        assert!(
            !ServerState::is_reolink_battery_capable(&camera_entry(&continuous_cfg, None)),
            "continuous mode {continuous_mode:?} must not enable sleep_when_idle"
        );
    }

    // Converting a camera to wired RTSP clears sleep_when_idle.
    let converted_to_wired = make_camera(
        battery_ip,
        CameraBackend::Retina,
        CameraTransport::Tcp,
        CameraRecordingMode::EventOnly,
    );
    state.upsert_camera(camera_entry(&converted_to_wired, None));
    assert!(
        !state
            .camera(&battery_ip.to_string())
            .unwrap()
            .sleep_when_idle
    );
}

#[test]
fn reconnecting_and_degraded_battery_cameras_do_not_mask_as_sleeping() {
    let state = media_test_state();
    let mut camera = state.camera_entries().remove(0);
    camera.sleep_when_idle = true;
    camera.configuration.recording_mode = CameraRecordingMode::EventOnly;

    for (lifecycle, last_error, expected_state) in [
        (
            CameraLifecycle::Reconnecting,
            Some("401 unauthorized".to_owned()),
            CameraHealthState::Offline,
        ),
        (
            CameraLifecycle::Degraded,
            Some("sub stream failed".to_owned()),
            CameraHealthState::Stale,
        ),
    ] {
        let router_status = CameraStatus {
            id: crate::api::CameraId::new("front-door"),
            lifecycle,
            expected_streams: vec!["main".into()],
            connected_streams: if lifecycle == CameraLifecycle::Degraded {
                vec!["main".into()]
            } else {
                Vec::new()
            },
            last_error,
        };
        let context = CameraProjectionContext {
            router_status: Some(&router_status),
            recording_health: &HashMap::new(),
            battery_wake: None,
            storage_config: &state.storage_config,
            uptime_seconds: 3_600,
            session_grace: false,
        };
        let snapshot =
            project_camera_snapshot(&camera, state.camera_info(&camera), Vec::new(), &context);
        assert_eq!(snapshot.dimensions.battery_sleeping, Some(false));
        assert_ne!(
            snapshot.reason,
            crate::health::CameraHealthReason::BatterySleeping
        );
        assert_eq!(snapshot.state, expected_state);
    }

    let idle_context = CameraProjectionContext {
        router_status: None,
        recording_health: &HashMap::new(),
        battery_wake: None,
        storage_config: &state.storage_config,
        uptime_seconds: 3_600,
        session_grace: false,
    };
    let sleeping = project_camera_snapshot(
        &camera,
        state.camera_info(&camera),
        Vec::new(),
        &idle_context,
    );
    assert_eq!(sleeping.dimensions.battery_sleeping, Some(true));
    assert_eq!(sleeping.state, CameraHealthState::Stopped);
    assert_eq!(
        sleeping.reason,
        crate::health::CameraHealthReason::BatterySleeping
    );
}

#[test]
fn dashboard_health_skips_recording_catalog_history() {
    let path = std::env::temp_dir().join(format!("keeppeek-tui-catalog-{}", Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&path.join("recordings.db")).unwrap();
    let mut state = media_test_state();
    state.catalog = Some(catalog.handle());
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let dashboard = dashboard_health(&tx, &state).unwrap();
    assert_eq!(worker.join().unwrap(), 1);
    assert!(dashboard.storage.catalog.is_none());
    assert!(dashboard.system.disks.is_empty());
    assert!(dashboard.system.networks.is_empty());
    assert!(dashboard.system.temperatures.is_empty());
    assert!(dashboard.system.memory.total_bytes > 0);
    assert!(dashboard.system.process.resident_memory_bytes.is_some());
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let public = server_health(&tx, &state);
    assert!(public.storage.catalog.is_some());
    assert!(!public.system.disks.is_empty());
    assert_eq!(worker.join().unwrap(), 1);
    drop(state);
    catalog.shutdown();
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn dashboard_health_skips_event_history_queries_when_catalog_is_unavailable() {
    let folder = std::env::temp_dir().join(format!("keeppeek-tui-events-{}", Uuid::new_v4()));
    std::fs::create_dir(&folder).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&folder.join("recordings.db")).unwrap();
    let mut state = media_test_state();
    state.events =
        Some(EventStore::new(catalog.handle(), &folder.join("thumbnails"), 1024).unwrap());
    catalog.shutdown();

    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let dashboard = dashboard_health(&tx, &state).unwrap();
    assert_eq!(worker.join().unwrap(), 1);
    assert!(dashboard.operational_events.is_empty());
    assert!(dashboard.storage.catalog_bytes.is_none());
    assert!(!dashboard.issues.iter().any(|issue| {
        issue.scope == "storage"
            && issue
                .message
                .starts_with("Operational event history is unavailable")
    }));

    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let public = server_health(&tx, &state);
    assert_eq!(worker.join().unwrap(), 1);
    assert!(public.issues.iter().any(|issue| {
        issue.scope == "storage"
            && issue
                .message
                .starts_with("Operational event history is unavailable")
    }));
    drop(state);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn dashboard_health_rejects_a_collection_without_its_router() {
    let state = media_test_state();
    let (router, tx) = crate::runtime::Router::new().unwrap();
    drop(router);
    assert!(dashboard_health(&tx, &state).is_none());
    assert!(
        server_health(&tx, &state)
            .issues
            .iter()
            .any(|issue| issue.scope == "runtime")
    );
}

#[test]
fn repeated_dashboard_health_reads_do_not_mutate_ingress_counters() {
    use crate::stats::{CameraReport, IngressStats, video_report};

    let state = media_test_state();
    let mut ingress = IngressStats::new();
    let previous = ingress.snapshot();
    ingress.on_video_frame(true, 4_096);
    ingress.on_video_frame(false, 2_048);
    let current = ingress.snapshot();
    let rates = current.rates_since(&previous);
    let video = video_report(
        StreamKind::Main,
        &current,
        &rates,
        Some(&crate::cameras::VideoEncoding::H264),
        1920,
        1080,
        25.0,
    );
    state.health.publish_from(
        CameraReport {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            name: Some("Front".into()),
            brand: None,
            port: 554,
            streams: vec![video],
        },
        StreamKind::Main,
    );

    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let first = dashboard_health(&tx, &state).unwrap();
    assert_eq!(worker.join().unwrap(), 1);
    let (router, tx) = crate::runtime::Router::new().unwrap();
    let worker = spawn_router_query_worker(router);
    let second = dashboard_health(&tx, &state).unwrap();
    assert_eq!(worker.join().unwrap(), 1);

    let first_report = &first.cameras[0].streams[0].ingress.report;
    let second_report = &second.cameras[0].streams[0].ingress.report;
    assert_eq!(first_report.frames, Some(2));
    assert_eq!(first_report.bytes, Some(6_144));
    assert_eq!(second_report.frames, first_report.frames);
    assert_eq!(second_report.bytes, first_report.bytes);
}

#[test]
fn health_aggregates_ingress_counters_and_stream_quality_issues() {
    let camera = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.41".parse().unwrap(),
        name: Some("side-door".to_owned()),
        display_name: Some("Side Door".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::Off,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera_configs = HashMap::from([("cameras".to_owned(), vec![camera])]);
    let registry = HealthRegistry::new();
    registry.publish(crate::stats::CameraReport {
        ip: "192.0.2.41".parse().unwrap(),
        name: Some("side-door".to_owned()),
        brand: None,
        port: 554,
        streams: vec![crate::stats::StreamReport {
            kind: "video_main".to_owned(),
            session_duration_ms: 10_000,
            codec: Some("h264".to_owned()),
            resolution: Some("1920x1080".to_owned()),
            fps: 15.0,
            expected_fps: 15.0,
            kf_fps: 1.0,
            kbps: 512.0,
            max_frame_kb: 64.0,
            gap_min_ms: 40.0,
            gap_avg_ms: 66.0,
            gap_max_ms: 2_501.0,
            jitter_samples: 10,
            jitter_p50_ms: 60.0,
            jitter_p99_ms: 600.0,
            frames: Some(100),
            bytes: Some(1_000),
            keyframes: Some(5),
            reconnects: Some(2),
            drops: Some(3),
            errors: Some(4),
        }],
    });
    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_health_registry(registry);
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_worker = spawn_router_query_worker(router);

    let health = server_health(&router_tx, &state);

    assert_eq!(router_worker.join().unwrap(), 1);
    assert_eq!(health.totals.ingress_fps, 15.0);
    assert_eq!(health.totals.ingress_bitrate_bps, 512_000);
    assert_eq!(health.totals.frames, 100);
    assert_eq!(health.totals.keyframes, 5);
    assert_eq!(health.totals.reconnects, 2);
    assert_eq!(health.totals.drops, 3);
    assert_eq!(health.totals.errors, 4);
    assert!(
        health
            .issues
            .iter()
            .all(|issue| !issue.message.contains("frame-arrival jitter"))
    );
    assert!(
        health
            .issues
            .iter()
            .any(|issue| issue.message.contains("maximum frame gap is 2501 ms"))
    );
}

#[test]
fn video_stream_health_issues_identify_camera_even_with_blank_display_name() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let named_ip: IpAddr = "192.0.2.11".parse().unwrap();
    let blank_ip: IpAddr = "192.0.2.12".parse().unwrap();
    let named_camera = CameraConfig {
        events: Default::default(),
        ip: named_ip,
        name: Some("front-c200".to_owned()),
        display_name: Some("Front C200".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::Off,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let blank_camera = CameraConfig {
        ip: blank_ip,
        name: Some("   ".to_owned()),
        display_name: Some("".to_owned()),
        ..named_camera.clone()
    };
    assert_eq!(blank_camera.display_name(), None);
    let camera_configs = HashMap::from([("cameras".to_owned(), vec![named_camera, blank_camera])]);
    let registry = HealthRegistry::new();
    let make_report =
        |ip: IpAddr, name: Option<String>, gap_ms: f64, errors: u64| crate::stats::CameraReport {
            ip,
            name,
            brand: None,
            port: 554,
            streams: vec![crate::stats::StreamReport {
                kind: "video_sub".to_owned(),
                session_duration_ms: 10_000,
                codec: Some("h264".to_owned()),
                resolution: Some("640x360".to_owned()),
                fps: 15.0,
                expected_fps: 15.0,
                kf_fps: 0.5,
                kbps: 512.0,
                max_frame_kb: 32.0,
                gap_min_ms: 40.0,
                gap_avg_ms: 66.0,
                gap_max_ms: gap_ms,
                jitter_samples: 10,
                jitter_p50_ms: 60.0,
                jitter_p99_ms: 600.0,
                frames: Some(100),
                bytes: Some(1_000),
                keyframes: Some(5),
                reconnects: Some(0),
                drops: Some(0),
                errors: Some(errors),
            }],
        };
    registry.publish(make_report(
        named_ip,
        Some("front-c200".to_owned()),
        5842.0,
        0,
    ));
    registry.publish(make_report(
        named_ip,
        Some("front-c200".to_owned()),
        5842.0,
        1,
    ));
    registry.publish(make_report(blank_ip, None, 3100.0, 0));
    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_health_registry(registry);
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_worker = spawn_router_query_worker(router);

    let health = server_health(&router_tx, &state);
    assert_eq!(router_worker.join().unwrap(), 1);

    let named_gap = health
        .issues
        .iter()
        .find(|issue| issue.scope == named_ip.to_string() && issue.message.contains("5842 ms"))
        .expect("expected gap issue scoped to named camera id");
    assert!(named_gap.message.starts_with("Front C200: "));

    let blank_gap = health
        .issues
        .iter()
        .find(|issue| issue.scope == blank_ip.to_string() && issue.message.contains("3100 ms"))
        .expect("expected gap issue scoped to blank-name camera id");
    assert!(blank_gap.message.starts_with("192.0.2.12: "));
    assert!(
        health
            .issues
            .iter()
            .any(|issue| issue.scope == named_ip.to_string()
                && issue.message == "Front C200: video_sub recent drops 0, errors 1")
    );
}

#[test]
fn frame_rate_health_tolerates_night_shutter_halving_and_flags_severe_drops() {
    assert!(is_frame_rate_healthy(12.5, 25.0));
    assert!(is_frame_rate_healthy(10.0, 25.0));
    assert!(!is_frame_rate_healthy(9.9, 25.0));
    assert!(is_frame_rate_healthy(0.0, 0.0));
    assert!(is_frame_rate_healthy(0.0, f64::NAN));
    assert!(!is_frame_rate_healthy(f64::NAN, 25.0));
}

#[test]
fn connected_camera_without_frame_progress_is_starting_during_startup_grace() {
    let camera = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.40".parse().unwrap(),
        name: Some("front-door".to_owned()),
        display_name: Some("Front Door".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::Both,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera_configs = HashMap::from([("cameras".to_owned(), vec![camera])]);
    let registry = HealthRegistry::new();
    registry.publish(crate::stats::CameraReport {
        ip: "192.0.2.40".parse().unwrap(),
        name: Some("front-door".to_owned()),
        brand: None,
        port: 554,
        streams: vec![crate::stats::StreamReport {
            kind: "video_main".to_owned(),
            session_duration_ms: 10_000,
            codec: Some("h264".to_owned()),
            resolution: Some("1920x1080".to_owned()),
            fps: 0.0,
            expected_fps: 15.0,
            kf_fps: 0.0,
            kbps: 0.0,
            max_frame_kb: 0.0,
            gap_min_ms: 0.0,
            gap_avg_ms: 0.0,
            gap_max_ms: 0.0,
            jitter_samples: 0,
            jitter_p50_ms: 0.0,
            jitter_p99_ms: 0.0,
            frames: None,
            bytes: None,
            keyframes: None,
            reconnects: None,
            drops: None,
            errors: None,
        }],
    });
    let recording_health = RecordingHealthRegistry::default();
    recording_health.note_progress("front-door/main", Duration::from_secs(8 * 60));
    recording_health.note_progress("front-door/sub", Duration::from_secs(5 * 60));
    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_health_registry(registry)
    .with_recording_health(recording_health);
    let (mut router, router_tx) = crate::runtime::Router::new().unwrap();
    router_tx
        .send(RouterMessage::WorkerEvent(
            crate::runtime::WorkerEvent::StatusChanged(CameraStatus {
                id: crate::api::CameraId::new("front-door"),
                lifecycle: CameraLifecycle::Connected,
                expected_streams: vec!["main".to_owned(), "sub".to_owned()],
                connected_streams: vec!["main".to_owned()],
                last_error: None,
            }),
        ))
        .unwrap();
    assert_eq!(router.wait_and_drain(Some(Duration::ZERO)).unwrap(), 1);
    let router_worker = spawn_router_query_worker(router);

    let mut health = server_health(&router_tx, &state);
    assert_eq!(router_worker.join().unwrap(), 1);
    assert_eq!(health.cameras[0].state, CameraHealthState::Starting);
    assert_eq!(health.cameras[0].reason, CameraHealthReason::Starting);
    assert_eq!(health.totals.connected_cameras, 1);
    assert_eq!(health.totals.fresh_cameras, 0);
    assert_eq!(health.totals.decodable_cameras, 0);
    assert_eq!(health.totals.connected_video_streams, 1);
    assert_eq!(health.totals.fresh_video_streams, 0);
    assert_eq!(health.totals.decodable_video_streams, 0);
    assert_eq!(
        health.cameras[0].dimensions.session_duration_ms,
        Some(10_000)
    );
    assert_eq!(
        health.cameras[0].dimensions.recorded_main_duration_ms,
        480_000
    );
    assert_eq!(
        health.cameras[0].dimensions.recorded_sub_duration_ms,
        300_000
    );
    assert_eq!(
        health.cameras[0].dimensions.recorded_total_duration_ms,
        780_000
    );

    health
        .operational_events
        .push(crate::operational_events::OperationalEvent {
            id: "operational-1".to_owned(),
            key: crate::operational_events::OperationalEventKey {
                camera_id: "front-door".to_owned(),
                stream_id: Some("main".to_owned()),
                kind: crate::operational_events::OperationalEventKind::RecordingInterrupted,
            },
            evidence: crate::operational_events::OperationalEvidence {
                cause: "recording_not_progressing".to_owned(),
                explanation: "Requested recording writes are not progressing".to_owned(),
                affected_streams: vec!["main".to_owned()],
                recording_interrupted: true,
                source: "recording_writer".to_owned(),
            },
            severity: crate::operational_events::OperationalSeverity::Critical,
            revision: 2,
            start_time_ms: 1_000,
            end_time_ms: None,
            duration_ms: Some(60_000),
        });
    health.webrtc.multi_track_sessions = 1;
    health.webrtc.multi_tracks = 3;

    let mqtt = crate::event_forwarder::MqttStatus {
        enabled: true,
        state: crate::event_forwarder::MqttConnectionState::Connected,
        detail: "MQTT 5 broker is connected.".to_owned(),
        connected_at_ms: Some(1_786_800_000_000),
        last_received_at_ms: Some(1_786_800_001_000),
        last_delivered_at_ms: Some(1_786_800_002_000),
        pending_items: 2,
        pending_bytes: 2_048,
        oldest_unacknowledged_timestamp_ms: Some(1_786_800_001_000),
        retry_count: 3,
        duplicate_count: 4,
        outbox_limit_bytes: 67_108_864,
    };
    let metrics = crate::metrics::encode_health_metrics(
        &health,
        None,
        None,
        Some(crate::metrics::BackupMetricsSnapshot {
            operation_successes: 7,
            operation_failures: 2,
            retained_backups: 3,
            retained_archive_bytes: 14_595,
            active_restore: 1,
        }),
        Some(crate::metrics::NotificationMetricsSnapshot {
            configured_rules: 2,
            pending_deliveries: 3,
            candidates_accepted: 11,
            candidates_dropped: 1,
            notifications_created: 5,
            notifications_replaced: 2,
            notifications_suppressed: 4,
            delivery_attempts: 7,
            delivery_retries: 2,
            delivery_successes: 4,
            delivery_failures: 1,
        }),
        Some(&mqtt),
        None,
    )
    .unwrap();
    assert!(metrics.contains("state=\"starting\""));
    assert!(!metrics.contains("keeppeek_camera_online"));
    assert!(!metrics.contains("keeppeek_camera_degraded"));
    assert!(metrics.contains("dimension=\"frames_fresh\""));
    assert!(metrics.contains("keeppeek_operational_event_active"));
    assert!(metrics.contains("kind=\"recording_interrupted\""));
    assert!(metrics.contains("severity=\"critical\""));
    assert!(metrics.contains("keeppeek_mqtt_forwarder_connected 1"));
    assert!(metrics.contains("keeppeek_mqtt_forwarder_outbox_items 2"));
    assert!(metrics.contains("keeppeek_mqtt_forwarder_outbox_bytes 2048"));
    assert!(metrics.contains("keeppeek_mqtt_forwarder_retries_total 3"));
    assert!(metrics.contains("keeppeek_mqtt_forwarder_duplicates_total 4"));
    assert!(metrics.contains("keeppeek_backup_operations_successes_total 7"));
    assert!(metrics.contains("keeppeek_backup_operations_failures_total 2"));
    assert!(metrics.contains("keeppeek_backup_artifacts_retained 3"));
    assert!(metrics.contains("keeppeek_backup_artifacts_retained_bytes 14595"));
    assert!(metrics.contains("keeppeek_backup_restore_active 1"));
    assert!(metrics.contains("keeppeek_notification_rules_configured 2"));
    assert!(metrics.contains("keeppeek_notification_deliveries_pending 3"));
    assert!(metrics.contains("keeppeek_notification_candidates_accepted_total 11"));
    assert!(metrics.contains("keeppeek_notification_candidates_dropped_total 1"));
    assert!(metrics.contains("keeppeek_notifications_created_total 5"));
    assert!(metrics.contains("keeppeek_notifications_replaced_total 2"));
    assert!(metrics.contains("keeppeek_notifications_suppressed_total 4"));
    assert!(metrics.contains("keeppeek_notification_delivery_attempts_total 7"));
    assert!(metrics.contains("keeppeek_notification_delivery_retries_total 2"));
    assert!(metrics.contains("keeppeek_notification_delivery_successes_total 4"));
    assert!(metrics.contains("keeppeek_notification_delivery_failures_total 1"));
    assert!(metrics.contains("keeppeek_webrtc_multi_track_sessions 1"));
    assert!(metrics.contains("keeppeek_webrtc_multi_tracks 3"));
    let proto = health_snapshot::proto_health_snapshot(&state, health);
    assert_eq!(
        proto.health_contract_version,
        CAMERA_HEALTH_CONTRACT_VERSION
    );
    assert_eq!(proto.cameras[0].state, "starting");
    assert_eq!(proto.cameras[0].reason, "starting");
    let dimensions = proto.cameras[0].dimensions.as_ref().unwrap();
    assert_eq!(dimensions.session_duration_ms, Some(10_000));
    assert_eq!(dimensions.recorded_main_duration_ms, 480_000);
    assert_eq!(dimensions.recorded_sub_duration_ms, 300_000);
    assert_eq!(dimensions.recorded_total_duration_ms, 780_000);
    assert_eq!(proto.totals.unwrap().fresh_cameras, 0);
    assert_eq!(proto.operational_events.len(), 1);
    let operational = &proto.operational_events[0];
    assert_eq!(operational.event_id, "operational-1");
    assert_eq!(operational.revision, 2);
    assert_eq!(operational.event_type, "recording_interrupted");
    assert_eq!(
        operational.text.as_deref(),
        Some("Requested recording writes are not progressing")
    );
    assert!(matches!(
        operational
            .payload
            .as_ref()
            .and_then(|payload| payload.fields.get("cause"))
            .and_then(|value| value.kind.as_ref()),
        Some(prost_types::value::Kind::StringValue(cause))
            if cause == "recording_not_progressing"
    ));
}

fn media_request(
    kind: proto::MediaKind,
    transport: proto::DeliveryTransport,
    quality: proto::VideoQuality,
    variant_id: &str,
) -> proto::SubscribeMedia {
    proto::SubscribeMedia {
        live_audio_preview_offset_ms: None,
        subscription_id: "front-door-live".to_owned(),
        source_session_id: camera_source_session_id("127.0.0.1", 0),
        kind: kind as i32,
        requested_delivery_transport: transport as i32,
        video_quality: quality as i32,
        variant_id: variant_id.to_owned(),
    }
}

#[test]
fn signaling_resumes_only_one_server_confirmed_privacy_retirement() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let offer = gzip_json(&CreateRequest {
        offer: crate::api::SdpOffer {
            sdp_type: "offer".into(),
            sdp: crate::webrtc::test_api_offer().to_sdp_string(),
        },
        include_previews: false,
    });
    let create = |previous: Option<&str>| {
        let mut headers = vec![("Content-Encoding".into(), "gzip".into())];
        if let Some(id) = previous {
            headers.push((session_recovery::HEADER.into(), id.to_owned()));
        }
        handle_request(
            &Request::fake_http("POST", "/create", headers, offer.clone()),
            &router_tx,
            &state,
        )
    };
    let opened = create(None);
    assert_eq!(opened.status_code, 201);
    let body = response_data(opened);
    let initial: CreateResponse = serde_json::from_reader(GzDecoder::new(body.as_slice())).unwrap();
    let id = SessionId::from_u64(initial.session_id.parse().unwrap());
    assert_eq!(create(Some("00")).status_code, 400);
    assert_eq!(create(Some(&initial.session_id)).status_code, 409);
    let original = state.api_session_owners.lock().unwrap()[&id].clone();
    test_control_handler(state.clone()).session_privacy_retired(id);
    state.webrtc.close_api_session(id);
    let resumed = create(Some(&initial.session_id));
    assert_eq!(resumed.status_code, 201);
    assert!(resumed.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case(session_recovery::HEADER) && value.as_ref() == initial.session_id
    }));
    let body = response_data(resumed);
    let next: CreateResponse = serde_json::from_reader(GzDecoder::new(body.as_slice())).unwrap();
    let next_id = SessionId::from_u64(next.session_id.parse().unwrap());
    assert!(
        test_control_handler(state.clone())
            .initial_capabilities(next_id)
            .is_some()
    );
    let record = state.api_session_owners.lock().unwrap()[&next_id].clone();
    assert_eq!(
        record.absolute_expires_at_ms,
        original.absolute_expires_at_ms
    );
    assert_eq!(record.last_activity, original.last_activity);
    assert_eq!(create(Some(&initial.session_id)).status_code, 409);
    state.webrtc.close_api_session(next_id);
}

#[test]
fn canonical_create_and_delete_manage_one_api_session() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let offer = crate::webrtc::test_api_offer().to_sdp_string();
    let create_body = gzip_json(&CreateRequest {
        offer: crate::api::SdpOffer {
            sdp_type: "offer".to_owned(),
            sdp: offer,
        },
        include_previews: false,
    });
    let create = handle_request(
        &Request::fake_http(
            "POST",
            "/create",
            vec![
                ("Content-Type".to_owned(), "application/json".to_owned()),
                ("Content-Encoding".to_owned(), "gzip".to_owned()),
            ],
            create_body,
        ),
        &router_tx,
        &state,
    );

    assert_eq!(create.status_code, 201);
    assert!(
        create.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("Content-Encoding") && value == "gzip"
        })
    );
    let compressed = response_data(create);
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let response: CreateResponse = serde_json::from_reader(&mut decoder).unwrap();
    assert_eq!(response.answer.sdp_type, "answer");
    assert!(response.answer.sdp.contains("a=ice-lite"));

    let delete_body = serde_json::to_vec(&DeleteRequest {
        session_id: response.session_id,
    })
    .unwrap();
    let delete = handle_request(
        &Request::fake_http(
            "POST",
            "/delete",
            vec![("Content-Type".to_owned(), "application/json".to_owned())],
            delete_body.clone(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(delete.status_code, 204);

    let repeated = handle_request(
        &Request::fake_http(
            "POST",
            "/delete",
            vec![("Content-Type".to_owned(), "application/json".to_owned())],
            delete_body,
        ),
        &router_tx,
        &state,
    );
    assert_eq!(repeated.status_code, 204);
    state.webrtc.shutdown();
}

#[test]
fn create_ignores_an_unusable_ipv4_link_local_ice_candidate() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let mut offer = crate::webrtc::test_api_offer().to_sdp_string();
    offer.push_str("\r\na=candidate:1234 1 udp 2122260223 169.254.116.209 54321 typ host\r\n");
    let (filtered, removed) = filter_unusable_ipv4_ice_candidates(&offer);
    assert_eq!(removed, 1);
    assert!(!filtered.contains("169.254.116.209"));
    let create = handle_request(
        &Request::fake_http(
            "POST",
            "/create",
            vec![
                ("Content-Type".to_owned(), "application/json".to_owned()),
                ("Content-Encoding".to_owned(), "gzip".to_owned()),
            ],
            gzip_json(&CreateRequest {
                offer: crate::api::SdpOffer {
                    sdp_type: "offer".to_owned(),
                    sdp: offer,
                },
                include_previews: false,
            }),
        ),
        &router_tx,
        &state,
    );

    let status_code = create.status_code;
    if status_code != 201 {
        let body = String::from_utf8(response_data(create)).unwrap();
        panic!("create returned {status_code}: {body}");
    }
    state.webrtc.shutdown();
}

#[test]
fn delete_rejects_oversized_request_body() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let body = format!(r#"{{"session_id":"{}"}}"#, "1".repeat(16 * 1_024)).into_bytes();

    let response = handle_request(
        &Request::fake_http("POST", "/delete", Vec::new(), body),
        &router_tx,
        &state,
    );

    assert_eq!(response.status_code, 413);
}

#[test]
fn canonical_create_rejects_an_uncompressed_offer() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let response = handle_request(
        &Request::fake_http("POST", "/create", Vec::new(), b"{}".to_vec()),
        &router_tx,
        &state,
    );

    assert_eq!(response.status_code, 415);
    let status: Status = serde_json::from_slice(&response_data(response)).unwrap();
    assert_eq!(status.code, 415);
    assert!(status.message.contains("gzip"));
}

#[test]
fn remote_and_forwarded_requests_require_the_configured_bearer_key() {
    let state = secured_test_state();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let remote = SocketAddr::from(([203, 0, 113, 7], 42_000));

    let path = "/config/export";
    let missing = handle_request(
        &Request::fake_http_from(remote, "GET", path, Vec::new(), Vec::new()),
        &router_tx,
        &state,
    );
    assert_eq!(missing.status_code, 401);

    let wrong = handle_request(
        &Request::fake_http_from(
            remote,
            "GET",
            path,
            vec![(
                "Authorization".to_owned(),
                "Bearer 123e4567-e89b-12d3-a456-426614174000".to_owned(),
            )],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(wrong.status_code, 401);

    let authenticated = handle_request(
        &Request::fake_http_from(remote, "GET", path, vec![bearer_header()], Vec::new()),
        &router_tx,
        &state,
    );
    assert_eq!(authenticated.status_code, 503);

    let forwarded_local = handle_request(
        &Request::fake_http(
            "GET",
            "/config/export",
            vec![("X-Forwarded-For".to_owned(), "203.0.113.7".to_owned())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(forwarded_local.status_code, 401);

    for local_network in [
        SocketAddr::from(([192, 168, 1, 50], 42_000)),
        SocketAddr::from(([169, 254, 1, 50], 42_000)),
        SocketAddr::from(([0xfd00, 0, 0, 0, 0, 0, 0, 50], 42_000)),
        SocketAddr::from(([0xfe80, 0, 0, 0, 0, 0, 0, 50], 42_000)),
        SocketAddr::from(([0, 0, 0, 0, 0, 0xffff, 0xc0a8, 0x0132], 42_000)),
    ] {
        let response = handle_request(
            &Request::fake_http_from(
                local_network,
                "GET",
                "/config/export",
                Vec::new(),
                Vec::new(),
            ),
            &router_tx,
            &state,
        );
        assert_eq!(response.status_code, 503);
    }
}

#[test]
fn remote_transport_is_secure_and_credentials_are_never_read_from_queries() {
    let mut state = secured_test_state();
    state.require_secure_remote = true;
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let remote = SocketAddr::from(([203, 0, 113, 7], 42_000));

    let insecure = handle_request(
        &Request::fake_http_from(
            remote,
            "GET",
            "/config/export",
            vec![bearer_header()],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(insecure.status_code, 426);

    let secure = handle_request(
        &Request::fake_https_from(
            remote,
            "GET",
            "/config/export",
            vec![bearer_header()],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(secure.status_code, 503);

    for query in [
        "access_key=550e8400-e29b-41d4-a716-446655440000",
        "%61ccess_token=550e8400-e29b-41d4-a716-446655440000",
    ] {
        let response = handle_request(
            &Request::fake_http("GET", format!("/metrics?{query}"), Vec::new(), Vec::new()),
            &router_tx,
            &state,
        );
        assert_eq!(response.status_code, 400);
    }
    let credential_query_audit = state
        .access_manager
        .list_audit(10)
        .into_iter()
        .filter(|event| event.result == "credential_in_query")
        .collect::<Vec<_>>();
    assert_eq!(credential_query_audit.len(), 2);
    assert!(
        credential_query_audit
            .iter()
            .all(|event| event.target_id.as_deref() == Some("/metrics"))
    );
    assert!(credential_query_audit.iter().all(|event| {
        !event
            .target_id
            .as_deref()
            .is_some_and(|target| target.contains("550e8400"))
    }));
}

#[test]
fn remote_user_authenticates_but_cannot_run_administrator_operations() {
    let state = secured_test_state();
    let issued = state
        .access_manager
        .create_credential("Viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    let authorization = format!("Bearer {}", issued.access_key.canonical());
    let remote = SocketAddr::from(([203, 0, 113, 8], 42_000));
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let metrics = handle_request(
        &Request::fake_https_from(
            remote,
            "GET",
            "/metrics",
            vec![("Authorization".to_owned(), authorization.clone())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(metrics.status_code, 403);

    let authenticated = state
        .access_manager
        .authenticate(remote.ip(), &[&authorization], 2_000, Instant::now())
        .unwrap();
    let session_id = SessionId::from_u64(700);
    state.api_session_owners.lock().unwrap().insert(
        session_id,
        test_session_record(
            ApiPrincipal::credential(authenticated),
            remote.ip(),
            ClientClassificationReason::DirectRemote,
        ),
    );
    let handler = test_control_handler(state);
    let identity = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(server_command::Action::GetAccessSession(
                        proto::GetAccessSession {},
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        identity.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::AccessSessionResult(_))
        }))
    ));

    let denied = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::RuntimeConfigurationCommand(
                proto::RuntimeConfigurationCommand {
                    action: Some(runtime_configuration_command::Action::Get(
                        proto::GetRuntimeConfiguration {},
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        denied.response.result,
        Some(control_response::Result::Error(proto::Error { code, .. }))
            if code == proto::ErrorCode::Rejected as i32
    ));
    assert!(
        handler
            .state
            .access_manager
            .list_audit(10)
            .iter()
            .any(|event| {
                event.action == "command_denied"
                    && event.target_id.as_deref() == Some("runtime_configuration")
                    && event.result == "insufficient_role"
            })
    );
}

#[test]
fn central_access_policy_covers_each_control_family() {
    let user_commands = [
        control_request::Command::SubscribeMedia(proto::SubscribeMedia::default()),
        control_request::Command::SubscribeEvents(proto::SubscribeEvents::default()),
        control_request::Command::Unsubscribe(proto::Unsubscribe::default()),
        control_request::Command::StoredMediaCommand(proto::StoredMediaCommand::default()),
        control_request::Command::StateStoreCommand(proto::StateStoreCommand::default()),
        control_request::Command::PeekLayoutCommand(proto::PeekLayoutCommand::default()),
        control_request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(camera_control_command::Action::GetMotionDetection(
                proto::GetMotionDetection::default(),
            )),
        }),
        control_request::Command::EventSearchCommand(proto::EventSearchCommand {
            action: Some(event_search_command::Action::Query(
                proto::QueryEvents::default(),
            )),
        }),
        control_request::Command::NotificationRuleCommand(proto::NotificationRuleCommand {
            action: Some(notification_rule_command::Action::GetInbox(
                proto::GetNotificationInbox::default(),
            )),
        }),
        control_request::Command::ServerCommand(proto::ServerCommand {
            action: Some(server_command::Action::GetAccessSession(
                proto::GetAccessSession {},
            )),
        }),
    ];
    assert!(
        user_commands
            .iter()
            .all(|command| { required_access_role(Some(command)) == AccessRole::User })
    );

    let administrator_commands = [
        control_request::Command::CameraConfigurationCommand(
            proto::CameraConfigurationCommand::default(),
        ),
        control_request::Command::RuntimeConfigurationCommand(
            proto::RuntimeConfigurationCommand::default(),
        ),
        control_request::Command::CameraAccessCommand(proto::CameraAccessCommand::default()),
        control_request::Command::MqttIntegrationCommand(proto::MqttIntegrationCommand::default()),
        control_request::Command::ReportWorkerMetrics(proto::ReportWorkerMetrics::default()),
        control_request::Command::LoggingCommand(proto::LoggingCommand::default()),
        control_request::Command::ServerCommand(proto::ServerCommand::default()),
        control_request::Command::HealthCommand(proto::HealthCommand::default()),
        control_request::Command::ExportCommand(proto::ExportCommand::default()),
        control_request::Command::PublishEvent(proto::PublishEvent::default()),
        control_request::Command::EventPublicationCommand(proto::EventPublicationCommand::default()),
        control_request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(camera_control_command::Action::SetMotionDetection(
                proto::SetMotionDetection::default(),
            )),
        }),
        control_request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(camera_control_command::Action::PlayQuickReply(
                proto::PlayQuickReply::default(),
            )),
        }),
        control_request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(camera_control_command::Action::PlayChime(
                proto::PlayChime::default(),
            )),
        }),
        control_request::Command::EventSearchCommand(proto::EventSearchCommand {
            action: Some(event_search_command::Action::ReplaceTerms(
                proto::ReplaceEventSearchTerms::default(),
            )),
        }),
        control_request::Command::NotificationRuleCommand(proto::NotificationRuleCommand {
            action: Some(notification_rule_command::Action::SaveDraft(
                proto::SaveNotificationRuleDraft::default(),
            )),
        }),
    ];
    assert!(
        administrator_commands
            .iter()
            .all(|command| { required_access_role(Some(command)) == AccessRole::Administrator })
    );
}

#[test]
fn event_publication_data_requires_an_administrator_session() {
    let state = ServerState::empty();
    let mut session = local_test_session();
    session.principal.role = AccessRole::User;
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(SessionId::from_u64(7), session);
    let handler = test_control_handler(state);

    let error = handler
        .handle_data_for_session(
            SessionId::from_u64(7),
            proto::DataChannelKind::ReliableData,
            proto::Message::default(),
        )
        .unwrap_err();

    assert_eq!(error.code, proto::ErrorCode::Rejected);
    assert_eq!(
        error.message,
        "Administrator role is required for this operation"
    );
}

#[test]
fn canonical_preflight_requires_an_exact_configured_origin() {
    let state = secured_test_state();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let allowed = handle_request(
        &Request::fake_http_from(
            SocketAddr::from(([203, 0, 113, 7], 42_000)),
            "OPTIONS",
            "/create",
            vec![("Origin".to_owned(), "https://home.example.net".to_owned())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );

    assert_eq!(allowed.status_code, 204);
    assert!(allowed.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Access-Control-Allow-Origin")
            && value == "https://home.example.net"
    }));
    assert!(allowed.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Access-Control-Allow-Methods") && value == "POST, OPTIONS"
    }));
    assert!(allowed.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Access-Control-Allow-Headers")
            && value
                == "Authorization, Content-Type, Content-Encoding, Prefer, X-KeepPeek-Previous-Session, X-KeepPeek-Protocol-Version, X-KeepPeek-Card-Version"
    }));

    let unauthenticated = handle_request(
        &Request::fake_http_from(
            SocketAddr::from(([203, 0, 113, 7], 42_000)),
            "POST",
            "/create",
            vec![("Origin".to_owned(), "https://home.example.net".to_owned())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(unauthenticated.status_code, 401);
    assert!(unauthenticated.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Access-Control-Allow-Origin")
            && value == "https://home.example.net"
    }));

    let rejected = handle_request(
        &Request::fake_http(
            "OPTIONS",
            "/delete",
            vec![(
                "Origin".to_owned(),
                "https://unexpected.example.net".to_owned(),
            )],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(rejected.status_code, 403);
}

#[test]
fn only_the_session_creator_identity_can_delete_it() {
    let state = secured_test_state();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let remote = SocketAddr::from(([203, 0, 113, 7], 42_000));
    let create = handle_request(
        &Request::fake_http_from(
            remote,
            "POST",
            "/create",
            vec![
                bearer_header(),
                ("Content-Type".to_owned(), "application/json".to_owned()),
                ("Content-Encoding".to_owned(), "gzip".to_owned()),
            ],
            gzip_json(&CreateRequest {
                offer: crate::api::SdpOffer {
                    sdp_type: "offer".to_owned(),
                    sdp: crate::webrtc::test_api_offer().to_sdp_string(),
                },
                include_previews: false,
            }),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(create.status_code, 201);
    let compressed = response_data(create);
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let response: CreateResponse = serde_json::from_reader(&mut decoder).unwrap();
    let delete_body = serde_json::to_vec(&DeleteRequest {
        session_id: response.session_id,
    })
    .unwrap();

    let local_delete = handle_request(
        &Request::fake_http("POST", "/delete", Vec::new(), delete_body.clone()),
        &router_tx,
        &state,
    );
    assert_eq!(local_delete.status_code, 404);

    let creator_delete = handle_request(
        &Request::fake_http_from(
            remote,
            "POST",
            "/delete",
            vec![bearer_header()],
            delete_body,
        ),
        &router_tx,
        &state,
    );
    assert_eq!(creator_delete.status_code, 204);
    state.webrtc.shutdown();
}

#[test]
fn concurrent_session_revokers_wait_for_admitted_work_and_cleanup() {
    let state = ServerState::empty();
    let id = SessionId::from_u64(805);
    let session = local_test_session();
    let lifecycle = session.lifecycle.clone();
    state.api_session_owners.lock().unwrap().insert(id, session);
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let (closed_tx, closed_rx) = std::sync::mpsc::sync_channel(2);
    std::thread::scope(|scope| {
        let state_ref = &state;
        let registration = scope.spawn(move || {
            session_lifecycle::admit(state_ref, id, move || {
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                state_ref
                    .state_store_watches
                    .register(id, "service/test/".into(), String::new(), "watch".into())
                    .unwrap();
                Ok(())
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let state_ref = &state;
        let first_closed = closed_tx.clone();
        scope.spawn(move || {
            close_api_session(state_ref, id);
            first_closed.send(()).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lifecycle.closed.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(lifecycle.closed.load(Ordering::Acquire));
        assert!(state.api_session_owners.lock().unwrap().contains_key(&id));
        assert!(camera_access::for_session(&state, id).is_err());
        scope.spawn(move || {
            expire_api_sessions(state_ref);
            closed_tx.send(()).unwrap();
        });
        assert!(closed_rx.try_recv().is_err());
        release_tx.send(()).unwrap();
        registration.join().unwrap().unwrap();
        for _ in 0..2 {
            closed_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    });
    assert!(!state.state_store_watches.owns_watch(id, "watch"));
    assert!(!state.api_session_owners.lock().unwrap().contains_key(&id));
    assert!(register_event_search_task(&state, id, "late").is_err());
}

#[test]
fn revoked_session_cannot_register_late_event_search_work() {
    let state = ServerState::empty();
    let session_id = SessionId::from_u64(804);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let task = register_event_search_task(&state, session_id, "before").unwrap();
    close_api_session(&state, session_id);
    assert!(task.load(Ordering::Acquire));
    let error = register_event_search_task(&state, session_id, "after").unwrap_err();
    assert_eq!(error._http_status, 401);
    assert!(
        !state
            .event_search_tasks
            .lock()
            .unwrap()
            .contains_key(&(session_id, "after".into()))
    );
}

#[test]
fn session_reaper_closes_idle_and_absolute_expiry_but_keeps_active_sessions() {
    let mut state = ServerState::empty();
    state.api_session_policy.idle_timeout = Duration::from_secs(1);
    let idle_id = SessionId::from_u64(801);
    let absolute_id = SessionId::from_u64(802);
    let active_id = SessionId::from_u64(803);
    let mut idle = local_test_session();
    idle.last_activity = Instant::now() - Duration::from_secs(2);
    let mut absolute = local_test_session();
    absolute.absolute_expires_at_ms = i64::try_from(unix_time_ms())
        .unwrap_or(i64::MAX)
        .saturating_sub(1);
    state.api_session_owners.lock().unwrap().extend([
        (idle_id, idle),
        (absolute_id, absolute),
        (active_id, local_test_session()),
    ]);
    for session_id in [idle_id, absolute_id, active_id] {
        state
            .state_store_watches
            .register(
                session_id,
                "service/test/".into(),
                String::new(),
                "watch".into(),
            )
            .unwrap();
    }

    expire_api_sessions(&state);

    assert!(!state.state_store_watches.owns_watch(idle_id, "watch"));
    assert!(!state.state_store_watches.owns_watch(absolute_id, "watch"));
    assert!(state.state_store_watches.owns_watch(active_id, "watch"));
    let sessions = state.api_session_owners.lock().unwrap();
    assert!(!sessions.contains_key(&idle_id));
    assert!(!sessions.contains_key(&absolute_id));
    assert!(sessions.contains_key(&active_id));
    drop(sessions);
    let audit = state.access_manager.list_audit(10);
    assert!(
        audit
            .iter()
            .any(|event| { event.action == "session_expiry" && event.result == "idle_expiry" })
    );
    assert!(
        audit
            .iter()
            .any(|event| { event.action == "session_expiry" && event.result == "absolute_expiry" })
    );
}

#[test]
fn data_channel_motion_control_preserves_request_id_and_fails_closed() {
    let handler = test_control_handler(ServerState::empty());
    let response = handler
        .handle(proto::Request {
            request_id: 73,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::SetMotionDetection(
                        proto::SetMotionDetection {
                            source_id: "missing-camera".to_owned(),
                            enabled: false,
                            detection_type: None,
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 73);
    let Some(control_response::Result::Error(error)) = response.result else {
        panic!("unknown camera motion control must return an error");
    };
    assert_eq!(error.code, proto::ErrorCode::NotFound as i32);
    assert_eq!(error.message, "camera not found");
}

#[test]
fn data_channel_motion_status_preserves_unavailable_camera_evidence() {
    let handler = test_control_handler(media_test_state());
    let response = handler
        .handle(proto::Request {
            request_id: 74,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::GetMotionDetection(
                        proto::GetMotionDetection {
                            source_id: "127.0.0.1".to_owned(),
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 74);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("motion status must succeed for a configured camera");
    };
    let Some(control_ok::Result::MotionDetectionResult(result)) = ok.result else {
        panic!("motion status must return motion evidence");
    };
    assert!(!result.supported);
    assert!(!result.controllable);
    assert_eq!(result.enabled, None);
    assert_eq!(result.error, None);
}

#[test]
fn data_channel_ptz_is_session_owned_and_stops_on_disconnect() {
    let commands = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let captured = commands.clone();
    let server = rouille::Server::new("127.0.0.1:0", move |request| {
        let command = request.get_param("cmd").unwrap_or_default();
        let payload = request.data().map_or(serde_json::Value::Null, |mut body| {
            let mut text = String::new();
            body.read_to_string(&mut text).unwrap();
            serde_json::from_str(&text).unwrap()
        });
        let value = match command.as_str() {
            "Login" => serde_json::json!({ "Token": { "name": "ptz-test-token" } }),
            "PtzCtrl" => {
                captured
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(payload[0]["param"].clone());
                serde_json::json!({})
            }
            "GetPtzPreset" => serde_json::json!({
                "PtzPreset": [{ "id": 7, "enable": 1, "name": "Gate" }]
            }),
            _ => serde_json::json!({}),
        };
        Response::json(&serde_json::json!([{
            "cmd": command,
            "code": 0,
            "value": value
        }]))
    })
    .unwrap();
    let address = server.server_addr();
    let (worker, stop) = server.stoppable();

    let state = media_test_state();
    {
        let mut cameras = state
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cameras[0].info.capabilities.ptz = true;
        cameras[0].info.is_reolink = true;
        cameras[0].control = Some(CameraControl {
            ip: address.ip(),
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            http_port: Some(address.port()),
        });
    }
    state.api_session_owners.lock().unwrap().extend([
        (SessionId::from_u64(41), local_test_session()),
        (SessionId::from_u64(42), local_test_session()),
    ]);
    let handler = test_control_handler(state.clone());
    let capabilities = handler
        .initial_capabilities(SessionId::from_u64(41))
        .unwrap();
    let ptz = capabilities.cameras[0].ptz.as_ref().unwrap();
    assert!(ptz.supported);
    assert!(ptz.continuous);
    assert!(ptz.presets);
    assert!(ptz.zoom);
    assert!(!ptz.relative);

    let owner = SessionId::from_u64(41);
    let moving = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 111,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::Ptz(proto::PtzCommand {
                        source_id: "127.0.0.1".to_owned(),
                        action: Some(proto::ptz_command::Action::Continuous(
                            proto::PtzContinuous {
                                pan: 0.5,
                                tilt: 0.0,
                                zoom: 0.0,
                            },
                        )),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        moving.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::PtzResult(_))
        }))
    ));
    assert_eq!(
        state
            .ptz_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("127.0.0.1")
            .map(|owner| owner.session_id),
        Some(owner)
    );
    let first = commands
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)[0]
        .clone();
    assert_eq!(first["op"], "Right");
    assert_eq!(first["speed"], 32);

    let rejected = handler.handle_for_session(
        SessionId::from_u64(42),
        proto::Request {
            request_id: 113,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::Ptz(proto::PtzCommand {
                        source_id: "127.0.0.1".to_owned(),
                        action: Some(proto::ptz_command::Action::Continuous(
                            proto::PtzContinuous {
                                pan: -1.0,
                                tilt: 0.0,
                                zoom: 0.0,
                            },
                        )),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = rejected.response.result else {
        panic!("second PTZ owner must be rejected");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);

    let presets = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 115,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::Ptz(proto::PtzCommand {
                        source_id: "127.0.0.1".to_owned(),
                        action: Some(proto::ptz_command::Action::ListPresets(
                            proto::PtzPresetList {},
                        )),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = presets.response.result else {
        panic!("PTZ preset list must succeed");
    };
    let Some(control_ok::Result::PtzResult(result)) = ok.result else {
        panic!("PTZ preset list must return a PTZ result");
    };
    assert_eq!(result.presets[0].preset_id, 7);
    assert_eq!(result.presets[0].name, "Gate");

    handler.session_closed(owner);
    assert!(
        state
            .ptz_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    let captured_commands = commands
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(captured_commands.last().unwrap()["op"], "Stop");
    drop(captured_commands);

    let goto = handler.handle_for_session(
        SessionId::from_u64(42),
        proto::Request {
            request_id: 117,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::Ptz(proto::PtzCommand {
                        source_id: "127.0.0.1".to_owned(),
                        action: Some(proto::ptz_command::Action::GotoPreset(
                            proto::PtzPresetGoto { preset_id: 7 },
                        )),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        goto.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::PtzResult(_))
        }))
    ));
    let captured_commands = commands
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(captured_commands.last().unwrap()["op"], "ToPos");
    assert_eq!(captured_commands.last().unwrap()["id"], 7);
    drop(captured_commands);

    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn play_camera_audio_asset_rejects_active_talkback_and_succeeds_after_stop() {
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = Arc::clone(&commands);
    let server = rouille::Server::new("127.0.0.1:0", move |request| {
        let command = request.get_param("cmd").unwrap_or_default();
        if command != "Login" {
            captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(command.clone());
        }
        let value = match command.as_str() {
            "Login" => serde_json::json!({ "Token": { "name": "audio-test-token" } }),
            _ => serde_json::json!({}),
        };
        Response::json(&serde_json::json!([{ "cmd": command, "code": 0, "value": value }]))
    })
    .unwrap();
    let address = server.server_addr();
    let (worker, stop) = server.stoppable();

    let state = media_test_state();
    {
        let mut cameras = state
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cameras[0].info.is_reolink = true;
        cameras[0].info.capabilities.two_way_audio = true;
        cameras[0].reolink_talk_permitted = true;
        cameras[0].reolink_profile_verified = true;
        cameras[0].info.capabilities.quick_replies = vec![crate::cameras::CameraAudioAsset {
            asset_id: "1".to_owned(),
            display_name: "Hello".to_owned(),
        }];
        cameras[0].info.capabilities.chimes = vec![crate::cameras::CameraAudioAsset {
            asset_id: "2".to_owned(),
            display_name: "Hallway".to_owned(),
        }];
        cameras[0].control = Some(CameraControl {
            ip: address.ip(),
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            http_port: Some(address.port()),
        });
    }
    let owner = SessionId::from_u64(51);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(owner, local_test_session());
    let handler = test_control_handler(state);

    let unknown = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 201,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::PlayQuickReply(
                        proto::PlayQuickReply {
                            source_id: "127.0.0.1".to_owned(),
                            asset_id: "99".to_owned(),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        unknown.response.result,
        Some(control_response::Result::Error(ref error))
            if error.code == proto::ErrorCode::NotFound as i32
    ));

    let start = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 202,
            command: Some(control_request::Command::TalkbackCommand(
                proto::TalkbackCommand {
                    action: Some(proto::talkback_command::Action::Start(
                        proto::StartTalkback {
                            target: Some(proto::TalkbackTarget {
                                selection: Some(proto::talkback_target::Selection::SourceId(
                                    "127.0.0.1".to_owned(),
                                )),
                            }),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        start.response.result,
        Some(control_response::Result::Ok(_))
    ));

    for (request_id, action) in [
        (
            203,
            camera_control_command::Action::PlayQuickReply(proto::PlayQuickReply {
                source_id: "127.0.0.1".to_owned(),
                asset_id: "1".to_owned(),
            }),
        ),
        (
            204,
            camera_control_command::Action::PlayChime(proto::PlayChime {
                source_id: "127.0.0.1".to_owned(),
                asset_id: "2".to_owned(),
            }),
        ),
    ] {
        let blocked = handler.handle_for_session(
            owner,
            proto::Request {
                request_id,
                command: Some(control_request::Command::CameraControlCommand(
                    proto::CameraControlCommand {
                        action: Some(action),
                    },
                )),
            },
        );
        assert!(matches!(
            blocked.response.result,
            Some(control_response::Result::Error(ref error))
                if error.code == proto::ErrorCode::Rejected as i32
        ));
    }
    assert!(commands.lock().unwrap().is_empty());

    let stop_talk = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 205,
            command: Some(control_request::Command::TalkbackCommand(
                proto::TalkbackCommand {
                    action: Some(proto::talkback_command::Action::Stop(
                        proto::StopTalkback {},
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        stop_talk.response.result,
        Some(control_response::Result::Ok(_))
    ));

    for (request_id, action) in [
        (
            206,
            camera_control_command::Action::PlayQuickReply(proto::PlayQuickReply {
                source_id: "127.0.0.1".to_owned(),
                asset_id: "1".to_owned(),
            }),
        ),
        (
            207,
            camera_control_command::Action::PlayChime(proto::PlayChime {
                source_id: "127.0.0.1".to_owned(),
                asset_id: "2".to_owned(),
            }),
        ),
    ] {
        let ok = handler.handle_for_session(
            owner,
            proto::Request {
                request_id,
                command: Some(control_request::Command::CameraControlCommand(
                    proto::CameraControlCommand {
                        action: Some(action),
                    },
                )),
            },
        );
        assert!(matches!(
            ok.response.result,
            Some(control_response::Result::Ok(_))
        ));
    }

    stop.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(
        commands.lock().unwrap().as_slice(),
        &["QuickReplyPlay", "Logout", "DingDongOpt", "Logout"]
    );
}

#[test]
fn admin_force_stop_evicts_active_talkback_and_doorbell_settings_round_trip() {
    use crate::api::proto::{
        DoorbellAutoReply, GetChimeSettings, GetDoorbellSettings, HardwiredChimeType,
        SetChimeSettings, SetDoorbellSettings, TalkbackCommand, TalkbackTarget,
        camera_control_command::Action, talkback_command, talkback_target,
    };
    use std::io::Read as _;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct DoorbellMock {
        auto_enable: u8,
        auto_file: u64,
        auto_timeout: u64,
        talk_vol: u64,
        visitor_vol: u64,
        speaker_vol: u64,
        button_sound: u64,
        led_on: bool,
        chime_vol: u64,
        chime_led: u64,
        chime_silent: u64,
        hardwired: String,
    }
    let mock = Arc::new(Mutex::new(DoorbellMock {
        auto_enable: 0,
        auto_file: 1,
        auto_timeout: 10,
        talk_vol: 70,
        visitor_vol: 80,
        speaker_vol: 75,
        button_sound: 1,
        led_on: true,
        chime_vol: 3,
        chime_led: 1,
        chime_silent: 0,
        hardwired: "none".to_owned(),
    }));
    let mock_clone = Arc::clone(&mock);
    let server = rouille::Server::new("127.0.0.1:0", move |request| {
        let cmd = request.get_param("cmd").unwrap_or_default();
        let mut body = String::new();
        if let Some(mut reader) = request.data() {
            let _ = reader.read_to_string(&mut body);
        }
        let json_body: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let param = &json_body[0]["param"];
        let mut db = mock_clone.lock().unwrap();
        let value = match cmd.as_str() {
            "Login" => serde_json::json!({ "Token": { "name": "tok" } }),
            "GetAutoReply" => serde_json::json!({ "AutoReply": { "enable": db.auto_enable, "fileId": db.auto_file, "timeout": db.auto_timeout } }),
            "SetAutoReply" => {
                let ar = &param["AutoReply"];
                db.auto_enable = ar["enable"].as_u64().unwrap_or(0) as u8;
                db.auto_file = ar["fileId"].as_u64().unwrap_or(1);
                db.auto_timeout = ar["timeout"].as_u64().unwrap_or(10);
                serde_json::json!({})
            }
            "GetAudioCfg" => serde_json::json!({ "AudioCfg": { "talkAndReplyVolume": db.talk_vol, "visitorVolume": db.visitor_vol, "volume": db.speaker_vol, "visitorLoudspeaker": db.button_sound } }),
            "SetAudioCfg" => {
                let ac = &param["AudioCfg"];
                if let Some(v) = ac.get("talkAndReplyVolume").and_then(|v| v.as_u64()) { db.talk_vol = v; }
                if let Some(v) = ac.get("visitorVolume").and_then(|v| v.as_u64()) { db.visitor_vol = v; }
                if let Some(v) = ac.get("volume").and_then(|v| v.as_u64()) { db.speaker_vol = v; }
                if let Some(v) = ac.get("visitorLoudspeaker").and_then(|v| v.as_u64()) { db.button_sound = v; }
                serde_json::json!({})
            }
            "GetPowerLed" => serde_json::json!({ "PowerLed": { "state": if db.led_on { "On" } else { "Off" } } }),
            "SetPowerLed" => {
                db.led_on = param["PowerLed"]["state"].as_str() == Some("On");
                serde_json::json!({})
            }
            "GetDingDongList" => serde_json::json!({ "DingDongList": { "dingDong": [{ "id": "fake-chime-1", "name": "Fake Chime" }] } }),
            "DingDongOpt" if param["option"].as_u64() == Some(1) => serde_json::json!({ "DingDongOpt": { "name": "Fake Chime", "volLevel": db.chime_vol, "ledState": db.chime_led } }),
            "DingDongOpt" if param["option"].as_u64() == Some(2) => {
                if let Some(v) = param.get("volLevel").and_then(|v| v.as_u64()) { db.chime_vol = v; }
                if let Some(v) = param.get("ledState").and_then(|v| v.as_u64()) { db.chime_led = v; }
                serde_json::json!({})
            }
            "GetDingDongSilent" => serde_json::json!({ "DingDongSilent": { "time": db.chime_silent } }),
            "SetDingDongSilent" => {
                db.chime_silent = param["time"].as_u64().unwrap_or(0);
                serde_json::json!({})
            }
            "GetDingDongCfg" => serde_json::json!({ "DingDongCfg": { "typeList": [] } }),
            "GetDingDongCtrl" => serde_json::json!({ "DingDongCtrl": { "type": db.hardwired } }),
            "SetDingDongCtrl" => {
                db.hardwired = param["DingDongCtrl"]["type"].as_str().unwrap_or("none").to_owned();
                serde_json::json!({})
            }
            _ => serde_json::json!({}),
        };
        Response::json(&serde_json::json!([{ "cmd": cmd, "code": 0, "value": value }]))
    })
    .unwrap();
    let address = server.server_addr();
    let (worker, stop) = server.stoppable();

    let state = ServerState::empty();
    let owner = SessionId::from_u64(31);
    let admin = SessionId::from_u64(32);
    let viewer = SessionId::from_u64(33);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(owner, local_test_session());
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(admin, local_test_session());
    let issued = state
        .access_manager
        .create_credential("Viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess::unrestricted(),
        )
        .unwrap();
    bind_credential_test_session(&state, viewer, issued.access_key);

    let mut config = media_test_state()
        .camera("127.0.0.1")
        .unwrap()
        .configuration;
    config.backend = CameraBackend::ReoProto;
    config.transport = CameraTransport::Tcp;
    config.http_port = Some(address.port());
    let mut entry = camera_entry(&config, None);
    entry.reolink_talk_permitted = true;
    entry.reolink_profile_verified = true;
    entry.reolink_talk_duplex = crate::cameras::TalkbackDuplexMode::HalfDuplex;
    state.upsert_camera(entry);
    let handler = test_control_handler(state.clone());

    let start = handler.handle_for_session(
        owner,
        proto::Request {
            request_id: 301,
            command: Some(control_request::Command::TalkbackCommand(TalkbackCommand {
                action: Some(talkback_command::Action::Start(proto::StartTalkback {
                    target: Some(TalkbackTarget {
                        selection: Some(talkback_target::Selection::SourceId(
                            "127.0.0.1".to_owned(),
                        )),
                    }),
                })),
            })),
        },
    );
    assert!(matches!(
        start.response.result,
        Some(control_response::Result::Ok(_))
    ));
    assert!(state.webrtc.live().talkback_is_armed("127.0.0.1"));

    // Non-admin user cannot call force_stop or SetDoorbellSettings.
    let denied_force = handler.handle_for_session(
        viewer,
        proto::Request {
            request_id: 302,
            command: Some(control_request::Command::TalkbackCommand(TalkbackCommand {
                action: Some(talkback_command::Action::ForceStop(
                    proto::ForceStopTalkback {},
                )),
            })),
        },
    );
    assert!(matches!(
        denied_force.response.result,
        Some(control_response::Result::Error(_))
    ));
    assert!(state.webrtc.live().talkback_is_armed("127.0.0.1"));

    // Admin force-stop clears the active owner cleanly.
    let forced = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 303,
            command: Some(control_request::Command::TalkbackCommand(TalkbackCommand {
                action: Some(talkback_command::Action::ForceStop(
                    proto::ForceStopTalkback {},
                )),
            })),
        },
    );
    assert!(matches!(
        forced.response.result,
        Some(control_response::Result::Ok(_))
    ));
    assert!(!state.webrtc.live().talkback_is_armed("127.0.0.1"));

    // Non-admin viewer can read doorbell/chime settings, but cannot mutate them.
    let get_db = handler.handle_for_session(
        viewer,
        proto::Request {
            request_id: 304,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::GetDoorbellSettings(GetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        get_db.response.result,
        Some(control_response::Result::Ok(_))
    ));

    let denied_set = handler.handle_for_session(
        viewer,
        proto::Request {
            request_id: 305,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::SetDoorbellSettings(SetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                        visitor_volume: Some(50),
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        denied_set.response.result,
        Some(control_response::Result::Error(_))
    ));

    // Admin updates doorbell & chime settings and gets updated readback.
    let set_db = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 306,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::SetDoorbellSettings(SetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                        auto_reply: Some(DoorbellAutoReply {
                            enabled: true,
                            file_id: "1".to_owned(),
                            timeout_secs: 20,
                        }),
                        talk_and_reply_volume: Some(65),
                        visitor_volume: Some(90),
                        speaker_volume: Some(85),
                        button_sound_enabled: Some(false),
                        indicator_led_enabled: Some(false),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok_db)) = set_db.response.result else {
        panic!(
            "expected Ok DoorbellSettingsResult, got {:?}",
            set_db.response.result
        );
    };
    let Some(control_ok::Result::DoorbellSettingsResult(db)) = ok_db.result else {
        panic!("missing DoorbellSettingsResult");
    };
    assert_eq!(db.talk_and_reply_volume, Some(65));
    assert_eq!(db.visitor_volume, Some(90));
    assert_eq!(db.speaker_volume, Some(85));
    assert_eq!(db.button_sound_enabled, Some(false));
    assert_eq!(db.indicator_led_enabled, Some(false));

    // Out-of-range volume fails with InvalidRequest before mutating camera.
    let bad_vol = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 307,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::SetDoorbellSettings(SetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                        visitor_volume: Some(101),
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        bad_vol.response.result,
        Some(control_response::Result::Error(ref e))
            if e.code == proto::ErrorCode::InvalidRequest as i32
    ));

    let set_chime = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 308,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::SetChimeSettings(SetChimeSettings {
                        source_id: "127.0.0.1".to_owned(),
                        chime_id: Some("fake-chime-1".to_owned()),
                        volume: Some(2),
                        led_enabled: Some(false),
                        silent_secs: Some(300),
                        event_rules: Vec::new(),
                        hardwired_chime_type: Some(HardwiredChimeType::Mechanical as i32),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok_chime)) = set_chime.response.result else {
        panic!("expected Ok ChimeSettingsResult");
    };
    let Some(control_ok::Result::ChimeSettingsResult(chime)) = ok_chime.result else {
        panic!("missing ChimeSettingsResult");
    };
    assert_eq!(chime.volume, Some(2));
    assert_eq!(chime.led_enabled, Some(false));
    assert_eq!(chime.silent_secs, Some(300));
    assert_eq!(
        chime.hardwired_chime_type,
        HardwiredChimeType::Mechanical as i32
    );

    let get_chime = handler.handle_for_session(
        viewer,
        proto::Request {
            request_id: 309,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::GetChimeSettings(GetChimeSettings {
                        source_id: "127.0.0.1".to_owned(),
                        chime_id: Some("fake-chime-1".to_owned()),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        get_chime.response.result,
        Some(control_response::Result::Ok(_))
    ));

    // Sleeping / BCUDP cameras reject doorbell & chime control with 501 before login.
    let mut bcudp_config = config;
    bcudp_config.ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 2));
    bcudp_config.transport = CameraTransport::Udp;
    state.upsert_camera(camera_entry(&bcudp_config, None));
    let bcudp_get = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 310,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::GetDoorbellSettings(GetDoorbellSettings {
                        source_id: "127.0.0.2".to_owned(),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        bcudp_get.response.result,
        Some(control_response::Result::Error(ref e))
            if e.code == proto::ErrorCode::UnsupportedRequest as i32
    ));

    // Invalid IDs fail validation with InvalidRequest (400) before login.
    let bad_file_id = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 311,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::SetDoorbellSettings(SetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                        auto_reply: Some(DoorbellAutoReply {
                            enabled: true,
                            file_id: "   ".to_owned(),
                            timeout_secs: 15,
                        }),
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        bad_file_id.response.result,
        Some(control_response::Result::Error(ref e))
            if e.code == proto::ErrorCode::InvalidRequest as i32
    ));
    let bad_chime_id = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 312,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::GetChimeSettings(GetChimeSettings {
                        source_id: "127.0.0.1".to_owned(),
                        chime_id: Some("   ".to_owned()),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        bad_chime_id.response.result,
        Some(control_response::Result::Error(ref e))
            if e.code == proto::ErrorCode::InvalidRequest as i32
    ));

    // Per-camera CameraAccess restriction blocks restricted viewers from reading settings.
    let restricted = state
        .access_manager
        .create_credential("Restricted", None, AccessRole::User, None, 1_000)
        .unwrap();
    state
        .access_manager
        .set_camera_access(
            restricted.metadata.id,
            restricted.metadata.revision,
            crate::access::CameraAccess::default(),
        )
        .unwrap();
    let restricted_session = SessionId::from_u64(34);
    bind_credential_test_session(&state, restricted_session, restricted.access_key);
    let denied_scoped = handler.handle_for_session(
        restricted_session,
        proto::Request {
            request_id: 313,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(Action::GetDoorbellSettings(GetDoorbellSettings {
                        source_id: "127.0.0.1".to_owned(),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        denied_scoped.response.result,
        Some(control_response::Result::Error(_))
    ));

    // Sensitive admin actions must emit audit events.
    let audit = state.access_manager.list_audit(20);
    for action in [
        "talkback_force_stop",
        "camera_doorbell_settings_update",
        "camera_chime_settings_update",
    ] {
        assert!(
            audit.iter().any(|event| event.action == action),
            "missing audit event for {action}"
        );
    }

    stop.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn initial_capabilities_identify_the_connection_and_advertise_complete_contracts() {
    let state = ServerState::empty();
    let session_id = SessionId::from_u64(19);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let handler = test_control_handler(state);
    let capabilities = handler
        .initial_capabilities(session_id)
        .expect("server handler must provide initial capabilities");

    assert_eq!(capabilities.revision, 2);
    assert_eq!(capabilities.self_source_session_id, "webrtc-client-19");
    assert_eq!(capabilities.source_sessions.len(), 1);
    assert_eq!(
        capabilities.source_sessions[0].source_session_id,
        capabilities.self_source_session_id
    );
    assert_eq!(
        capabilities.capability_ids,
        [
            "keeppeek.media-export.v1",
            "keeppeek.live-audio-timing.v1",
            "keeppeek.event-search",
            "keeppeek.event-publication.v1",
            "stored-media-keyframe-preview.v1",
            "keeppeek.stored-media-channels.v1",
            "keeppeek.stored-media-auto-stream.v1",
            "keeppeek.identity.v1",
            "keeppeek.camera-access.v1"
        ]
    );
    assert_eq!(
        capabilities.access_session.unwrap().role,
        proto::AccessRole::Administrator as i32
    );

    let directory = std::env::temp_dir().join(format!(
        "keeppeek-layout-capability-{}",
        uuid::Uuid::new_v4()
    ));
    let persisted = test_control_handler(
        ServerState::empty().with_camera_config_path(directory.join("config.toml")),
    )
    .initial_capabilities(SessionId::from_u64(0))
    .expect("server handler must provide initial capabilities");
    assert!(
        persisted
            .capability_ids
            .iter()
            .any(|capability| capability == peek_layouts::CAPABILITY_ID)
    );
    assert!(
        persisted
            .capability_ids
            .iter()
            .any(|capability| capability == "keeppeek.configuration.v1")
    );
    assert!(
        persisted
            .capability_ids
            .iter()
            .any(|capability| capability == "keeppeek.runtime-config.v1")
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn initial_capabilities_advertise_backup_only_when_available() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-backup-capability-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).unwrap();
    let config_path = directory.join("config.toml");
    std::fs::write(&config_path, "[storage]\nlong_term_max_gb = 10\n").unwrap();
    let capabilities = test_control_handler(
        ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap()),
    )
    .initial_capabilities(SessionId::from_u64(0))
    .unwrap();

    assert!(
        capabilities
            .capability_ids
            .iter()
            .any(|capability| capability == "keeppeek.backup.v1")
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn state_store_capability_tracks_the_generic_gate() {
    let mut state = ServerState::empty();
    assert!(
        !server_capabilities(&state, &[])
            .capability_ids
            .contains(&state_store::CAPABILITY_ID.to_owned()),
        "the capability must stay hidden while the gate is shut"
    );
    state.state_store_generic_enabled = true;
    assert!(
        server_capabilities(&state, &[])
            .capability_ids
            .contains(&state_store::CAPABILITY_ID.to_owned()),
        "the capability must appear once durable backing enables the gate"
    );
}

#[test]
fn notification_rules_require_auth_and_preserve_conflict_revisions() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-notification-control-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let runtime = crate::notifications::Runtime::open(&directory.join("config.toml")).unwrap();
    let session_id = SessionId::from_u64(501);
    let state = ServerState::empty().with_notifications(runtime.handle());
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let handler = test_control_handler(state);
    let capabilities = handler.initial_capabilities(session_id).unwrap();
    assert!(
        capabilities
            .capability_ids
            .contains(&"keeppeek.rules.v1".to_owned())
    );

    let pushover_application_token = "a23456789012345678901234567890";
    let pushover_user_key = "u23456789012345678901234567890";
    let pushover_destination = serde_json::json!({
        "application_token": pushover_application_token,
        "user_key": pushover_user_key,
        "device": "front-door-phone",
        "sound": "pushover",
        "priority": 0,
        "deep_link_base_url": "https://keeppeek.example/"
    })
    .to_string();
    let definition = serde_json::json!({
        "id": "front-door-person",
        "name": "Front door person",
        "enabled": true,
        "revision": 0,
        "owner_id": "ignored-client-owner",
        "triggers": ["event_created", "event_updated"],
        "filter": { "event_kinds": ["person"] },
        "schedule": {
            "timezone": "UTC",
            "active_windows": [],
            "quiet_hours": null
        },
        "cooldowns": [{ "scope": "event", "duration_ms": 30000 }],
        "rate_limits": [],
        "critical_bypass": null,
        "enrichment": {
            "deadline_ms": 10000,
            "maximum_revisions": 4,
            "maximum_attempts": 2,
            "maximum_attachment_bytes": 1048576,
            "wake_after_deadline": false
        },
        "actions": [
            {
                "channel": "browser",
                "destination": "",
                "template": {
                    "title": "Person at {{source.id}}",
                    "body": "Open {{notification.deep_link}}"
                },
                "attachment": "when_available",
                "allow_second_delivery": false
            },
            {
                "channel": "webhook",
                "destination": "https://hooks.example.invalid/keeppeek?token=secret-target",
                "template": {
                    "title": "Person at {{source.id}}",
                    "body": "Open {{notification.deep_link}}"
                },
                "attachment": "never",
                "allow_second_delivery": false
            },
            {
                "channel": "push",
                "destination": pushover_destination,
                "template": {
                    "title": "Person at {{source.id}}",
                    "body": "Open {{notification.deep_link}}"
                },
                "attachment": "when_available",
                "allow_second_delivery": false
            }
        ],
        "failure": {
            "maximum_attempts": 3,
            "maximum_retry_interval_ms": 60000,
            "expiry_ms": 3600000
        }
    })
    .to_string();
    let save = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::NotificationRuleCommand(
                proto::NotificationRuleCommand {
                    action: Some(notification_rule_command::Action::SaveDraft(
                        proto::SaveNotificationRuleDraft {
                            definition_json: definition.clone(),
                            expected_draft_revision: 0,
                        },
                    )),
                },
            )),
        },
    );
    let saved = match save.response.result.unwrap() {
        control_response::Result::Ok(proto::Ok {
            result:
                Some(control_ok::Result::NotificationRuleResult(proto::NotificationRuleResult {
                    result: Some(notification_rule_result::Result::Rule(rule)),
                })),
        }) => rule,
        other => panic!("unexpected notification save response: {other:?}"),
    };
    assert_eq!(saved.owner_id, "local-administrator");
    assert_eq!(saved.draft_revision, 1);
    assert!(!saved.draft_definition_json.contains("secret-target"));
    assert!(
        !saved
            .draft_definition_json
            .contains(pushover_application_token)
    );
    assert!(!saved.draft_definition_json.contains(pushover_user_key));
    let mut redacted: serde_json::Value =
        serde_json::from_str(&saved.draft_definition_json).unwrap();
    assert_eq!(redacted["actions"][1]["destination"], "");
    assert_eq!(redacted["actions"][1]["destination_configured"], true);
    assert_eq!(
        redacted["actions"][1]["destination_ref"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    let push = redacted["actions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|action| action["channel"] == "push")
        .unwrap();
    assert_eq!(push["destination"], "");
    assert_eq!(push["destination_configured"], true);
    assert_eq!(push["pushover"]["device"], "front-door-phone");
    assert_eq!(push["pushover"]["priority"], 0);
    push["pushover"]["priority"] = 2.into();
    push["pushover"]["retry_seconds"] = 60.into();
    push["pushover"]["expire_seconds"] = 600.into();
    redacted["actions"].as_array_mut().unwrap().swap(0, 1);
    let reordered_redacted = serde_json::to_string(&redacted).unwrap();

    let activate = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::NotificationRuleCommand(
                proto::NotificationRuleCommand {
                    action: Some(notification_rule_command::Action::Activate(
                        proto::ActivateNotificationRule {
                            rule_id: saved.rule_id.clone(),
                            expected_active_revision: 0,
                            expected_draft_revision: saved.draft_revision,
                        },
                    )),
                },
            )),
        },
    );
    let active_revision = match activate.response.result.unwrap() {
        control_response::Result::Ok(proto::Ok {
            result:
                Some(control_ok::Result::NotificationRuleResult(proto::NotificationRuleResult {
                    result: Some(notification_rule_result::Result::Rule(rule)),
                })),
        }) => rule.active_revision,
        other => panic!("unexpected notification activation response: {other:?}"),
    };
    assert_eq!(active_revision, 1);

    let preserved = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 3,
            command: Some(control_request::Command::NotificationRuleCommand(
                proto::NotificationRuleCommand {
                    action: Some(notification_rule_command::Action::SaveDraft(
                        proto::SaveNotificationRuleDraft {
                            definition_json: reordered_redacted,
                            expected_draft_revision: saved.draft_revision,
                        },
                    )),
                },
            )),
        },
    );
    let preserved = match preserved.response.result.unwrap() {
        control_response::Result::Ok(proto::Ok {
            result:
                Some(control_ok::Result::NotificationRuleResult(proto::NotificationRuleResult {
                    result: Some(notification_rule_result::Result::Rule(rule)),
                })),
        }) => rule,
        other => panic!("unexpected preserved notification response: {other:?}"),
    };
    assert_eq!(preserved.draft_revision, 2);
    assert!(!preserved.draft_definition_json.contains("secret-target"));
    assert!(
        !preserved
            .draft_definition_json
            .contains(pushover_application_token)
    );
    assert!(!preserved.draft_definition_json.contains(pushover_user_key));
    let stored = runtime.handle().rules("local-administrator").unwrap();
    assert_eq!(
        stored[0]
            .draft
            .actions
            .iter()
            .find(|action| action.channel == crate::notifications::model::Channel::Webhook)
            .unwrap()
            .destination,
        "https://hooks.example.invalid/keeppeek?token=secret-target"
    );
    let push_destination = &stored[0]
        .draft
        .actions
        .iter()
        .find(|action| action.channel == crate::notifications::model::Channel::Push)
        .unwrap()
        .destination;
    let push_destination: serde_json::Value = serde_json::from_str(push_destination).unwrap();
    assert_eq!(
        push_destination["application_token"],
        pushover_application_token
    );
    assert_eq!(push_destination["user_key"], pushover_user_key);
    assert_eq!(push_destination["priority"], 2);
    assert_eq!(push_destination["retry_seconds"], 60);
    assert_eq!(push_destination["expire_seconds"], 600);

    let conflict = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 4,
            command: Some(control_request::Command::NotificationRuleCommand(
                proto::NotificationRuleCommand {
                    action: Some(notification_rule_command::Action::SaveDraft(
                        proto::SaveNotificationRuleDraft {
                            definition_json: definition,
                            expected_draft_revision: 0,
                        },
                    )),
                },
            )),
        },
    );
    let error = match conflict.response.result.unwrap() {
        control_response::Result::Error(error) => error,
        other => panic!("expected notification conflict: {other:?}"),
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    assert_eq!(error.details.len(), 1);
    assert_eq!(
        error.details[0].type_url,
        "type.googleapis.com/keeppeek.webrtc.v1.NotificationRuleConflictError"
    );
    let details = <proto::NotificationRuleConflictError as prost::Message>::decode(
        &error.details[0].value[..],
    )
    .unwrap();
    assert_eq!(details.active_revision, 1);
    assert_eq!(details.draft_revision, 2);

    let unauthorized = handler.handle_for_session(
        SessionId::from_u64(999),
        proto::Request {
            request_id: 5,
            command: Some(control_request::Command::NotificationRuleCommand(
                proto::NotificationRuleCommand {
                    action: Some(notification_rule_command::Action::ListRules(
                        proto::ListNotificationRules {},
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        unauthorized.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::Rejected as i32
    ));
    drop(handler);
    runtime.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn camera_access_does_not_advertise_capabilities_for_unknown_sessions() {
    let handler = test_control_handler(media_test_state());
    assert!(
        handler
            .initial_capabilities(SessionId::from_u64(999))
            .is_none()
    );
    assert!(
        !handler
            .initial_capabilities(SessionId::from_u64(0))
            .unwrap()
            .cameras
            .is_empty()
    );
}

#[test]
fn camera_access_filters_capabilities_and_guards_direct_subscriptions() {
    let state = media_test_state();
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(707);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let handler = test_control_handler(state.clone());
    let request = proto::Request {
        request_id: 1,
        command: Some(control_request::Command::SubscribeMedia(media_request(
            proto::MediaKind::Video,
            proto::DeliveryTransport::Rtp,
            proto::VideoQuality::Auto,
            "",
        ))),
    };
    let capabilities = handler.initial_capabilities(session_id).unwrap();
    assert!(capabilities.cameras.is_empty());
    assert!(capabilities.stored_media_sources.is_empty());
    assert!(
        capabilities
            .source_sessions
            .iter()
            .all(|source| source.source_id.is_empty())
    );
    assert!(
        handler
            .authorize_session_command(session_id, &request)
            .is_err()
    );
    state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess {
                all_cameras: false,
                group_ids: Vec::new(),
                camera_ids: vec!["127.0.0.1".to_owned()],
            },
        )
        .unwrap();
    assert!(
        handler
            .authorize_session_command(session_id, &request)
            .is_err()
    );
    bind_credential_test_session(&state, session_id, issued.access_key);
    assert_eq!(
        handler
            .initial_capabilities(session_id)
            .unwrap()
            .cameras
            .len(),
        1
    );
    handler
        .authorize_session_command(session_id, &request)
        .unwrap();
}

#[test]
fn camera_access_state_store_is_admin_only_and_revokes_sessions() {
    let state = media_test_state();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(712);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let request = proto::Request {
        request_id: 1,
        command: Some(control_request::Command::CameraAccessCommand(
            proto::CameraAccessCommand {
                action: Some(proto::camera_access_command::Action::Update(
                    proto::UpdateCameraAccess {
                        credential_id: issued.metadata.id.to_string(),
                        expected_revision: issued.metadata.revision,
                        all_cameras: false,
                        group_ids: Vec::new(),
                        camera_ids: vec!["127.0.0.1".to_owned()],
                    },
                )),
            },
        )),
    };
    let handler = test_control_handler(state.clone());
    assert!(matches!(
        handler
            .handle_for_session(session_id, request.clone())
            .response
            .result,
        Some(control_response::Result::Error(_))
    ));
    let saved = handler.handle_for_session(SessionId::from_u64(0), request.clone());
    assert!(matches!(
        saved.response.result,
        Some(control_response::Result::Ok(_))
    ));
    assert!(
        !state
            .api_session_owners
            .lock()
            .unwrap()
            .contains_key(&session_id)
    );
    let updated = state
        .access_manager
        .list_credentials()
        .into_iter()
        .find(|credential| credential.id == issued.metadata.id)
        .unwrap();
    assert!(
        state
            .access_manager
            .camera_access(updated.id, updated.revision, 2_000)
            .unwrap()
            .allows("127.0.0.1")
    );
    let stale = handler.handle_for_session(SessionId::from_u64(0), request);
    let Some(control_response::Result::Error(error)) = stale.response.result else {
        panic!("stale permission writes must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::StateStoreErrorCode::Conflict as i32);
    assert_eq!(detail.current_revision, Some(updated.revision));
}

#[test]
fn generic_state_store_put_get_delete_roundtrip() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let handler = test_control_handler(state);
    let admin = SessionId::from_u64(0);
    let value = || Some(media_intent_test_value());
    let saved = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/smoke".to_owned(),
                        schema: "keeppeek.media-intent.v1".to_owned(),
                        value: value(),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result:
            Some(control_ok::Result::StateStoreResult(proto::StateStoreResult {
                result: Some(proto::state_store_result::Result::Entry(entry)),
            })),
    })) = saved.response.result
    else {
        panic!("registry put must return an entry");
    };
    assert_eq!(entry.revision, 1);
    assert_eq!(entry.owner_id, "local-administrator");
    assert!(entry.updated_at.is_some());

    let read = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Get(proto::GetState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/smoke".to_owned(),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        read.response.result,
        Some(control_response::Result::Ok(_))
    ));

    let deleted = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 3,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Delete(
                        proto::DeleteState {
                            namespace: "service/test-recorder/".to_owned(),
                            key: "state/smoke".to_owned(),
                            expected_revision: Some(1),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result:
            Some(control_ok::Result::StateStoreResult(proto::StateStoreResult {
                result: Some(proto::state_store_result::Result::Deleted(deleted)),
            })),
    })) = deleted.response.result
    else {
        panic!("registry delete must return a revision");
    };
    assert_eq!(deleted.revision, 2);

    let missing = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 4,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Get(proto::GetState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/smoke".to_owned(),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = missing.response.result else {
        panic!("deleted registry entries must read as not found");
    };
    assert_eq!(error.code, proto::ErrorCode::NotFound as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::StateStoreErrorCode::NotFound as i32);
}

#[test]
fn generic_state_store_conflict_reports_current_revision() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let handler = test_control_handler(state);
    let admin = SessionId::from_u64(0);
    let put = |request_id: u64, expected_revision: Option<u64>| {
        handler.handle_for_session(
            admin,
            proto::Request {
                request_id,
                command: Some(control_request::Command::StateStoreCommand(
                    proto::StateStoreCommand {
                        action: Some(proto::state_store_command::Action::Put(proto::PutState {
                            namespace: "service/test-recorder/".to_owned(),
                            key: "state/conflict".to_owned(),
                            schema: "keeppeek.media-intent.v1".to_owned(),
                            value: Some(media_intent_test_value()),
                            expected_revision,
                            ..Default::default()
                        })),
                    },
                )),
            },
        )
    };
    assert!(matches!(
        put(1, None).response.result,
        Some(control_response::Result::Ok(_))
    ));
    assert!(matches!(
        put(2, Some(1)).response.result,
        Some(control_response::Result::Ok(_))
    ));
    let stale = put(3, Some(1));
    let Some(control_response::Result::Error(error)) = stale.response.result else {
        panic!("stale registry writes must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::StateStoreErrorCode::Conflict as i32);
    assert_eq!(detail.current_revision, Some(2));
}

#[test]
fn generic_state_store_user_namespace_requires_owner_or_admin() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(718);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let handler = test_control_handler(state);
    let put = |session: SessionId, request_id: u64, namespace: &str| {
        handler.handle_for_session(
            session,
            proto::Request {
                request_id,
                command: Some(control_request::Command::StateStoreCommand(
                    proto::StateStoreCommand {
                        action: Some(proto::state_store_command::Action::Put(proto::PutState {
                            namespace: namespace.to_owned(),
                            key: "subscriptions/front-door".to_owned(),
                            schema: "keeppeek.media-intent.v1".to_owned(),
                            value: Some(media_intent_test_value()),
                            expected_revision: None,
                            ..Default::default()
                        })),
                    },
                )),
            },
        )
    };
    let denied = put(session_id, 1, "user/someone-else/");
    let Some(control_response::Result::Error(error)) = denied.response.result else {
        panic!("cross-owner private writes must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::StateStoreErrorCode::NotAuthorized as i32
    );
    assert!(matches!(
        put(session_id, 2, &format!("user/{}/", issued.metadata.id),)
            .response
            .result,
        Some(control_response::Result::Ok(_))
    ));
}

#[test]
fn generic_state_store_route_stays_gated_until_enabled() {
    let state = media_test_state();
    let handler = test_control_handler(state);
    let gated = handler.handle_for_session(
        SessionId::from_u64(0),
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/gated".to_owned(),
                        schema: "keeppeek.media-intent.v1".to_owned(),
                        value: Some(media_intent_test_value()),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        gated.response.result,
        Some(control_response::Result::Error(_))
    ));
}

#[test]
fn generic_state_store_cross_owner_reads_are_denied() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(720);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let handler = test_control_handler(state);
    let admin = SessionId::from_u64(0);
    let stored = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "user/victim-a/".to_owned(),
                        key: "subscriptions/front-door".to_owned(),
                        schema: "keeppeek.media-intent.v1".to_owned(),
                        value: Some(media_intent_test_value()),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        stored.response.result,
        Some(control_response::Result::Ok(_))
    ));

    let denied = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Get(proto::GetState {
                        namespace: "user/victim-a/".to_owned(),
                        key: "subscriptions/front-door".to_owned(),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = denied.response.result else {
        panic!("cross-owner reads must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::StateStoreErrorCode::NotAuthorized as i32
    );
    assert_eq!(detail.current_revision, None);
}

#[test]
fn unknown_state_store_namespaces_keep_mqtt_fallthrough() {
    let state = media_test_state();
    let handler = test_control_handler(state);
    let rejected = handler.handle_for_session(
        SessionId::from_u64(0),
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Get(proto::GetState {
                        namespace: "archive/camera-a/".to_owned(),
                        key: "state/smoke".to_owned(),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        rejected.response.result,
        Some(control_response::Result::Error(_))
    ));
}

#[test]
fn mqtt_namespace_rejects_generic_state_store_dispatch() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let handler = test_control_handler(state);
    let deleted = handler.handle_for_session(
        SessionId::from_u64(0),
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Delete(
                        proto::DeleteState {
                            namespace: "keeppeek.integrations.mqtt".to_owned(),
                            key: "configuration".to_owned(),
                            expected_revision: None,
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = deleted.response.result else {
        panic!("MQTT StateStoreCommand delete must be rejected");
    };
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest as i32);
    assert!(
        error.message.contains("unsupported state store namespace"),
        "unexpected handler: {}",
        error.message
    );
}

#[test]
fn generic_dispatch_rejects_unknown_schemas_without_persisting() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let handler = test_control_handler(state);
    let admin = SessionId::from_u64(0);
    let rejected = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/unknown".to_owned(),
                        schema: "keeppeek.unknown.v1".to_owned(),
                        value: Some(media_intent_test_value()),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = rejected.response.result else {
        panic!("unknown schemas must fail");
    };
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::StateStoreErrorCode::SchemaInvalid as i32
    );
    let missing = handler.handle_for_session(
        admin,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Get(proto::GetState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/unknown".to_owned(),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = missing.response.result else {
        panic!("rejected writes must not persist");
    };
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::StateStoreErrorCode::NotFound as i32);
}

#[test]
fn generic_dispatch_rejects_malformed_media_intent() {
    use prost_types::{Struct, Value, value::Kind};
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let handler = test_control_handler(state);
    let rejected = handler.handle_for_session(
        SessionId::from_u64(0),
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/malformed".to_owned(),
                        schema: "keeppeek.media-intent.v1".to_owned(),
                        value: Some(Struct {
                            fields: std::collections::BTreeMap::from([(
                                "role".to_owned(),
                                Value {
                                    kind: Some(Kind::StringValue("publish".to_owned())),
                                },
                            )]),
                        }),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = rejected.response.result else {
        panic!("malformed intents must fail");
    };
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::StateStoreErrorCode::SchemaInvalid as i32
    );
}

#[test]
fn generic_service_namespaces_reject_non_admin_writes() {
    let mut state = media_test_state();
    state.state_store_generic_enabled = true;
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(721);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let handler = test_control_handler(state);
    let denied = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "service/test-recorder/".to_owned(),
                        key: "state/smoke".to_owned(),
                        schema: "keeppeek.media-intent.v1".to_owned(),
                        value: Some(media_intent_test_value()),
                        expected_revision: None,
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(error)) = denied.response.result else {
        panic!("non-admin service writes must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);
    let detail = proto::StateStoreError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::StateStoreErrorCode::NotAuthorized as i32
    );
}

#[test]
fn camera_access_inventory_failure_preserves_policy_and_sessions() {
    let state = media_test_state();
    state.cameras.write().unwrap()[0].groups =
        (0..129).map(|index| format!("group-{index}")).collect();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(719);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let before = state
        .access_manager
        .camera_access_settings(issued.metadata.id)
        .unwrap();
    let handler = test_control_handler(state.clone());
    let response = handler.handle_for_session(
        SessionId::from_u64(0),
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::StateStoreCommand(
                proto::StateStoreCommand {
                    action: Some(proto::state_store_command::Action::Put(proto::PutState {
                        namespace: "keeppeek.camera-access".to_owned(),
                        key: issued.metadata.id.to_string(),
                        schema: "keeppeek.camera-access.v1".to_owned(),
                        expected_revision: Some(issued.metadata.revision),
                        value: Some(prost_types::Struct {
                            fields: [
                                (
                                    "all_cameras".to_owned(),
                                    prost_types::Value {
                                        kind: Some(prost_types::value::Kind::BoolValue(true)),
                                    },
                                ),
                                (
                                    "camera_ids".to_owned(),
                                    prost_types::Value {
                                        kind: Some(prost_types::value::Kind::ListValue(
                                            prost_types::ListValue::default(),
                                        )),
                                    },
                                ),
                            ]
                            .into_iter()
                            .collect(),
                        }),
                        ..Default::default()
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        response.response.result,
        Some(control_response::Result::Error(_))
    ));
    let after = state
        .access_manager
        .camera_access_settings(issued.metadata.id)
        .unwrap();
    assert_eq!(after.0, before.0);
    assert_eq!(after.1.revision, before.1.revision);
    assert!(
        state
            .api_session_owners
            .lock()
            .unwrap()
            .contains_key(&session_id)
    );
}

#[test]
fn camera_access_projects_grid_tiles_without_changing_saved_layouts() {
    let directory = std::env::temp_dir().join(format!("keeppeek-grid-access-{}", Uuid::new_v4()));
    let config_path = directory.join("config.toml");
    let state = media_test_state().with_camera_config_path(config_path.clone());
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(711);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let handler = test_control_handler(state);
    let result = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 1,
            command: Some(control_request::Command::PeekLayoutCommand(
                proto::PeekLayoutCommand {
                    action: Some(proto::peek_layout_command::Action::Get(
                        proto::GetPeekLayouts {},
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::PeekLayoutResult(entry)),
    })) = result.response.result
    else {
        panic!("grid access must return a PeekLayoutResult");
    };
    let registry = entry.registry.unwrap();
    let serialized = format!("{registry:?}");
    assert!(
        !serialized.contains("127.0.0.1"),
        "grid must not reveal an unauthorized camera ID"
    );
    let selected = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 2,
            command: Some(control_request::Command::PeekLayoutCommand(
                proto::PeekLayoutCommand {
                    action: Some(proto::peek_layout_command::Action::Save(
                        proto::SavePeekLayouts {
                            expected_revision: entry.revision,
                            registry: Some(registry),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        selected.response.result,
        Some(control_response::Result::Ok(_))
    ));
    let root = crate::config::load_configuration_table(&config_path).unwrap();
    assert_eq!(
        root["peek_layouts"]["shared_layouts"][0]["tiles"][0]["camera_id"].as_str(),
        Some("127.0.0.1")
    );
    drop(handler);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn camera_access_filters_recording_coverage_command() {
    let state = media_test_state();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(714);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let retired = handle_request(
        &Request::fake_http("GET", "/recording-coverage", Vec::new(), Vec::new()),
        &router_tx,
        &state,
    );
    assert_eq!(retired.status_code, 404);

    let response = ServerControlHandler::new(state, router_tx)
        .handle_for_session(
            session_id,
            proto::Request {
                request_id: 1,
                command: Some(control_request::Command::RecordingCoverageCommand(
                    proto::RecordingCoverageCommand {
                        action: Some(proto::recording_coverage_command::Action::Get(
                            proto::GetRecordingCoverage::default(),
                        )),
                    },
                )),
            },
        )
        .response;
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("restricted recording coverage command must succeed");
    };
    let Some(control_ok::Result::RecordingCoverageResult(coverage)) = ok.result else {
        panic!("expected RecordingCoverageResult");
    };
    assert!(coverage.cameras.is_empty());
    assert!(coverage.findings.is_empty());
    assert_eq!(coverage.totals.unwrap().cameras, 0);
}

#[test]
fn user_group_grants_combine_with_specific_camera_grants() {
    let state = media_test_state();
    {
        let mut cameras = state.cameras.write().unwrap();
        cameras[0].groups = vec!["outdoor".to_owned()];
        let mut explicit = cameras[0].clone();
        explicit.info.id = "127.0.0.2".to_owned();
        explicit.groups = vec!["indoor".to_owned()];
        let mut denied = explicit.clone();
        denied.info.id = "127.0.0.3".to_owned();
        cameras.extend([explicit, denied]);
    }
    let issued = state
        .access_manager
        .create_credential("Viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    let policy = toml::from_str::<crate::access::CameraAccess>(
        "all_cameras = false\ngroup_ids = ['outdoor']\ncamera_ids = ['127.0.0.2']\n",
    )
    .expect("a user policy must accept camera groups");
    state
        .access_manager
        .set_camera_access(issued.metadata.id, issued.metadata.revision, policy)
        .unwrap();
    let session_id = SessionId::from_u64(715);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let resolved = camera_access::for_session(&state, session_id).unwrap();
    assert!(resolved.allows("127.0.0.1"));
    assert!(resolved.allows("127.0.0.2"));
    assert!(!resolved.allows("127.0.0.3"));
    let (saved, _) = state
        .access_manager
        .camera_access_settings(issued.metadata.id)
        .unwrap();
    let document = toml::Value::try_from(saved).unwrap();
    assert_eq!(document["group_ids"][0].as_str(), Some("outdoor"));
    assert_eq!(document["camera_ids"].as_array().unwrap().len(), 1);
    state.cameras.write().unwrap()[0].groups = vec!["indoor".to_owned()];
    let changed = camera_access::for_session(&state, session_id).unwrap();
    assert!(!changed.allows("127.0.0.1"));
    assert!(changed.allows("127.0.0.2"));
}

#[test]
fn camera_group_updates_reach_the_shared_volume_registry() {
    let state = media_test_state();
    let shared = state.storage_config.clone().volume_groups;
    let mut camera = state.camera("127.0.0.1").unwrap();
    camera.groups = vec!["outdoor".to_owned()];
    state.upsert_camera(camera.clone());
    assert_eq!(shared.read().unwrap()["127.0.0.1"], ["outdoor"]);
    camera.groups.clear();
    state.upsert_camera(camera.clone());
    assert_eq!(shared.read().unwrap()["127.0.0.1"], ["outdoor"]);
    camera.groups = vec!["indoor".to_owned()];
    state.upsert_camera(camera);
    assert_eq!(shared.read().unwrap()["127.0.0.1"], ["indoor"]);
}

#[test]
fn camera_deletion_removes_only_its_shared_volume_groups() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-volume-groups-{}", uuid::Uuid::new_v4()));
    let path = directory.join("config.toml");
    crate::config::write_private_file(&path, b"[cameras]\n").unwrap();
    let state = media_test_state().with_camera_config_path(path.clone());
    let mut camera = state.camera("127.0.0.1").unwrap();
    crate::config::upsert_camera(&path, &camera.configuration).unwrap();
    camera.groups = vec!["outdoor".to_owned()];
    state.upsert_camera(camera);
    state
        .update_volume_groups("127.0.0.2".parse().unwrap(), Some(vec!["retained".into()]))
        .unwrap();
    let shared = state.storage_config.clone().volume_groups;
    assert!(shared.read().unwrap().contains_key("127.0.0.1"));
    delete_camera_settings(&state, "127.0.0.1", "").unwrap();
    let groups = shared.read().unwrap();
    assert!(!groups.contains_key("127.0.0.1"));
    assert_eq!(groups["127.0.0.2"], ["retained"]);
    drop(groups);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn poisoned_volume_group_registry_rejects_updates() {
    let state = media_test_state();
    let shared = state.storage_config.volume_groups.clone();
    assert!(
        std::thread::spawn(move || {
            let _guard = shared.write().unwrap();
            panic!("poison the synthetic group registry");
        })
        .join()
        .is_err()
    );
    assert!(
        state
            .update_volume_groups("127.0.0.1".parse().unwrap(), Some(vec!["outdoor".into()]))
            .is_err()
    );
    assert!(state.storage_config.volume_groups.read().is_err());
}

#[test]
fn camera_group_changes_cancel_existing_user_work() {
    let state = media_test_state();
    state.cameras.write().unwrap()[0].groups = vec!["outdoor".to_owned()];
    let issued = restricted_test_user(&state);
    state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess {
                all_cameras: false,
                group_ids: vec!["outdoor".to_owned()],
                camera_ids: Vec::new(),
            },
        )
        .unwrap();
    let session_id = SessionId::from_u64(720);
    bind_credential_test_session(&state, session_id, issued.access_key);
    state
        .event_subscriptions
        .subscribe(
            &state,
            session_id,
            proto::SubscribeEvents {
                subscription_id: "wildcard".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
    let event = proto::Event {
        source_id: "127.0.0.1".to_owned(),
        ..Default::default()
    };
    let delivery = state.event_subscriptions.deliveries(&event).remove(0);
    let pending_cursor = (session_id, "playback".to_owned());
    state
        .stored_media_cursor_reservations
        .lock()
        .unwrap()
        .insert(pending_cursor.clone(), uuid::Uuid::new_v4());
    let mut camera = state.camera("127.0.0.1").unwrap();
    camera.groups = vec!["indoor".to_owned()];
    state.upsert_camera(camera);
    assert!(camera_access::for_session(&state, session_id).is_err());
    assert!(!delivery.guard.is_active());
    assert!(state.event_subscriptions.deliveries(&event).is_empty());
    assert!(
        !state
            .stored_media_cursor_reservations
            .lock()
            .unwrap()
            .contains_key(&pending_cursor)
    );
}

#[test]
fn camera_access_scopes_wildcard_camera_queries() {
    let state = media_test_state();
    let empty = crate::access::CameraAccess::default();
    assert!(
        camera_access::query_cameras(&state, &empty, &[])
            .unwrap()
            .is_empty()
    );
    let allowed = crate::access::CameraAccess {
        all_cameras: false,
        group_ids: Vec::new(),
        camera_ids: vec!["127.0.0.1".to_owned()],
    };
    let selected = camera_access::query_cameras(&state, &allowed, &[]).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].info.id, "127.0.0.1");
    assert!(camera_access::query_cameras(&state, &allowed, &["127.0.0.2".to_owned()],).is_err());
    assert_eq!(state.camera_entries().len(), 1);
}

#[test]
fn camera_access_rejects_stored_media_and_camera_controls() {
    let state = media_test_state();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(708);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let commands = [
        control_request::Command::CameraControlCommand(proto::CameraControlCommand {
            action: Some(camera_control_command::Action::Ptz(proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                ..Default::default()
            })),
        }),
        control_request::Command::StoredMediaCommand(proto::StoredMediaCommand {
            action: Some(proto::stored_media_command::Action::Open(
                proto::OpenStoredMedia {
                    recorded_audio_preview: None,
                    source_id: "127.0.0.1".to_owned(),
                    ..Default::default()
                },
            )),
        }),
        control_request::Command::StoredMediaCommand(proto::StoredMediaCommand {
            action: Some(proto::stored_media_command::Action::QueryTimeline(
                proto::QueryStoredMediaTimeline {
                    source_ids: vec!["127.0.0.1".to_owned()],
                    ..Default::default()
                },
            )),
        }),
    ];
    let handler = test_control_handler(state);
    for command in commands {
        let error = handler
            .authorize_session_command(
                session_id,
                &proto::Request {
                    request_id: 1,
                    command: Some(command),
                },
            )
            .expect_err("an unassigned camera must be denied before device or storage access");
        assert_eq!(error.code, proto::ErrorCode::Rejected);
    }
}

#[test]
fn camera_access_rejects_event_media_and_unscoped_text_search() {
    let state = media_test_state();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(709);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let mut media = proto::FetchEventSearchMedia {
        objects: vec![Default::default()],
        ..Default::default()
    };
    media.objects[0].source_id = "127.0.0.1".to_owned();
    let actions = [
        event_search_command::Action::FetchMedia(media),
        event_search_command::Action::Query(proto::QueryEvents {
            search: Some(proto::query_events::Search::Text(Default::default())),
            ..Default::default()
        }),
    ];
    let handler = test_control_handler(state);
    for action in actions {
        let request = proto::Request {
            request_id: 1,
            command: Some(control_request::Command::EventSearchCommand(
                proto::EventSearchCommand {
                    action: Some(action),
                },
            )),
        };
        assert!(
            handler
                .authorize_session_command(session_id, &request)
                .is_err()
        );
    }
}

#[test]
fn camera_access_scopes_wildcard_event_subscriptions() {
    let state = ServerState::empty();
    let issued = restricted_test_user(&state);
    let session_id = SessionId::from_u64(710);
    bind_credential_test_session(&state, session_id, issued.access_key);
    let request = proto::SubscribeEvents {
        subscription_id: "events".to_owned(),
        ..Default::default()
    };
    state
        .event_subscriptions
        .subscribe(&state, session_id, request.clone())
        .unwrap();
    let allowed_event = proto::Event {
        source_id: "127.0.0.1".to_owned(),
        ..Default::default()
    };
    assert!(
        state
            .event_subscriptions
            .deliveries(&allowed_event)
            .is_empty()
    );
    state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess {
                all_cameras: false,
                group_ids: Vec::new(),
                camera_ids: vec!["127.0.0.1".to_owned()],
            },
        )
        .unwrap();
    bind_credential_test_session(&state, session_id, issued.access_key);
    state
        .event_subscriptions
        .subscribe(&state, session_id, request)
        .unwrap();
    assert_eq!(
        state.event_subscriptions.deliveries(&allowed_event).len(),
        1
    );
    let denied_event = proto::Event {
        source_id: "127.0.0.2".to_owned(),
        ..Default::default()
    };
    assert!(
        state
            .event_subscriptions
            .deliveries(&denied_event)
            .is_empty()
    );
}

#[test]
fn runtime_video_evidence_advertises_and_resolves_camera_media() {
    let state = media_test_state();
    for stream in [StreamKind::Main, StreamKind::Sub] {
        state.webrtc.live().publish(
            crate::webrtc::Source {
                camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                stream,
            },
            crate::storage::VideoCodec::H264,
            true,
            Instant::now(),
            None,
            bytes::Bytes::from_static(&[0, 0, 0, 1]),
        );
    }
    let handler = test_control_handler(state);

    let capabilities = handler
        .initial_capabilities(SessionId::from_u64(0))
        .unwrap();
    let source = capabilities
        .source_sessions
        .iter()
        .find(|source| source.source_id == "127.0.0.1")
        .expect("runtime camera source must be advertised");
    let video = source
        .video
        .as_ref()
        .expect("camera source must include video");
    assert_eq!(
        video
            .variants
            .iter()
            .map(|variant| variant.variant_id.as_str())
            .collect::<Vec<_>>(),
        ["main", "sub"]
    );
    assert!(video.variants.iter().all(|variant| {
        variant.codec.as_ref().map(|codec| codec.name.as_str()) == Some("h264")
    }));

    let plan = handler
        .resolve_media_subscription(&media_request(
            proto::MediaKind::Video,
            proto::DeliveryTransport::Rtp,
            proto::VideoQuality::Auto,
            "",
        ))
        .unwrap();
    assert_eq!(plan.selected_variant_id, "sub");
    assert_eq!(plan.quality, StreamQuality::Auto);
    assert!(plan.has_sub_stream);
    assert_eq!(plan.recording_label, "front-door");
}

#[test]
fn media_subscription_falls_back_to_the_only_available_variant() {
    let state = media_test_state();
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);

    let plan = handler
        .resolve_media_subscription(&media_request(
            proto::MediaKind::Video,
            proto::DeliveryTransport::Rtp,
            proto::VideoQuality::High,
            "",
        ))
        .unwrap();

    assert_eq!(plan.selected_variant_id, "sub");
    assert_eq!(plan.quality, StreamQuality::Low);
    assert_eq!(plan.delivery_transport, proto::DeliveryTransport::Rtp);
}

#[test]
fn media_subscription_resolves_keyframe_only_to_lowest_variant() {
    let state = media_test_state();
    let now = Instant::now();
    for stream in [StreamKind::Main, StreamKind::Sub] {
        state.webrtc.live().publish(
            crate::webrtc::Source {
                camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                stream,
            },
            crate::storage::VideoCodec::H264,
            true,
            now,
            None,
            bytes::Bytes::from_static(&[0, 0, 0, 1]),
        );
    }
    let handler = test_control_handler(state);
    let plan = handler
        .resolve_media_subscription(&media_request(
            proto::MediaKind::Video,
            proto::DeliveryTransport::Rtp,
            proto::VideoQuality::KeyframeOnly,
            "",
        ))
        .unwrap();
    assert_eq!(plan.selected_variant_id, "sub");
    assert_eq!(plan.quality, StreamQuality::KeyframeOnly);
    assert_eq!(plan.delivery_transport, proto::DeliveryTransport::Rtp);
}

#[test]
fn live_video_variants_advertise_only_rtp_and_reject_reliable_data() {
    for (filename, media_type, _codec, codec_name, dimensions) in [
        (
            "cc-4k-640x360-h264.mp4",
            mp4::MediaType::H264,
            crate::storage::VideoCodec::H264,
            "h264",
            (640, 368),
        ),
        (
            "cc-4k-640x360-h265.mp4",
            mp4::MediaType::H265,
            crate::storage::VideoCodec::H265,
            "h265",
            (640, 360),
        ),
    ] {
        let state = media_test_state();
        state.webrtc.live().publish(
            crate::webrtc::Source {
                camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                stream: StreamKind::Sub,
            },
            if media_type == mp4::MediaType::H264 {
                crate::storage::VideoCodec::H264
            } else {
                crate::storage::VideoCodec::H265
            },
            true,
            Instant::now(),
            None,
            fixture_video_keyframe(filename, media_type),
        );
        let handler = test_control_handler(state);
        let source = handler
            .initial_capabilities(SessionId::from_u64(0))
            .unwrap()
            .source_sessions
            .into_iter()
            .find(|source| source.source_id == "127.0.0.1")
            .unwrap();
        let variant = source.video.unwrap().variants.remove(0);
        assert_eq!(
            variant.delivery_transports,
            [proto::DeliveryTransport::Rtp as i32]
        );

        let plan = handler
            .resolve_media_subscription(&media_request(
                proto::MediaKind::Video,
                proto::DeliveryTransport::Rtp,
                proto::VideoQuality::Low,
                "",
            ))
            .unwrap();

        assert_eq!(plan.selected_variant_id, "sub");
        assert_eq!(plan.quality, StreamQuality::Low);
        assert_eq!(plan.delivery_transport, proto::DeliveryTransport::Rtp);
        assert_eq!(plan.codec.name, codec_name);
        let Some(proto::media_data_format::Format::Video(format)) = plan.format.format else {
            panic!("video subscription must return a video format");
        };
        assert_eq!((format.width, format.height), dimensions);
        assert!(!format.decoder_config.is_empty());

        let error = handler
            .resolve_media_subscription(&media_request(
                proto::MediaKind::Video,
                proto::DeliveryTransport::ReliableData,
                proto::VideoQuality::Low,
                "",
            ))
            .unwrap_err();
        assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
        assert_eq!(error.message, "camera video requires RTP delivery");
    }
}

#[test]
fn media_subscription_rejects_reliable_data_without_decoder_parameters() {
    let state = media_test_state();
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);
    let source = handler
        .initial_capabilities(SessionId::from_u64(0))
        .unwrap()
        .source_sessions
        .into_iter()
        .find(|source| source.source_id == "127.0.0.1")
        .unwrap();
    let variant = source.video.unwrap().variants.remove(0);
    assert_eq!(
        variant.delivery_transports,
        [proto::DeliveryTransport::Rtp as i32]
    );

    let error = handler
        .resolve_media_subscription(&media_request(
            proto::MediaKind::Video,
            proto::DeliveryTransport::ReliableData,
            proto::VideoQuality::Low,
            "",
        ))
        .unwrap_err();

    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    assert_eq!(error.message, "camera video requires RTP delivery");
}

#[test]
fn create_session_returns_opt_in_previews_and_respects_privacy() {
    let state = media_test_state();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let camera_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip,
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
    );

    let send_create = |include_previews: bool| -> CreateResponse {
        let body = gzip_json(&CreateRequest {
            offer: crate::api::SdpOffer {
                sdp_type: "offer".to_owned(),
                sdp: crate::webrtc::test_api_offer().to_sdp_string(),
            },
            include_previews,
        });
        let resp = handle_request(
            &Request::fake_http(
                "POST",
                "/create",
                vec![
                    ("Content-Type".to_owned(), "application/json".to_owned()),
                    ("Content-Encoding".to_owned(), "gzip".to_owned()),
                ],
                body,
            ),
            &router_tx,
            &state,
        );
        assert_eq!(resp.status_code, 201);
        let compressed = response_data(resp);
        let mut decoder = GzDecoder::new(compressed.as_slice());
        serde_json::from_reader(&mut decoder).unwrap()
    };

    // 1. Default (include_previews: false) omits previews for backward compatibility.
    let without = send_create(false);
    assert!(without.previews.is_empty());

    // 2. Opt-in (include_previews: true) includes the in-RAM sub-stream keyframe as Annex-B.
    let with = send_create(true);
    assert_eq!(with.previews.len(), 1);
    assert_eq!(with.previews[0].source_id, "127.0.0.1");
    assert_eq!(with.previews[0].codec, "h264");
    let decoded = BASE64_STANDARD
        .decode(&with.previews[0].data_base64)
        .unwrap();
    assert_eq!(decoded, vec![0, 0, 0, 1, 0x65, 0x88]);
    assert!(with.previews[0].captured_at_ms.is_some());

    // 3. Privacy mode strictly excludes the camera from bootstrap previews.
    state
        .privacy
        .replace_profile_overrides([("127.0.0.1".into(), true)].into())
        .unwrap();
    let private = send_create(true);
    assert!(
        private.previews.is_empty(),
        "privacy-masked camera must never be returned in POST /create previews"
    );
    state.webrtc.shutdown();
}

#[test]
fn audio_subscription_advertises_and_resolves_rtp_for_aac_and_g711() {
    let source = crate::webrtc::Source {
        camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        stream: StreamKind::Main,
    };

    // 1. AAC audio must advertise RTP (transcoded to Opus) in addition to ReliableData.
    let aac_state = media_test_state();
    aac_state.webrtc.live().publish_audio_with_config(
        source,
        crate::webrtc::audio::AudioFrame {
            codec: crate::webrtc::audio::AudioCodec::Aac,
            sample_rate_hz: 48_000,
            channel_count: 1,
            timestamp: Some(Duration::from_millis(20)),
            duration: Some(Duration::from_micros(21_333)),
            received_at: Instant::now(),
            data: bytes::Bytes::from_static(&[0x00, 0x00, 0x00, 0x07]),
        },
        &[0x11, 0x88],
    );
    let aac_handler = test_control_handler(aac_state);
    let aac_source = aac_handler
        .initial_capabilities(SessionId::from_u64(0))
        .unwrap()
        .source_sessions
        .into_iter()
        .find(|s| s.source_id == "127.0.0.1")
        .unwrap();
    let aac_variant = aac_source.audio.unwrap().variants.remove(0);
    assert_eq!(
        aac_variant.delivery_transports,
        vec![
            proto::DeliveryTransport::Rtp as i32,
            proto::DeliveryTransport::ReliableData as i32,
        ]
    );
    let aac_rtp_plan = aac_handler
        .resolve_media_subscription(&media_request(
            proto::MediaKind::Audio,
            proto::DeliveryTransport::Rtp,
            proto::VideoQuality::Auto,
            "",
        ))
        .unwrap();
    assert_eq!(
        aac_rtp_plan.delivery_transport,
        proto::DeliveryTransport::Rtp
    );
    assert_eq!(aac_rtp_plan.codec.name, "aac");
    let Some(proto::media_data_format::Format::Audio(audio_fmt)) = aac_rtp_plan.format.format
    else {
        panic!("expected audio format on AAC RTP plan");
    };
    assert_eq!(audio_fmt.decoder_config, vec![0x11, 0x88]);

    // 2. G.711 audio must advertise RTP only (forwarded verbatim).
    let g711_state = media_test_state();
    g711_state.webrtc.live().publish_audio(
        source,
        crate::webrtc::audio::AudioFrame {
            codec: crate::webrtc::audio::AudioCodec::G711Ulaw,
            sample_rate_hz: 8_000,
            channel_count: 1,
            timestamp: Some(Duration::from_millis(20)),
            duration: Some(Duration::from_millis(20)),
            received_at: Instant::now(),
            data: bytes::Bytes::from_static(&[0xff; 160]),
        },
    );
    let g711_handler = test_control_handler(g711_state);
    let g711_source = g711_handler
        .initial_capabilities(SessionId::from_u64(0))
        .unwrap()
        .source_sessions
        .into_iter()
        .find(|s| s.source_id == "127.0.0.1")
        .unwrap();
    let g711_variant = g711_source.audio.unwrap().variants.remove(0);
    assert_eq!(
        g711_variant.delivery_transports,
        vec![proto::DeliveryTransport::Rtp as i32]
    );
}

#[test]
fn published_detection_is_persisted_and_retry_is_idempotent() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-published-event-{}",
        rand::random::<u64>()
    ));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let events = EventStore::new(handle.clone(), &directory.join("thumbnails"), 0).unwrap();
    let mut state = media_test_state();
    state.events = Some(events);
    state.catalog = Some(handle.clone());
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(SessionId::from_u64(7), local_test_session());
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);
    let capabilities = handler
        .initial_capabilities(SessionId::from_u64(7))
        .unwrap();
    let source = capabilities
        .source_sessions
        .iter()
        .find(|source| source.source_id == "127.0.0.1")
        .unwrap();
    assert_eq!(
        source
            .event_types
            .iter()
            .map(|event_type| event_type.event_type.as_str())
            .collect::<Vec<_>>(),
        ["person", "vehicle"]
    );
    for event_type in &source.event_types {
        assert_eq!(
            event_type.attachments,
            [proto::EventAttachmentCapability {
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                delivery_channels: vec![
                    proto::DataChannelKind::ReliableData as i32,
                    proto::DataChannelKind::UnreliableData as i32,
                ],
                maximum_count: 1,
                minimum_count: 1,
            }]
        );
    }
    let event = proto::Event {
        event_id: "detector-event-1".to_owned(),
        revision: 1,
        source_id: "127.0.0.1".to_owned(),
        media_kind: Some(proto::MediaKind::Video as i32),
        origin: proto::EventOrigin::Camera as i32,
        event_type: "person".to_owned(),
        start_time: Some(millis_timestamp(12_345)),
        end_time: None,
        confidence: Some(0.91),
        bounding_box: Some(proto::EventBoundingBox {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.4,
        }),
        zone: Some("porch".to_owned()),
        text: Some("Person waiting at the porch".to_owned()),
        payload: Some(prost_types::Struct {
            fields: std::collections::BTreeMap::from([
                (
                    "object_class".to_owned(),
                    prost_types::Value {
                        kind: Some(prost_types::value::Kind::StringValue("person".to_owned())),
                    },
                ),
                (
                    "stream_id".to_owned(),
                    prost_types::Value {
                        kind: Some(prost_types::value::Kind::StringValue("sub".to_owned())),
                    },
                ),
            ]),
        }),
        attachments: Vec::new(),
        source_session_id: Some(camera_source_session_id("127.0.0.1", 0)),
        subscription_id: None,
        canonical_attachment_id: None,
        icon_key: Some("<svg onload=alert(1)>".to_owned()),
        rejected_icon_key: None,
        bounding_box_attachment_id: None,
        image_availability: proto::EventImageAvailability::None as i32,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    let request = proto::Request {
        request_id: 41,
        command: Some(control_request::Command::PublishEvent(
            proto::PublishEvent { event: Some(event) },
        )),
    };
    let subscribe = || {
        handler
            .state
            .event_subscriptions
            .subscribe(
                &handler.state,
                SessionId::from_u64(7),
                proto::SubscribeEvents {
                    subscription_id: "events-1".to_owned(),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    subscribe();
    let first = handler.handle_for_session(SessionId::from_u64(7), request.clone());
    assert!(matches!(
        first.response.result,
        Some(control_response::Result::Ok(proto::Ok { result: None }))
    ));
    assert_eq!(handler.state.event_subscriptions.len(), 0);
    subscribe();
    let retry = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 43,
            ..request
        },
    );
    assert!(matches!(
        retry.response.result,
        Some(control_response::Result::Ok(proto::Ok { result: None }))
    ));
    assert_eq!(handler.state.event_subscriptions.len(), 1);
    assert!(
        handler
            .state
            .access_manager
            .list_audit(10)
            .iter()
            .any(|event| { event.action == "event_publish" && event.result == "success" })
    );

    let stored = handle.event_by_id("detector-event-1").unwrap().unwrap();
    assert_eq!(stored.source, EventSource::KeepPeek);
    assert_eq!(stored.camera_id, "127.0.0.1");
    assert_eq!(stored.stream.as_deref(), Some("sub"));
    assert_eq!(stored.kind, "person");
    assert_eq!(stored.start_time_ms, 12_345);
    assert_eq!(stored.text.as_deref(), Some("Person waiting at the porch"));
    assert_eq!(stored.payload.as_ref().unwrap()["object_class"], "person");
    assert_eq!(stored.confidence, Some(0.91));
    assert_eq!(stored.bbox, Some([0.1, 0.2, 0.3, 0.4]));
    assert_eq!(stored.icon_key, "person");
    assert_eq!(
        stored.rejected_icon_key.as_deref(),
        Some("<svg?onload=alert(1)>")
    );

    drop(handler);
    drop(handle);
    drop(catalog);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn publish_event_accepts_monotonic_revisions_with_object_and_scene() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-publish-event-revisions-{}",
        rand::random::<u64>()
    ));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let events = EventStore::new(handle.clone(), &directory.join("thumbnails"), 0).unwrap();
    let mut state = media_test_state();
    state.events = Some(events);
    state.catalog = Some(handle.clone());
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(SessionId::from_u64(7), local_test_session());
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);
    let base_event =
        |revision: u64, object: proto::EventObject, scene: Option<proto::SceneDescription>| {
            proto::Event {
                event_id: "detector-event-rev-1".to_owned(),
                revision,
                source_id: "127.0.0.1".to_owned(),
                media_kind: Some(proto::MediaKind::Video as i32),
                origin: proto::EventOrigin::Keeppeek as i32,
                event_type: "person".to_owned(),
                start_time: Some(millis_timestamp(20_000)),
                end_time: None,
                confidence: Some(0.92),
                bounding_box: Some(proto::EventBoundingBox {
                    x: 0.1,
                    y: 0.2,
                    width: 0.3,
                    height: 0.5,
                }),
                zone: Some("porch".to_owned()),
                text: None,
                payload: None,
                attachments: Vec::new(),
                source_session_id: Some(camera_source_session_id("127.0.0.1", 0)),
                subscription_id: None,
                canonical_attachment_id: None,
                icon_key: None,
                rejected_icon_key: None,
                bounding_box_attachment_id: None,
                image_availability: proto::EventImageAvailability::None as i32,
                object: Some(object),
                related_objects: Vec::new(),
                scene,
            }
        };
    let send = |request_id: u64, event: proto::Event| {
        handler.handle_for_session(
            SessionId::from_u64(7),
            proto::Request {
                request_id,
                command: Some(control_request::Command::PublishEvent(
                    proto::PublishEvent { event: Some(event) },
                )),
            },
        )
    };

    let rev1_obj = proto::EventObject {
        class_name: "person".to_owned(),
        label: None,
        confidence: Some(0.92),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::NotEvaluated as i32,
            person_id: None,
            name: None,
            match_confidence: None,
            face_box: None,
        })),
    };
    assert!(matches!(
        send(1, base_event(1, rev1_obj, None)).response.result,
        Some(control_response::Result::Ok(_))
    ));

    let rev2_obj = proto::EventObject {
        class_name: "person".to_owned(),
        label: Some("Alice".to_owned()),
        confidence: Some(0.94),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::Known as i32,
            person_id: Some("p-alice".to_owned()),
            name: Some("Alice".to_owned()),
            match_confidence: Some(0.89),
            face_box: Some(proto::EventBoundingBox {
                x: 0.2,
                y: 0.25,
                width: 0.1,
                height: 0.12,
            }),
        })),
    };
    assert!(matches!(
        send(2, base_event(2, rev2_obj.clone(), None))
            .response
            .result,
        Some(control_response::Result::Ok(_))
    ));
    let face_search = {
        let mut query = crate::storage::EventTextSearchQuery::new("alice", "sub", 0, 60_000);
        query.field = Some(crate::storage::EventSearchField::FaceName);
        handle.search_event_text(query).unwrap()
    };
    assert_eq!(face_search.hits.len(), 1);
    assert_eq!(face_search.hits[0].event_id, "detector-event-rev-1");

    let scene = proto::SceneDescription {
        summary: "Alice left a box at the door".to_owned(),
        detail: Some("She placed a cardboard parcel on the porch mat.".to_owned()),
        tags: vec!["delivery".to_owned()],
        model_id: Some("qwen3-vl-2b-instruct".to_owned()),
        generated_at: Some(millis_timestamp(22_000)),
    };
    assert!(matches!(
        send(3, base_event(3, rev2_obj, Some(scene)))
            .response
            .result,
        Some(control_response::Result::Ok(_))
    ));
    let stored = handle.event_by_id("detector-event-rev-1").unwrap().unwrap();
    assert_eq!(stored.revision, 3);
    assert_eq!(
        stored.object.as_ref().and_then(|o| o.label.as_deref()),
        Some("Alice")
    );
    assert_eq!(
        stored.scene.as_ref().map(|s| s.summary.as_str()),
        Some("Alice left a box at the door")
    );
    for term in ["delivery", "box"] {
        let mut query = crate::storage::EventTextSearchQuery::new(term, "sub", 0, 60_000);
        query.field = Some(crate::storage::EventSearchField::Text);
        let hits = handle.search_event_text(query).unwrap();
        assert_eq!(hits.hits.len(), 1);
    }

    // Stale revision with different content must be rejected.
    let stale_obj = proto::EventObject {
        class_name: "person".to_owned(),
        label: None,
        confidence: Some(0.9),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::Unknown as i32,
            person_id: None,
            name: None,
            match_confidence: None,
            face_box: None,
        })),
    };
    assert!(matches!(
        send(4, base_event(2, stale_obj, None)).response.result,
        Some(control_response::Result::Error(_))
    ));

    // Clearing object on rev 4 removes intrinsic object_class / face_name ghost terms.
    let mut cleared = base_event(4, rev1_obj_for_clear(), None);
    cleared.object = None;
    assert!(matches!(
        send(5, cleared).response.result,
        Some(control_response::Result::Ok(_))
    ));
    let mut cleared_face_query =
        crate::storage::EventTextSearchQuery::new("alice", "sub", 0, 60_000);
    cleared_face_query.field = Some(crate::storage::EventSearchField::FaceName);
    assert!(
        handle
            .search_event_text(cleared_face_query)
            .unwrap()
            .hits
            .is_empty()
    );

    // External search terms and intrinsic object terms coexist cleanly.
    handle
        .replace_event_search_terms(
            "detector-event-rev-1",
            vec![crate::storage::EventSearchTerm {
                field: crate::storage::EventSearchField::FaceName,
                value: "Bob".to_owned(),
            }],
        )
        .unwrap();
    let rev5_obj = proto::EventObject {
        class_name: "person".to_owned(),
        label: Some("Alice".to_owned()),
        confidence: Some(0.95),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::Known as i32,
            person_id: Some("p-alice".to_owned()),
            name: Some("Alice".to_owned()),
            match_confidence: Some(0.91),
            face_box: None,
        })),
    };
    assert!(matches!(
        send(6, base_event(5, rev5_obj, None)).response.result,
        Some(control_response::Result::Ok(_))
    ));
    for expected in ["alice", "bob"] {
        let mut query = crate::storage::EventTextSearchQuery::new(expected, "sub", 0, 60_000);
        query.field = Some(crate::storage::EventSearchField::FaceName);
        assert_eq!(handle.search_event_text(query).unwrap().hits.len(), 1);
    }

    // Envelope-only PublishEvent rev > 1 must preserve existing attachments and thumbnail,
    // while stale rev <= stored revision must still fail with 409.
    let mut with_attachment = handle.event_by_id("detector-event-rev-1").unwrap().unwrap();
    with_attachment.id = "attached-event-1".to_owned();
    with_attachment.revision = 1;
    with_attachment.thumbnail_filename = Some("attached-event-1.jpg".to_owned());
    with_attachment.canonical_attachment_id = Some("snap-1".to_owned());
    with_attachment.attachments = vec![crate::storage::metadata::EventAttachment {
        id: "snap-1".to_owned(),
        attachment_type: "snapshot".to_owned(),
        content_type: "image/jpeg".to_owned(),
        byte_len: Some(1234),
        ordinal: 0,
        timestamp_ms: Some(20_000),
        text: None,
    }];
    handle.insert_event(with_attachment).unwrap();
    let mut update_with_att = base_event(2, rev1_obj_for_clear(), None);
    update_with_att.event_id = "attached-event-1".to_owned();
    assert!(matches!(
        send(7, update_with_att).response.result,
        Some(control_response::Result::Ok(_))
    ));
    let preserved = handle.event_by_id("attached-event-1").unwrap().unwrap();
    assert_eq!(preserved.revision, 2);
    assert_eq!(
        preserved.thumbnail_filename.as_deref(),
        Some("attached-event-1.jpg")
    );
    assert_eq!(preserved.canonical_attachment_id.as_deref(), Some("snap-1"));
    assert_eq!(preserved.attachments.len(), 1);
    let mut stale_with_att = base_event(2, rev1_obj_for_clear(), None);
    stale_with_att.event_id = "attached-event-1".to_owned();
    stale_with_att.text = Some("stale overwrite".to_owned());
    assert!(matches!(
        send(70, stale_with_att).response.result,
        Some(control_response::Result::Error(_))
    ));

    // Contradictory PersonDetails and invalid text/tags must be rejected.
    let bad_person = proto::EventObject {
        class_name: "person".to_owned(),
        label: None,
        confidence: Some(0.9),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::Unknown as i32,
            person_id: Some("unexpected".to_owned()),
            name: None,
            match_confidence: None,
            face_box: None,
        })),
    };
    let mut bad_event = base_event(1, bad_person, None);
    bad_event.event_id = "bad-person-event".to_owned();
    assert!(matches!(
        send(8, bad_event).response.result,
        Some(control_response::Result::Error(_))
    ));

    let bad_known = proto::EventObject {
        class_name: "person".to_owned(),
        label: None,
        confidence: Some(0.9),
        bounding_box: None,
        details: Some(proto::event_object::Details::Person(proto::PersonDetails {
            identity_status: proto::PersonIdentityStatus::Known as i32,
            person_id: None,
            name: None,
            match_confidence: None,
            face_box: None,
        })),
    };
    let mut bad_known_event = base_event(1, bad_known, None);
    bad_known_event.event_id = "bad-known-event".to_owned();
    assert!(matches!(
        send(9, bad_known_event).response.result,
        Some(control_response::Result::Error(_))
    ));

    fn rev1_obj_for_clear() -> proto::EventObject {
        proto::EventObject {
            class_name: "person".to_owned(),
            label: None,
            confidence: Some(0.9),
            bounding_box: None,
            details: None,
        }
    }

    drop(handler);
    drop(handle);
    drop(catalog);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn event_publication_and_publish_event_enforce_rate_limits() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-event-rate-limit-{}",
        rand::random::<u64>()
    ));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let events = EventStore::new(handle.clone(), &directory.join("thumbnails"), 0).unwrap();
    let mut state = media_test_state();
    state.events = Some(events);
    state.catalog = Some(handle.clone());
    let session = SessionId::from_u64(19);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session, local_test_session());
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    // Freeze the limiter clock so slow SQLite writes in CI do not refill tokens mid-burst.
    state
        .event_rate_limit
        .set_now_for_tests(Some(Instant::now()));
    let handler = test_control_handler(state);
    let source_session_id = camera_source_session_id("127.0.0.1", 0);

    let publish_req = |req_id: u64, event_id: String| {
        handler.handle_for_session(
            session,
            proto::Request {
                request_id: req_id,
                command: Some(control_request::Command::PublishEvent(
                    proto::PublishEvent {
                        event: Some(proto::Event {
                            event_id,
                            revision: 1,
                            source_id: "127.0.0.1".to_owned(),
                            media_kind: Some(proto::MediaKind::Video as i32),
                            origin: proto::EventOrigin::Keeppeek as i32,
                            event_type: "person".to_owned(),
                            start_time: Some(millis_timestamp(20_000 + req_id as i64)),
                            source_session_id: Some(source_session_id.clone()),
                            ..Default::default()
                        }),
                    },
                )),
            },
        )
    };
    for i in 0..(event_rate_limit::PUBLISH_EVENT_SOURCE_BURST as u64) {
        assert!(matches!(
            publish_req(i + 1, format!("rl-meta-{i}")).response.result,
            Some(control_response::Result::Ok(_))
        ));
    }
    let limited = publish_req(99, "rl-meta-overflow".to_owned());
    assert!(
        matches!(
            limited.response.result,
            Some(control_response::Result::Error(proto::Error { code, .. }))
                if code == proto::ErrorCode::Rejected as i32
        ),
        "expected Rejected error on PublishEvent overflow, got {:?}",
        limited.response.result
    );
    assert_eq!(
        handler
            .state
            .event_rate_limit
            .metrics_snapshot()
            .publish_events_rate_limited,
        1
    );

    let start_req = |req_id: u64, pub_id: String, event_id: String| {
        handler.handle_for_session(
            session,
            proto::Request {
                request_id: req_id,
                command: Some(control_request::Command::EventPublicationCommand(
                    proto::EventPublicationCommand {
                        action: Some(proto::event_publication_command::Action::Start(
                            proto::StartEventPublication {
                                publication_id: pub_id,
                                attachment_channel: proto::DataChannelKind::ReliableData as i32,
                                event: Some(proto::Event {
                                    event_id,
                                    revision: 1,
                                    source_id: "127.0.0.1".to_owned(),
                                    media_kind: Some(proto::MediaKind::Video as i32),
                                    origin: proto::EventOrigin::Keeppeek as i32,
                                    event_type: "person".to_owned(),
                                    start_time: Some(millis_timestamp(30_000 + req_id as i64)),
                                    source_session_id: Some(source_session_id.clone()),
                                    canonical_attachment_id: Some("snap".to_owned()),
                                    image_availability: proto::EventImageAvailability::Available
                                        as i32,
                                    attachments: vec![proto::EventAttachmentDescriptor {
                                        attachment_id: "snap".to_owned(),
                                        attachment_type: "snapshot".to_owned(),
                                        content_type: "image/jpeg".to_owned(),
                                        byte_len: Some(64),
                                        ordinal: 0,
                                        timestamp: Some(millis_timestamp(30_000 + req_id as i64)),
                                        text: None,
                                    }],
                                    ..Default::default()
                                }),
                            },
                        )),
                    },
                )),
            },
        )
    };
    for i in 0..(event_rate_limit::IMAGE_PUBLICATION_SOURCE_BURST as u64) {
        let pub_id = format!("rl-pub-{i}");
        assert!(matches!(
            start_req(200 + i, pub_id.clone(), format!("rl-img-{i}"))
                .response
                .result,
            Some(control_response::Result::Ok(_))
        ));
        // Abort each staged publication to stay under MAXIMUM_PUBLICATIONS_PER_SESSION (4)
        // while still draining the per-camera rate-limit bucket.
        let _ = handler.handle_for_session(
            session,
            proto::Request {
                request_id: 500 + i,
                command: Some(control_request::Command::EventPublicationCommand(
                    proto::EventPublicationCommand {
                        action: Some(proto::event_publication_command::Action::Abort(
                            proto::AbortEventPublication {
                                publication_id: pub_id,
                            },
                        )),
                    },
                )),
            },
        );
    }
    let img_limited = start_req(
        299,
        "rl-pub-overflow".to_owned(),
        "rl-img-overflow".to_owned(),
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) =
        img_limited.response.result
    else {
        panic!("expected RateLimited error on 4th StartEventPublication");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::RateLimited as i32
    );
    assert_eq!(
        handler
            .state
            .event_rate_limit
            .metrics_snapshot()
            .event_publication_rate_limited,
        1
    );

    drop(handler);
    drop(handle);
    drop(catalog);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn event_publication_commits_one_snapshot_and_retries_idempotently() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-event-publication-start-{}",
        rand::random::<u64>()
    ));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let events = EventStore::new(handle.clone(), &directory.join("thumbnails"), 0).unwrap();
    let mut state = media_test_state();
    state.events = Some(events);
    state.catalog = Some(handle.clone());
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(SessionId::from_u64(7), local_test_session());
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::DynamicImage::new_rgb8(2, 2))
        .unwrap();
    let subscription = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 49,
            command: Some(control_request::Command::SubscribeEvents(
                proto::SubscribeEvents {
                    subscription_id: "events-1".to_owned(),
                    attachment_routes: vec![proto::EventAttachmentRoute {
                        attachment_type: "snapshot".to_owned(),
                        content_type: "image/jpeg".to_owned(),
                        channel: proto::DataChannelKind::ReliableData as i32,
                    }],
                    ..Default::default()
                },
            )),
        },
    );
    assert!(matches!(
        subscription.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::SubscriptionResult(
                proto::SubscriptionResult {
                    delivery: Some(proto::subscription_result::Delivery::Events(_)),
                    ..
                }
            ))
        }))
    ));
    assert_eq!(handler.state.event_subscriptions.len(), 1);
    let event = proto::Event {
        event_id: "detector-event-attachment-1".to_owned(),
        revision: 1,
        source_id: "127.0.0.1".to_owned(),
        media_kind: Some(proto::MediaKind::Video as i32),
        origin: proto::EventOrigin::Keeppeek as i32,
        event_type: "person".to_owned(),
        start_time: Some(millis_timestamp(12_345)),
        confidence: Some(0.91),
        bounding_box: Some(proto::EventBoundingBox {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.4,
        }),
        payload: Some(prost_types::Struct {
            fields: std::collections::BTreeMap::from([
                (
                    "object_class".to_owned(),
                    prost_types::Value {
                        kind: Some(prost_types::value::Kind::StringValue("person".to_owned())),
                    },
                ),
                (
                    "stream_id".to_owned(),
                    prost_types::Value {
                        kind: Some(prost_types::value::Kind::StringValue("sub".to_owned())),
                    },
                ),
            ]),
        }),
        attachments: vec![proto::EventAttachmentDescriptor {
            attachment_id: "snapshot-1".to_owned(),
            attachment_type: "snapshot".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: Some(jpeg.len() as u64),
            ordinal: 0,
            timestamp: Some(millis_timestamp(12_345)),
            text: None,
        }],
        source_session_id: Some(camera_source_session_id("127.0.0.1", 0)),
        canonical_attachment_id: Some("snapshot-1".to_owned()),
        bounding_box_attachment_id: Some("snapshot-1".to_owned()),
        image_availability: proto::EventImageAvailability::Available as i32,
        text: Some("Person waiting at the porch".to_owned()),
        ..Default::default()
    };
    let start = proto::StartEventPublication {
        publication_id: "publication-1".to_owned(),
        event: Some(event),
        attachment_channel: proto::DataChannelKind::ReliableData as i32,
    };
    let stale_source_start = start.clone();

    let dispatch = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 51,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        start.clone(),
                    )),
                },
            )),
        },
    );

    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventPublicationState(publication)),
    })) = dispatch.response.result
    else {
        panic!("event publication start must return publication state");
    };
    assert_eq!(
        publication.status,
        proto::EventPublicationStatus::AcceptingAttachments as i32
    );
    assert_eq!(publication.publication_id, "publication-1");
    assert_eq!(publication.event_id, "detector-event-attachment-1");
    assert_eq!(publication.revision, 1);
    assert_eq!(
        publication.attachment_channel,
        proto::DataChannelKind::ReliableData as i32
    );
    assert!(publication.max_attachment_bytes >= 4);
    assert!(publication.max_event_attachment_bytes >= 4);
    assert!(publication.expires_at.is_some());
    assert!(
        handle
            .event_by_id("detector-event-attachment-1")
            .unwrap()
            .is_none()
    );
    assert_eq!(handler.state.event_subscriptions.len(), 1);

    let split = jpeg.len() / 2;
    let attachment_message = |chunk_index: u32, payload: &[u8]| proto::Message {
        message: Some(proto::message::Message::Event(proto::EventMessage {
            message: Some(proto::event_message::Message::Attachment(
                proto::EventAttachmentChunk {
                    context: Some(proto::event_attachment_chunk::Context::PublicationId(
                        "publication-1".to_owned(),
                    )),
                    event_id: "detector-event-attachment-1".to_owned(),
                    revision: 1,
                    attachment_id: "snapshot-1".to_owned(),
                    attachment_type: "snapshot".to_owned(),
                    content_type: "image/jpeg".to_owned(),
                    ordinal: 0,
                    timestamp: Some(millis_timestamp(12_345)),
                    sequence: 1,
                    chunk_index,
                    chunk_count: 2,
                    payload: payload.to_vec(),
                },
            )),
        })),
    };
    handler
        .handle_data_for_session(
            SessionId::from_u64(7),
            proto::DataChannelKind::ReliableData,
            attachment_message(0, &jpeg[..split]),
        )
        .unwrap();
    let incomplete = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 52,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Commit(
                        proto::CommitEventPublication {
                            publication_id: "publication-1".to_owned(),
                            wait_timeout: Some(prost_types::Duration {
                                seconds: 0,
                                nanos: 1_000_000,
                            }),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) =
        incomplete.response.result
    else {
        panic!("incomplete publication must return an error");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::AttachmentsIncomplete as i32
    );
    assert!(
        handle
            .event_by_id("detector-event-attachment-1")
            .unwrap()
            .is_none()
    );

    let dispatch = std::thread::scope(|scope| {
        let commit = scope.spawn(|| {
            handler.handle_for_session(
                SessionId::from_u64(7),
                proto::Request {
                    request_id: 53,
                    command: Some(control_request::Command::EventPublicationCommand(
                        proto::EventPublicationCommand {
                            action: Some(proto::event_publication_command::Action::Commit(
                                proto::CommitEventPublication {
                                    publication_id: "publication-1".to_owned(),
                                    wait_timeout: Some(prost_types::Duration {
                                        seconds: 1,
                                        nanos: 0,
                                    }),
                                },
                            )),
                        },
                    )),
                },
            )
        });
        handler
            .state
            .event_publications
            .wait_until_commit_waiting(SessionId::from_u64(7), "publication-1");
        handler
            .handle_data_for_session(
                SessionId::from_u64(7),
                proto::DataChannelKind::ReliableData,
                attachment_message(1, &jpeg[split..]),
            )
            .unwrap();
        commit.join().unwrap()
    });
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventPublicationState(publication)),
    })) = dispatch.response.result
    else {
        panic!("event publication commit must return publication state");
    };
    assert_eq!(
        publication.status,
        proto::EventPublicationStatus::Committed as i32
    );
    assert_eq!(handler.state.event_subscriptions.len(), 0);
    assert!(
        handler
            .state
            .access_manager
            .list_audit(10)
            .iter()
            .any(|event| event.action == "event_publish" && event.result == "success")
    );

    let dispatch = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 55,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Commit(
                        proto::CommitEventPublication {
                            publication_id: "publication-1".to_owned(),
                            wait_timeout: None,
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventPublicationState(publication)),
    })) = dispatch.response.result
    else {
        panic!("event publication commit must return publication state");
    };
    assert_eq!(
        publication.status,
        proto::EventPublicationStatus::Committed as i32
    );

    handler
        .state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(SessionId::from_u64(8), local_test_session());
    let reconnect_start = handler.handle_for_session(
        SessionId::from_u64(8),
        proto::Request {
            request_id: 56,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        start.clone(),
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        reconnect_start.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::EventPublicationState(
                proto::EventPublicationState { status, revision: 1, .. }
            ))
        })) if status == proto::EventPublicationStatus::AcceptingAttachments as i32
    ));
    handler
        .handle_data_for_session(
            SessionId::from_u64(8),
            proto::DataChannelKind::ReliableData,
            attachment_message(0, &jpeg[..split]),
        )
        .unwrap();
    handler
        .handle_data_for_session(
            SessionId::from_u64(8),
            proto::DataChannelKind::ReliableData,
            attachment_message(1, &jpeg[split..]),
        )
        .unwrap();
    let reconnect_commit = handler.handle_for_session(
        SessionId::from_u64(8),
        proto::Request {
            request_id: 58,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Commit(
                        proto::CommitEventPublication {
                            publication_id: "publication-1".to_owned(),
                            wait_timeout: None,
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        reconnect_commit.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::EventPublicationState(
                proto::EventPublicationState { status, revision: 1, .. }
            ))
        })) if status == proto::EventPublicationStatus::Committed as i32
    ));
    assert_eq!(
        handler.state.event_publications.metrics_snapshot().commits,
        1
    );

    let stored = handle
        .event_by_id("detector-event-attachment-1")
        .unwrap()
        .unwrap();
    assert_eq!(stored.revision, 1);
    assert_eq!(stored.text.as_deref(), Some("Person waiting at the porch"));
    assert_eq!(stored.payload.as_ref().unwrap()["object_class"], "person");
    assert_eq!(stored.attachments.len(), 1);
    assert_eq!(
        stored.canonical_attachment_id.as_deref(),
        Some("snapshot-1")
    );
    let image_path = handler
        .state
        .events
        .as_ref()
        .unwrap()
        .thumbnail_path("127.0.0.1", "detector-event-attachment-1")
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(image_path).unwrap(), jpeg);
    let stored_timeline = query_stored_events(
        &handler.state,
        &handler.state.camera_entries(),
        12_000,
        13_000,
        proto::StoredMediaEventQuery {
            event_types: vec!["person".to_owned()],
            include_attachments: true,
        },
    )
    .unwrap();
    assert_eq!(stored_timeline.len(), 1);
    assert_eq!(
        stored_timeline[0].event.text.as_deref(),
        Some("Person waiting at the porch")
    );
    assert!(matches!(
        stored_timeline[0]
            .event
            .payload
            .as_ref()
            .and_then(|payload| payload.fields.get("object_class"))
            .and_then(|value| value.kind.as_ref()),
        Some(prost_types::value::Kind::StringValue(value)) if value == "person"
    ));
    let stored_attachment = stored_timeline[0].attachment.as_ref().unwrap();
    assert_eq!(stored_attachment.descriptor.id, "snapshot-1");
    assert_eq!(std::fs::read(&stored_attachment.path).unwrap(), jpeg);
    let mut search_query = EventMetadataQuery::new("sub", 12_000, 13_000);
    search_query.event_ids = vec!["detector-event-attachment-1".to_owned()];
    search_query.source_ids = vec!["127.0.0.1".to_owned()];
    search_query.text = Some("person waiting".to_owned());
    let mut hits = EventSearch::new(handle.clone())
        .search_metadata(search_query)
        .unwrap()
        .hits;
    refresh_event_search_image_availability(&handler.state, &mut hits);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].revision, 1);
    assert_eq!(hits[0].text.as_deref(), Some("Person waiting at the porch"));
    assert!(hits[0].image_available);
    assert_eq!(
        hits[0]
            .canonical_attachment
            .as_ref()
            .map(|attachment| attachment.id.as_str()),
        Some("snapshot-1")
    );
    let (_, attachment_messages) = fetch_event_search_media(
        &handler.state,
        proto::FetchEventSearchMedia {
            transfer_id: "published-snapshot".to_owned(),
            objects: vec![proto::EventSearchMediaObject {
                object_id: "snapshot".to_owned(),
                source_id: "127.0.0.1".to_owned(),
                representation: proto::StoredMediaObjectRepresentation::EventAttachment as i32,
                event_id: "detector-event-attachment-1".to_owned(),
                event_revision: 1,
                attachment_id: "snapshot-1".to_owned(),
                ..Default::default()
            }],
            channel: proto::DataChannelKind::ReliableData as i32,
        },
    )
    .unwrap();
    let published_snapshot = attachment_messages
        .iter()
        .find_map(|message| {
            let Some(proto::message::Message::EventSearch(search)) = &message.message.message
            else {
                return None;
            };
            let Some(proto::event_search_message::Message::MediaChunk(chunk)) = &search.message
            else {
                return None;
            };
            Some(chunk.payload.as_slice())
        })
        .unwrap();
    assert_eq!(published_snapshot, jpeg);

    let retry = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 57,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        start.clone(),
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventPublicationState(publication)),
    })) = retry.response.result
    else {
        panic!("event publication start retry must return publication state");
    };
    assert_eq!(
        publication.status,
        proto::EventPublicationStatus::Committed as i32
    );

    let mut stale_start = start.clone();
    stale_start.publication_id = "publication-2".to_owned();
    let stale = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 59,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(stale_start)),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) = stale.response.result
    else {
        panic!("stale publication must return an error");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::RevisionConflict as i32
    );
    assert_eq!(detail.current_revision, Some(1));

    let mut revised_jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut revised_jpeg)
        .encode_image(&image::DynamicImage::new_rgb8(3, 2))
        .unwrap();
    let mut revision_start = start.clone();
    revision_start.publication_id = "publication-revision-2".to_owned();
    let revision_event = revision_start.event.as_mut().unwrap();
    revision_event.revision = 2;
    revision_event.confidence = Some(0.97);
    revision_event.text = Some("Person entered the porch".to_owned());
    revision_event.attachments[0].byte_len = Some(revised_jpeg.len() as u64);
    revision_event.payload.as_mut().unwrap().fields.insert(
        "model_version".to_owned(),
        prost_types::Value {
            kind: Some(prost_types::value::Kind::StringValue("2".to_owned())),
        },
    );
    let started = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 68,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        revision_start,
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        started.response.result,
        Some(control_response::Result::Ok(_))
    ));
    handler
        .handle_data_for_session(
            SessionId::from_u64(7),
            proto::DataChannelKind::ReliableData,
            proto::Message {
                message: Some(proto::message::Message::Event(proto::EventMessage {
                    message: Some(proto::event_message::Message::Attachment(
                        proto::EventAttachmentChunk {
                            context: Some(proto::event_attachment_chunk::Context::PublicationId(
                                "publication-revision-2".to_owned(),
                            )),
                            event_id: "detector-event-attachment-1".to_owned(),
                            revision: 2,
                            attachment_id: "snapshot-1".to_owned(),
                            attachment_type: "snapshot".to_owned(),
                            content_type: "image/jpeg".to_owned(),
                            ordinal: 0,
                            timestamp: Some(millis_timestamp(12_345)),
                            sequence: 1,
                            chunk_index: 0,
                            chunk_count: 1,
                            payload: revised_jpeg.clone(),
                        },
                    )),
                })),
            },
        )
        .unwrap();
    for request_id in [69, 70] {
        let committed = handler.handle_for_session(
            SessionId::from_u64(7),
            proto::Request {
                request_id,
                command: Some(control_request::Command::EventPublicationCommand(
                    proto::EventPublicationCommand {
                        action: Some(proto::event_publication_command::Action::Commit(
                            proto::CommitEventPublication {
                                publication_id: "publication-revision-2".to_owned(),
                                wait_timeout: None,
                            },
                        )),
                    },
                )),
            },
        );
        assert!(matches!(
            committed.response.result,
            Some(control_response::Result::Ok(proto::Ok {
                result: Some(control_ok::Result::EventPublicationState(
                    proto::EventPublicationState { status, revision: 2, .. }
                ))
            })) if status == proto::EventPublicationStatus::Committed as i32
        ));
    }
    let revised = handle
        .event_by_id("detector-event-attachment-1")
        .unwrap()
        .unwrap();
    assert_eq!(revised.revision, 2);
    assert_eq!(revised.confidence, Some(0.97));
    assert_eq!(revised.text.as_deref(), Some("Person entered the porch"));
    assert_eq!(revised.payload.as_ref().unwrap()["model_version"], "2");
    assert!(
        !directory
            .join("thumbnails/detector-event-attachment-1--r1.jpg")
            .exists()
    );
    assert_eq!(
        std::fs::read(directory.join("thumbnails/detector-event-attachment-1--r2.jpg")).unwrap(),
        revised_jpeg
    );

    let mut unknown_source = start.clone();
    unknown_source.publication_id = "reject-source".to_owned();
    unknown_source.event.as_mut().unwrap().source_id = "unknown-camera".to_owned();
    let mut unsupported_type = start.clone();
    unsupported_type.publication_id = "reject-type".to_owned();
    unsupported_type.event.as_mut().unwrap().event_type = "motion".to_owned();
    let mut wrong_channel = start.clone();
    wrong_channel.publication_id = "reject-channel".to_owned();
    wrong_channel.attachment_channel = proto::DataChannelKind::UnreliableData as i32;
    let mut wrong_count = start.clone();
    wrong_count.publication_id = "reject-count".to_owned();
    wrong_count.event.as_mut().unwrap().attachments.clear();
    let mut wrong_metadata = start.clone();
    wrong_metadata.publication_id = "reject-metadata".to_owned();
    wrong_metadata.event.as_mut().unwrap().attachments[0].content_type = "image/png".to_owned();
    let mut oversized = start.clone();
    oversized.publication_id = "reject-size".to_owned();
    oversized.event.as_mut().unwrap().attachments[0].byte_len =
        Some(event_publication::MAXIMUM_ATTACHMENT_BYTES + 1);
    for (request_id, rejected, expected) in [
        (
            60,
            unknown_source,
            proto::EventPublicationErrorCode::SourceNotFound,
        ),
        (
            61,
            unsupported_type,
            proto::EventPublicationErrorCode::EventInvalid,
        ),
        (
            62,
            wrong_channel,
            proto::EventPublicationErrorCode::AttachmentInvalid,
        ),
        (
            63,
            wrong_count,
            proto::EventPublicationErrorCode::AttachmentCountMismatch,
        ),
        (
            64,
            wrong_metadata,
            proto::EventPublicationErrorCode::AttachmentInvalid,
        ),
        (
            65,
            oversized,
            proto::EventPublicationErrorCode::SizeLimitExceeded,
        ),
    ] {
        let rejected = handler.handle_for_session(
            SessionId::from_u64(7),
            proto::Request {
                request_id,
                command: Some(control_request::Command::EventPublicationCommand(
                    proto::EventPublicationCommand {
                        action: Some(proto::event_publication_command::Action::Start(rejected)),
                    },
                )),
            },
        );
        let Some(control_response::Result::Error(proto::Error { details, .. })) =
            rejected.response.result
        else {
            panic!("invalid publication start must return an error");
        };
        let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
        assert_eq!(
            proto::EventPublicationErrorCode::try_from(detail.code),
            Ok(expected)
        );
    }

    handle
        .insert_event(TimelineEvent {
            id: "camera-owned-event".to_owned(),
            revision: 1,
            camera_id: "127.0.0.1".to_owned(),
            stream: Some("sub".to_owned()),
            source: EventSource::Camera,
            kind: "motion".to_owned(),
            start_time_ms: 12_345,
            end_time_ms: None,
            confidence: None,
            bbox: None,
            bbox_attachment_id: None,
            zone: None,
            text: None,
            payload: None,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: "motion".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        })
        .unwrap();
    let mut foreign_revision = start.clone();
    foreign_revision.publication_id = "reject-foreign-revision".to_owned();
    let foreign_event = foreign_revision.event.as_mut().unwrap();
    foreign_event.event_id = "camera-owned-event".to_owned();
    foreign_event.revision = 2;
    let rejected = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 66,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        foreign_revision,
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) =
        rejected.response.result
    else {
        panic!("foreign event revision must return an error");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::RevisionConflict as i32
    );
    assert_eq!(detail.current_revision, Some(1));

    let mut invalid_start = start;
    invalid_start.publication_id = "publication-invalid".to_owned();
    let invalid_event = invalid_start.event.as_mut().unwrap();
    invalid_event.event_id = "detector-event-invalid-image".to_owned();
    invalid_event.attachments[0].byte_len = Some(4);
    let started = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 61,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        invalid_start,
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        started.response.result,
        Some(control_response::Result::Ok(_))
    ));
    handler
        .handle_data_for_session(
            SessionId::from_u64(7),
            proto::DataChannelKind::ReliableData,
            proto::Message {
                message: Some(proto::message::Message::Event(proto::EventMessage {
                    message: Some(proto::event_message::Message::Attachment(
                        proto::EventAttachmentChunk {
                            context: Some(proto::event_attachment_chunk::Context::PublicationId(
                                "publication-invalid".to_owned(),
                            )),
                            event_id: "detector-event-invalid-image".to_owned(),
                            revision: 1,
                            attachment_id: "snapshot-1".to_owned(),
                            attachment_type: "snapshot".to_owned(),
                            content_type: "image/jpeg".to_owned(),
                            ordinal: 0,
                            timestamp: Some(millis_timestamp(12_345)),
                            sequence: 1,
                            chunk_index: 0,
                            chunk_count: 1,
                            payload: vec![0, 1, 2, 3],
                        },
                    )),
                })),
            },
        )
        .unwrap();
    let invalid = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 63,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Commit(
                        proto::CommitEventPublication {
                            publication_id: "publication-invalid".to_owned(),
                            wait_timeout: None,
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) =
        invalid.response.result
    else {
        panic!("invalid publication image must return an error");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::AttachmentInvalid as i32
    );
    assert!(
        handle
            .event_by_id("detector-event-invalid-image")
            .unwrap()
            .is_none()
    );
    let aborted = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 65,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Abort(
                        proto::AbortEventPublication {
                            publication_id: "publication-invalid".to_owned(),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        aborted.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::EventPublicationState(
                proto::EventPublicationState { status, .. }
            ))
        })) if status == proto::EventPublicationStatus::Aborted as i32
    ));
    assert!(
        !directory
            .join("thumbnails/detector-event-invalid-image--r1.jpg")
            .exists()
    );
    handler
        .state
        .webrtc
        .live()
        .reset_camera(IpAddr::V4(Ipv4Addr::LOCALHOST));
    handler.state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let current_source = handler
        .initial_capabilities(SessionId::from_u64(7))
        .unwrap()
        .source_sessions
        .into_iter()
        .find(|source| source.source_id == "127.0.0.1")
        .unwrap();
    assert_eq!(current_source.source_session_id, "camera:127.0.0.1:1");
    let mut stale_source_start = stale_source_start;
    stale_source_start.publication_id = "publication-stale-source".to_owned();
    stale_source_start.event.as_mut().unwrap().event_id = "stale-source-event".to_owned();
    let stale_source = handler.handle_for_session(
        SessionId::from_u64(7),
        proto::Request {
            request_id: 67,
            command: Some(control_request::Command::EventPublicationCommand(
                proto::EventPublicationCommand {
                    action: Some(proto::event_publication_command::Action::Start(
                        stale_source_start,
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Error(proto::Error { details, .. })) =
        stale_source.response.result
    else {
        panic!("stale source session must return an error");
    };
    let detail = proto::EventPublicationError::decode(details[0].value.as_slice()).unwrap();
    assert_eq!(
        detail.code,
        proto::EventPublicationErrorCode::SourceNotFound as i32
    );

    drop(handler);
    drop(handle);
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn media_subscription_rejects_unsupported_requests() {
    let state = media_test_state();
    state.webrtc.live().publish(
        crate::webrtc::Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Main,
        },
        crate::storage::VideoCodec::H264,
        true,
        Instant::now(),
        None,
        bytes::Bytes::from_static(&[0, 0, 0, 1]),
    );
    let handler = test_control_handler(state);
    let cases = [
        (
            media_request(
                proto::MediaKind::Audio,
                proto::DeliveryTransport::Rtp,
                proto::VideoQuality::Auto,
                "",
            ),
            proto::ErrorCode::NotFound,
        ),
        (
            media_request(
                proto::MediaKind::Video,
                proto::DeliveryTransport::Rtp,
                proto::VideoQuality::Auto,
                "missing",
            ),
            proto::ErrorCode::NotFound,
        ),
        (
            media_request(
                proto::MediaKind::Video,
                proto::DeliveryTransport::Rtp,
                proto::VideoQuality::High,
                "main",
            ),
            proto::ErrorCode::InvalidRequest,
        ),
    ];

    for (request, expected_code) in cases {
        let error = handler.resolve_media_subscription(&request).unwrap_err();
        assert_eq!(error.code, expected_code);
    }
}

#[test]
fn stored_timeline_query_emits_indexed_availability_events_and_end_marker() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-stored-query-{}", rand::random::<u64>()));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    handle
        .upsert_recording(crate::storage::CatalogRecording {
            id: "recording-1".to_owned(),
            stream_id: "front-door/sub".to_owned(),
            source_id: Some("127.0.0.1".to_owned()),
            logical_stream_id: Some("sub".to_owned()),
            started_at_ms: 1_000,
            ended_at_ms: Some(3_000),
            path: directory
                .join("recording.mp4")
                .to_string_lossy()
                .into_owned(),
            init_offset: 0,
            init_len: 128,
            finalized: true,
        })
        .unwrap();
    handle
        .insert_fragment(crate::storage::CatalogFragment {
            recording_id: "recording-1".to_owned(),
            sequence: 1,
            start_ms: 1_000,
            duration_ms: 2_000,
            byte_offset: 128,
            byte_len: 512,
            random_access: true,
        })
        .unwrap();
    let event_store = EventStore::new(handle.clone(), &directory.join("thumbnails"), 0).unwrap();
    event_store
        .insert(TimelineEvent {
            id: "motion-1".to_owned(),
            revision: 1,
            camera_id: "127.0.0.1".to_owned(),
            stream: Some("main".to_owned()),
            source: EventSource::Camera,
            kind: "motion".to_owned(),
            start_time_ms: 1_500,
            end_time_ms: Some(1_700),
            confidence: Some(0.8),
            bbox: Some([0.1, 0.2, 0.3, 0.4]),
            bbox_attachment_id: None,
            zone: Some("porch".to_owned()),
            text: None,
            payload: None,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: "motion".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        })
        .unwrap();
    let mut state = media_test_state();
    state.catalog = Some(handle);
    state.events = Some(event_store);
    let handler = test_control_handler(state);

    let dispatch = handler.handle(proto::Request {
        request_id: 91,
        command: Some(control_request::Command::StoredMediaCommand(
            proto::StoredMediaCommand {
                action: Some(stored_media_command::Action::QueryTimeline(
                    proto::QueryStoredMediaTimeline {
                        query_id: "timeline-1".to_owned(),
                        source_ids: vec!["127.0.0.1".to_owned()],
                        start_time: Some(millis_timestamp(0)),
                        end_time: Some(millis_timestamp(5_000)),
                        payload_types: Vec::new(),
                        availability_bucket: None,
                        channel: proto::DataChannelKind::ReliableData as i32,
                        events: Some(proto::StoredMediaEventQuery {
                            event_types: Vec::new(),
                            include_attachments: false,
                        }),
                        ..Default::default()
                    },
                )),
            },
        )),
    });

    assert_eq!(dispatch.response.request_id, 91);
    let Some(control_response::Result::Ok(ok)) = dispatch.response.result else {
        panic!("stored timeline query must succeed");
    };
    let Some(control_ok::Result::StoredMediaQueryDelivery(delivery)) = ok.result else {
        panic!("stored timeline query must return its delivery channel");
    };
    assert_eq!(delivery.query_id, "timeline-1");
    assert_eq!(dispatch.data_messages.len(), 2);
    assert_eq!(
        dispatch.data_messages[0].target,
        DataChannelTarget::Reliable
    );
    let Some(proto::message::Message::StoredMediaQuery(query_message)) =
        &dispatch.data_messages[0].message.message
    else {
        panic!("first stored timeline data message must be a query page");
    };
    let Some(proto::stored_media_query_message::Message::Page(page)) = &query_message.message
    else {
        panic!("first stored timeline data message must be a page");
    };
    assert_eq!(page.sequence, 1);
    assert_eq!(page.availability.len(), 2);
    assert_eq!(page.availability[0].source_id, "127.0.0.1");
    assert_eq!(page.availability[0].stream_id, "main");
    assert_eq!(page.availability[1].source_id, "127.0.0.1");
    assert_eq!(page.availability[1].stream_id, "sub");
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].event_id, "motion-1");
    let Some(proto::message::Message::StoredMediaQuery(query_message)) =
        &dispatch.data_messages[1].message.message
    else {
        panic!("last stored timeline data message must be a query end marker");
    };
    let Some(proto::stored_media_query_message::Message::End(end)) = &query_message.message else {
        panic!("last stored timeline data message must be an end marker");
    };
    assert_eq!(end.page_count, 1);
    assert_eq!(end.attachment_count, 0);

    let mut event_only_query = proto::QueryStoredMediaTimeline {
        query_id: "timeline-events".to_owned(),
        source_ids: vec!["127.0.0.1".to_owned()],
        start_time: Some(millis_timestamp(0)),
        end_time: Some(millis_timestamp(5_000)),
        payload_types: Vec::new(),
        availability_bucket: None,
        channel: proto::DataChannelKind::ReliableData as i32,
        events: Some(proto::StoredMediaEventQuery {
            event_types: Vec::new(),
            include_attachments: false,
        }),
        ..Default::default()
    };
    event_only_query.omit_availability = true;
    let event_only = handler.handle(proto::Request {
        request_id: 92,
        command: Some(control_request::Command::StoredMediaCommand(
            proto::StoredMediaCommand {
                action: Some(stored_media_command::Action::QueryTimeline(
                    event_only_query,
                )),
            },
        )),
    });
    let Some(proto::message::Message::StoredMediaQuery(query_message)) =
        &event_only.data_messages[0].message.message
    else {
        panic!("event-only timeline query must emit a query page");
    };
    let Some(proto::stored_media_query_message::Message::Page(page)) = &query_message.message
    else {
        panic!("event-only timeline query must emit a page");
    };
    assert!(page.availability.is_empty());
    assert_eq!(page.events.len(), 1);

    drop(handler);
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn event_page_tokens_are_signed_and_expire() {
    let state = media_test_state();
    let token = seal_event_page_token_until(
        &state,
        "catalog-cursor".to_owned(),
        unix_time_ms().saturating_add(60_000),
    )
    .unwrap();
    assert_eq!(
        open_event_page_token(&state, &token).unwrap(),
        "catalog-cursor"
    );

    let (payload, signature) = token.split_once('.').unwrap();
    let mut tampered_payload = payload.as_bytes().to_vec();
    tampered_payload[0] = if tampered_payload[0] == b'A' {
        b'B'
    } else {
        b'A'
    };
    let tampered = format!(
        "{}.{}",
        String::from_utf8(tampered_payload).unwrap(),
        signature
    );
    let error = open_event_page_token(&state, &tampered).unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    assert_eq!(error.message, "event search page token is invalid");

    let expired = seal_event_page_token_until(
        &state,
        "catalog-cursor".to_owned(),
        unix_time_ms().saturating_sub(1),
    )
    .unwrap();
    let error = open_event_page_token(&state, &expired).unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Rejected);
    assert_eq!(
        error.message,
        "event search page token expired; restart the query"
    );
}

#[test]
fn event_search_queries_and_fetches_encoded_media_objects() {
    check_event_search_queries_and_fetches_encoded_media_objects(false);
}

#[test]
fn named_event_search_readers_hold_leases_through_cancellation_delivery() {
    check_event_search_queries_and_fetches_encoded_media_objects(true);
}

fn check_event_search_queries_and_fetches_encoded_media_objects(named: bool) {
    let (directory, catalog, manager) = if named {
        let (directory, catalog, manager) =
            crate::storage::volumes::runtime::tests::fixture(2 * 1024 * 1024).unwrap();
        (directory, catalog, Some(manager))
    } else {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-event-search-{}", rand::random::<u64>()));
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        (directory, catalog, None)
    };
    let handle = catalog.handle();
    let started_at = Instant::now();
    let mut writer = manager.as_ref().map_or_else(
        || {
            crate::storage::medium_term::MediumTermWriter::create_with_catalog_identity(
                &directory,
                crate::storage::RecordingStreamIdentity::new(
                    "127.0.0.1",
                    "sub",
                    "archived-front-door",
                ),
                started_at,
                8 * 1024,
                handle.clone(),
            )
            .unwrap()
        },
        |manager| {
            let id = uuid::Uuid::new_v4().to_string();
            let reservation = manager
                .reserve(
                    crate::storage::volumes::VolumeRole::Active,
                    "127.0.0.1",
                    &[],
                    crate::storage::catalog::locations::Object {
                        kind: crate::storage::catalog::locations::Kind::Recording,
                        id: id.clone(),
                    },
                    8192,
                )
                .unwrap()
                .unwrap();
            crate::storage::medium_term::MediumTermWriter::create_with_reservation(
                reservation,
                id,
                crate::storage::RecordingStreamIdentity::new(
                    "127.0.0.1",
                    "sub",
                    "archived-front-door",
                ),
                started_at,
                8192,
                handle.clone(),
            )
            .unwrap()
        },
    );
    let frame_payload = bytes::Bytes::from_static(&[
        0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce, 0x3c,
        0x80, 0, 0, 0, 1, 0x65,
    ]);
    for offset_ms in [0, 1_000] {
        writer
            .append_one(crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(offset_ms),
                timestamp: Some(Duration::from_millis(offset_ms)),
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec: crate::storage::VideoCodec::H264,
                    is_keyframe: true,
                    width: 640,
                    height: 360,
                    data: frame_payload.clone(),
                }),
            })
            .unwrap();
    }
    writer.finalize().unwrap();
    let fragments = handle
        .media_fragments_in_range("archived-front-door/sub", 0, i64::MAX)
        .unwrap();
    let event_time_ms = fragments[0].start_ms + 100;
    handle
        .insert_event(TimelineEvent {
            id: "face-1".to_owned(),
            revision: 1,
            camera_id: "127.0.0.1".to_owned(),
            stream: Some("main".to_owned()),
            source: EventSource::KeepPeek,
            kind: "face".to_owned(),
            start_time_ms: event_time_ms,
            end_time_ms: Some(event_time_ms + 200),
            confidence: Some(0.98),
            bbox: Some([0.1, 0.2, 0.3, 0.4]),
            bbox_attachment_id: Some("thumbnail".to_owned()),
            zone: Some("Porch".to_owned()),
            text: None,
            payload: None,
            attachments: vec![EventAttachment {
                id: "thumbnail".to_owned(),
                attachment_type: "thumbnail".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: None,
                ordinal: 0,
                timestamp_ms: Some(event_time_ms),
                text: None,
            }],
            canonical_attachment_id: Some("thumbnail".to_owned()),
            icon_key: "person".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: Some("face-1.jpg".to_owned()),
            object: None,
            related_objects: Vec::new(),
            scene: None,
        })
        .unwrap();
    handle
        .link_event_keyframe(crate::storage::CatalogEventKeyframeLink {
            event_id: "face-1".to_owned(),
            stream_id: "sub".to_owned(),
            recording_id: fragments[0].recording_id.clone(),
            fragment_sequence: fragments[0].sequence,
        })
        .unwrap();
    let thumbnail_root = directory.join("event-thumbnails");
    std::fs::create_dir_all(&thumbnail_root).unwrap();
    let thumbnail_path = thumbnail_root.join("face-1.jpg");
    std::fs::write(&thumbnail_path, [9_u8, 8, 7]).unwrap();
    let event_store = EventStore::new(handle.clone(), &thumbnail_root, 0).unwrap();

    let mut state = media_test_state();
    state.catalog = Some(handle);
    state.events = Some(event_store);
    let handler = test_control_handler(state);
    let wrong_source = handler.handle(proto::Request {
        request_id: 199,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::ReplaceTerms(
                    proto::ReplaceEventSearchTerms {
                        event_id: "face-1".to_owned(),
                        source_id: "192.0.2.99".to_owned(),
                        terms: vec![proto::EventSearchTerm {
                            field: proto::EventSearchField::FaceName as i32,
                            value: "Mallory".to_owned(),
                        }],
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        wrong_source.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::NotFound as i32
    ));
    let unauthorized_page = handler.handle(proto::Request {
        request_id: 198,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(proto::QueryEvents {
                    query_id: "unauthorized-metadata".to_owned(),
                    search: Some(proto::query_events::Search::Metadata(
                        proto::EventMetadataSearch {
                            source_ids: vec!["192.0.2.99".to_owned()],
                            ..Default::default()
                        },
                    )),
                    stream_id: "main".to_owned(),
                    start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
                    end_time: Some(millis_timestamp(fragments[1].start_ms + 2_000)),
                    page_size: 10,
                    channel: proto::DataChannelKind::ReliableData as i32,
                    ..Default::default()
                })),
            },
        )),
    });
    assert!(matches!(
        unauthorized_page.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::NotFound as i32
    ));
    let invalid_confidence = handler.handle(proto::Request {
        request_id: 197,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(proto::QueryEvents {
                    query_id: "invalid-confidence".to_owned(),
                    search: Some(proto::query_events::Search::Metadata(
                        proto::EventMetadataSearch {
                            minimum_confidence: Some(f64::NAN),
                            ..Default::default()
                        },
                    )),
                    stream_id: "main".to_owned(),
                    start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
                    end_time: Some(millis_timestamp(fragments[1].start_ms + 2_000)),
                    page_size: 10,
                    channel: proto::DataChannelKind::ReliableData as i32,
                    ..Default::default()
                })),
            },
        )),
    });
    assert!(matches!(
        invalid_confidence.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::InvalidRequest as i32
    ));
    let event_type_mutation = handler.handle(proto::Request {
        request_id: 200,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::ReplaceTerms(
                    proto::ReplaceEventSearchTerms {
                        event_id: "face-1".to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        terms: vec![proto::EventSearchTerm {
                            field: proto::EventSearchField::EventType as i32,
                            value: "vehicle".to_owned(),
                        }],
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        event_type_mutation.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::InvalidRequest as i32
    ));
    let replace = handler.handle(proto::Request {
        request_id: 201,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::ReplaceTerms(
                    proto::ReplaceEventSearchTerms {
                        event_id: "face-1".to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        terms: vec![
                            proto::EventSearchTerm {
                                field: proto::EventSearchField::FaceName as i32,
                                value: "Alice Example".to_owned(),
                            },
                            proto::EventSearchTerm {
                                field: proto::EventSearchField::Text as i32,
                                value: "Front porch visitor".to_owned(),
                            },
                        ],
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        replace.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::EventSearchMutation(_))
        }))
    ));

    let metadata = handler.handle(proto::Request {
        request_id: 202,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(proto::QueryEvents {
                    query_id: "metadata-query-1".to_owned(),
                    workflow: None,
                    search: Some(proto::query_events::Search::Metadata(
                        proto::EventMetadataSearch {
                            event_ids: Vec::new(),
                            source_ids: vec!["127.0.0.1".to_owned()],
                            event_types: vec!["face".to_owned()],
                            origins: vec![proto::EventOrigin::Keeppeek as i32],
                            zones: vec!["porch".to_owned()],
                            minimum_confidence: Some(0.95),
                            image: proto::EventImageFilter::WithImage as i32,
                            text: Some("ali".to_owned()),
                            include_preview_keyframes: true,
                            confidence_bands: Vec::new(),
                            include_missing_zone: false,
                        },
                    )),
                    source_id: None,
                    stream_id: "main".to_owned(),
                    start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
                    end_time: Some(millis_timestamp(fragments[1].start_ms + 2_000)),
                    preview_before: None,
                    preview_after: None,
                    page_size: 10,
                    offset: 0,
                    channel: proto::DataChannelKind::ReliableData as i32,
                    page_token: String::new(),
                })),
            },
        )),
    });
    let Some(proto::message::Message::EventSearch(metadata_message)) =
        &metadata.data_messages[0].message.message
    else {
        panic!("metadata search must emit an event-search result");
    };
    let Some(proto::event_search_message::Message::Result(metadata_result)) =
        &metadata_message.message
    else {
        panic!("metadata search must emit a result first");
    };
    let metadata_hit = metadata_result.hit.as_ref().unwrap();
    assert_eq!(metadata_hit.event_id, "face-1");
    assert_eq!(metadata_hit.origin, proto::EventOrigin::Keeppeek as i32);
    assert_eq!(metadata_hit.confidence, Some(0.98));
    assert_eq!(metadata_hit.zone.as_deref(), Some("Porch"));
    assert_eq!(metadata_hit.text.as_deref(), Some("Front porch visitor"));
    assert!(metadata_hit.has_image_attachment);
    assert_eq!(
        metadata_hit.bounding_box.as_ref().map(|bbox| bbox.width),
        Some(0.3)
    );

    let embedding = proto::EventSearchEmbedding {
        model_id: "vision-embedding".to_owned(),
        values: vec![1.0, 0.0, 0.0],
        ..Default::default()
    };
    let set_embedding = handler.handle(proto::Request {
        request_id: 203,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::SetEmbedding(
                    proto::SetEventSearchEmbedding {
                        event_id: "face-1".to_owned(),
                        embedding: Some(embedding.clone()),
                        source_id: "127.0.0.1".to_owned(),
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        set_embedding.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::EventSearchMutation(_))
        }))
    ));

    let query = handler.handle(proto::Request {
        request_id: 205,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(proto::QueryEvents {
                    query_id: "event-query-1".to_owned(),
                    workflow: None,
                    search: Some(proto::query_events::Search::Text(proto::EventTextSearch {
                        query: "ali".to_owned(),
                        field: Some(proto::EventSearchField::FaceName as i32),
                    })),
                    source_id: Some("127.0.0.1".to_owned()),
                    stream_id: "main".to_owned(),
                    start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
                    end_time: Some(millis_timestamp(
                        fragments[1]
                            .start_ms
                            .saturating_add(i64::try_from(fragments[1].duration_ms).unwrap()),
                    )),
                    preview_before: Some(millis_duration(500)),
                    preview_after: Some(millis_duration(1_500)),
                    page_size: 10,
                    offset: 0,
                    channel: proto::DataChannelKind::ReliableData as i32,
                    page_token: String::new(),
                })),
            },
        )),
    });
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventSearchDelivery(delivery)),
    })) = query.response.result
    else {
        panic!("event search query must return delivery metadata");
    };
    assert_eq!(delivery.query_id, "event-query-1");
    assert_eq!(query.data_messages.len(), 2);
    let Some(proto::message::Message::EventSearch(search_message)) =
        &query.data_messages[0].message.message
    else {
        panic!("event search result must use its binary message family");
    };
    let Some(proto::event_search_message::Message::Result(result)) = &search_message.message else {
        panic!("first event search message must contain a result");
    };
    let hit = result.hit.as_ref().unwrap();
    assert_eq!(hit.event_id, "face-1");
    assert_eq!(hit.keyframes.len(), 1);
    assert_eq!(hit.keyframes[0].source_id, "127.0.0.1");
    assert_eq!(hit.keyframes[0].stream_id, "main");

    let semantic = handler.handle(proto::Request {
        request_id: 207,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(proto::QueryEvents {
                    query_id: "semantic-query-1".to_owned(),
                    workflow: None,
                    search: Some(proto::query_events::Search::Semantic(
                        proto::EventSemanticSearch {
                            embedding: Some(embedding),
                        },
                    )),
                    source_id: Some("127.0.0.1".to_owned()),
                    stream_id: "main".to_owned(),
                    start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
                    end_time: Some(millis_timestamp(fragments[1].start_ms + 2_000)),
                    preview_before: None,
                    preview_after: None,
                    page_size: 10,
                    offset: 0,
                    channel: proto::DataChannelKind::ReliableData as i32,
                    page_token: String::new(),
                })),
            },
        )),
    });
    assert_eq!(semantic.data_messages.len(), 2);

    let versioned_embedding = proto::EventSearchEmbedding {
        model_id: "vision-embedding".to_owned(),
        model_version: "v2".to_owned(),
        producer_id: "cv-service".to_owned(),
        values: vec![1.0, 0.0, 0.0],
        ..Default::default()
    };
    let set_v2 = handler.handle(proto::Request {
        request_id: 2071,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::SetEmbedding(
                    proto::SetEventSearchEmbedding {
                        event_id: "face-1".to_owned(),
                        embedding: Some(versioned_embedding.clone()),
                        source_id: "127.0.0.1".to_owned(),
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        set_v2.response.result,
        Some(control_response::Result::Ok(_))
    ));

    let advanced_request = proto::QueryEvents {
        query_id: "advanced-query-1".to_owned(),
        workflow: None,
        search: Some(proto::query_events::Search::Advanced(
            proto::EventAdvancedSearch {
                expression_version: 1,
                expression: Some(proto::EventSearchExpression {
                    node: Some(proto::event_search_expression::Node::Predicate(
                        proto::EventSearchPredicate {
                            kind: Some(proto::event_search_predicate::Kind::EventTypes(
                                proto::EventStringListPredicate {
                                    values: vec!["face".to_owned()],
                                },
                            )),
                        },
                    )),
                }),
                semantic: Some(proto::EventSemanticRanking {
                    embedding: Some(versioned_embedding),
                    minimum_score: Some(0.5),
                }),
                include_preview_keyframes: false,
            },
        )),
        source_id: None,
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(fragments[0].start_ms - 1_000)),
        end_time: Some(millis_timestamp(fragments[1].start_ms + 2_000)),
        preview_before: None,
        preview_after: None,
        page_size: 10,
        offset: 0,
        channel: proto::DataChannelKind::ReliableData as i32,
        page_token: String::new(),
    };
    let admin_advanced = handler.handle(proto::Request {
        request_id: 2072,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::Query(
                    advanced_request.clone(),
                )),
            },
        )),
    });
    let Some(proto::message::Message::EventSearch(proto::EventSearchMessage {
        message: Some(proto::event_search_message::Message::QueryEnd(admin_end)),
    })) = admin_advanced
        .data_messages
        .last()
        .and_then(|msg| msg.message.message.as_ref())
    else {
        panic!("advanced search must emit a terminal QueryEnd message");
    };
    assert!(admin_end.normalized_summary.contains("face"));
    let sem_summary = admin_end.semantic.as_ref().unwrap();
    assert_eq!(sem_summary.model_id, "vision-embedding");
    assert_eq!(sem_summary.model_version, "v2");
    assert_eq!(sem_summary.producer_id, "cv-service");
    assert_eq!(sem_summary.dimensions, 3);
    assert!(admin_end.diagnostics.is_some());

    let (_, user_messages) = query_events(
        &handler.state,
        advanced_request.clone(),
        &crate::access::CameraAccess::unrestricted(),
        None,
        event_search::EventSearchQueryPrincipal {
            is_admin: false,
            policy_revision: 0,
            workflow_actor: Some("user-1".to_owned()),
        },
        None,
    )
    .unwrap();
    let Some(proto::message::Message::EventSearch(proto::EventSearchMessage {
        message: Some(proto::event_search_message::Message::QueryEnd(user_end)),
    })) = user_messages
        .last()
        .and_then(|msg| msg.message.message.as_ref())
    else {
        panic!("non-admin advanced search must emit a terminal QueryEnd message");
    };
    assert!(user_end.diagnostics.is_none());
    assert!(user_end.semantic.is_some());

    // Allow workflow AST predicates for authenticated non-local callers when
    // QueryEvents.workflow is absent.
    let mut wf_only_request = advanced_request.clone();
    wf_only_request.query_id = "advanced-workflow-no-context".to_owned();
    wf_only_request.search = Some(proto::query_events::Search::Advanced(
        proto::EventAdvancedSearch {
            expression_version: 1,
            expression: Some(proto::EventSearchExpression {
                node: Some(proto::event_search_expression::Node::Predicate(
                    proto::EventSearchPredicate {
                        kind: Some(proto::event_search_predicate::Kind::Workflow(
                            proto::EventWorkflowPredicate::Reviewed as i32,
                        )),
                    },
                )),
            }),
            semantic: None,
            include_preview_keyframes: false,
        },
    ));
    let (_, wf_only_messages) = query_events(
        &handler.state,
        wf_only_request,
        &crate::access::CameraAccess::unrestricted(),
        None,
        event_search::EventSearchQueryPrincipal {
            is_admin: false,
            policy_revision: 0,
            workflow_actor: Some("user-1".to_owned()),
        },
        None,
    )
    .unwrap();
    assert_eq!(wf_only_messages.len(), 1);

    let delete_v2 = handler.handle(proto::Request {
        request_id: 2073,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::DeleteEmbedding(
                    proto::DeleteEventSearchEmbedding {
                        source_id: "127.0.0.1".to_owned(),
                        event_id: "face-1".to_owned(),
                        model_id: "vision-embedding".to_owned(),
                        model_version: "v2".to_owned(),
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        delete_v2.response.result,
        Some(control_response::Result::Ok(_))
    ));
    let (_, post_delete_messages) = query_events(
        &handler.state,
        advanced_request,
        &crate::access::CameraAccess::unrestricted(),
        None,
        event_search::EventSearchQueryPrincipal {
            is_admin: true,
            policy_revision: 0,
            workflow_actor: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(post_delete_messages.len(), 1);

    let keyframe = &hit.keyframes[0];
    let objects: Vec<proto::EventSearchMediaObject> = [
        (
            "keyframe",
            proto::StoredMediaObjectRepresentation::EncodedKeyframe,
        ),
        (
            "initialization",
            proto::StoredMediaObjectRepresentation::Fmp4Initialization,
        ),
        ("gop", proto::StoredMediaObjectRepresentation::Fmp4Gop),
    ]
    .into_iter()
    .map(
        |(object_id, representation)| proto::EventSearchMediaObject {
            object_id: object_id.to_owned(),
            source_id: keyframe.source_id.clone(),
            stream_id: keyframe.stream_id.clone(),
            recording_id: keyframe.recording_id.clone(),
            fragment_sequence: keyframe.fragment_sequence,
            representation: representation as i32,
            event_id: String::new(),
            event_revision: 0,
            attachment_id: String::new(),
        },
    )
    .collect();
    let fetch = handler.handle(proto::Request {
        request_id: 209,
        command: Some(control_request::Command::EventSearchCommand(
            proto::EventSearchCommand {
                action: Some(event_search_command::Action::FetchMedia(
                    proto::FetchEventSearchMedia {
                        transfer_id: "event-media-1".to_owned(),
                        objects: objects.clone(),
                        channel: proto::DataChannelKind::ReliableData as i32,
                    },
                )),
            },
        )),
    });
    let Some(control_response::Result::Ok(proto::Ok {
        result: Some(control_ok::Result::EventSearchMediaDelivery(media_delivery)),
    })) = fetch.response.result
    else {
        panic!("event search media fetch must return delivery metadata");
    };
    assert_eq!(media_delivery.object_count, 3);
    let chunks = fetch
        .data_messages
        .iter()
        .filter_map(|message| {
            let Some(proto::message::Message::EventSearch(search)) = &message.message.message
            else {
                return None;
            };
            let Some(proto::event_search_message::Message::MediaChunk(chunk)) = &search.message
            else {
                return None;
            };
            Some(chunk)
        })
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 3);
    let keyframe_chunk = chunks
        .iter()
        .find(|chunk| chunk.object_id == "keyframe")
        .unwrap();
    let initialization_chunk = chunks
        .iter()
        .find(|chunk| chunk.object_id == "initialization")
        .unwrap();
    let gop_chunk = chunks
        .iter()
        .find(|chunk| chunk.object_id == "gop")
        .unwrap();
    assert_eq!(chunks[0].object_id, "initialization");
    assert_eq!(keyframe_chunk.content_type, "video/h264; format=avcc");
    assert_eq!(keyframe_chunk.payload, frame_payload.as_ref());
    assert_eq!(keyframe_chunk.codec, "avc1.42001F");
    assert_eq!((keyframe_chunk.width, keyframe_chunk.height), (64, 96));
    assert_eq!(keyframe_chunk.nal_length_size, 4);
    assert!(!keyframe_chunk.decoder_config.is_empty());
    assert_eq!(&initialization_chunk.payload[4..8], b"ftyp");
    assert_eq!(&gop_chunk.payload[4..8], b"moof");
    assert_eq!(gop_chunk.recording_id, keyframe.recording_id);
    assert_eq!(gop_chunk.fragment_sequence, keyframe.fragment_sequence);
    assert!(matches!(
        fetch.data_messages.last().unwrap().message.message,
        Some(proto::message::Message::EventSearch(
            proto::EventSearchMessage {
                message: Some(proto::event_search_message::Message::MediaEnd(_))
            }
        ))
    ));

    let attachment_object = proto::EventSearchMediaObject {
        object_id: "canonical".to_owned(),
        source_id: "127.0.0.1".to_owned(),
        stream_id: String::new(),
        recording_id: String::new(),
        fragment_sequence: 0,
        representation: proto::StoredMediaObjectRepresentation::EventAttachment as i32,
        event_id: "face-1".to_owned(),
        event_revision: 1,
        attachment_id: "thumbnail".to_owned(),
    };
    let attachment_request = proto::FetchEventSearchMedia {
        transfer_id: "event-attachment".to_owned(),
        objects: vec![attachment_object],
        channel: proto::DataChannelKind::ReliableData as i32,
    };
    let (_, attachment_messages) =
        fetch_event_search_media(&handler.state, attachment_request.clone()).unwrap();
    let attachment_chunk = attachment_messages
        .iter()
        .find_map(|message| {
            let Some(proto::message::Message::EventSearch(search)) = &message.message.message
            else {
                return None;
            };
            let Some(proto::event_search_message::Message::MediaChunk(chunk)) = &search.message
            else {
                return None;
            };
            Some(chunk)
        })
        .unwrap();
    assert_eq!(attachment_chunk.payload, [9, 8, 7]);
    assert_eq!(attachment_chunk.event_id, "face-1");
    assert_eq!(attachment_chunk.event_revision, 1);
    assert_eq!(attachment_chunk.attachment_id, "thumbnail");

    let mut stale_request = attachment_request.clone();
    stale_request.transfer_id = "event-attachment-stale".to_owned();
    stale_request.objects[0].event_revision = 2;
    let stale = fetch_event_search_media(&handler.state, stale_request).unwrap_err();
    assert_eq!(stale.code, proto::ErrorCode::Rejected);
    assert_eq!(stale.message, "event attachment revision is stale");

    std::fs::remove_file(&thumbnail_path).unwrap();
    let mut availability_query = EventMetadataQuery::new(
        "main",
        event_time_ms.saturating_sub(1),
        event_time_ms.saturating_add(1_000),
    );
    availability_query.event_ids = vec!["face-1".to_owned()];
    let mut availability_hits = EventSearch::new(handler.state.catalog.as_ref().unwrap().clone())
        .search_metadata(availability_query.clone())
        .unwrap()
        .hits;
    refresh_event_search_image_availability(&handler.state, &mut availability_hits);
    assert!(!availability_hits[0].image_available);
    let unavailable =
        fetch_event_search_media(&handler.state, attachment_request.clone()).unwrap_err();
    assert_eq!(unavailable.code, proto::ErrorCode::Unavailable);
    assert_eq!(
        unavailable.message,
        "canonical event attachment is unavailable"
    );
    std::fs::write(&thumbnail_path, [9_u8, 8, 7]).unwrap();
    let mut availability_hits = EventSearch::new(handler.state.catalog.as_ref().unwrap().clone())
        .search_metadata(availability_query)
        .unwrap()
        .hits;
    refresh_event_search_image_availability(&handler.state, &mut availability_hits);
    assert!(availability_hits[0].image_available);
    let (_, retried) = fetch_event_search_media(&handler.state, attachment_request).unwrap();
    assert!(retried.iter().any(|message| matches!(
        message.message.message,
        Some(proto::message::Message::EventSearch(
            proto::EventSearchMessage {
                message: Some(proto::event_search_message::Message::MediaEnd(_))
            }
        ))
    )));

    let cancelled = AtomicBool::new(false);
    let mut cancelled_messages = Vec::new();
    stream_event_search_media(
        &handler.state,
        &proto::FetchEventSearchMedia {
            transfer_id: "event-media-cancelled".to_owned(),
            objects,
            channel: proto::DataChannelKind::ReliableData as i32,
        },
        &cancelled,
        |message| {
            // Both legacy and named recording paths stay pinned during delivery.
            assert!(
                handler
                    .state
                    .catalog
                    .as_ref()
                    .unwrap()
                    .reader_leases()
                    .conflicts(&fragments[0].recording_id, &fragments[0].path)
                    .unwrap()
            );
            cancelled_messages.push(message);
            cancelled.store(true, Ordering::Release);
            Ok(())
        },
    )
    .unwrap();
    assert!(
        !handler
            .state
            .catalog
            .as_ref()
            .unwrap()
            .reader_leases()
            .conflicts(&fragments[0].recording_id, &fragments[0].path)
            .unwrap()
    );
    assert_eq!(cancelled_messages.len(), 1);
    assert!(matches!(
        cancelled_messages[0].message.message,
        Some(proto::message::Message::EventSearch(
            proto::EventSearchMessage {
                message: Some(proto::event_search_message::Message::MediaChunk(_))
            }
        ))
    ));

    drop(handler);
    catalog.shutdown();
    drop(manager);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn event_search_tasks_are_bounded_per_session() {
    let state = ServerState::empty();
    let session_id = SessionId::from_u64(91);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let mut tokens = Vec::new();
    for index in 0..MAX_EVENT_SEARCH_TASKS_PER_SESSION {
        tokens.push(
            register_event_search_task(&state, session_id, &format!("event-search-query:{index}"))
                .unwrap(),
        );
    }
    let error =
        register_event_search_task(&state, session_id, "event-search-query:overflow").unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Rejected);
    for (index, token) in tokens.iter().enumerate() {
        cancel_event_search_task(&state, session_id, &format!("event-search-query:{index}"));
        assert!(token.load(Ordering::Acquire));
    }
    let cancelled_error =
        register_event_search_task(&state, session_id, "event-search-query:0").unwrap_err();
    assert_eq!(cancelled_error.code, proto::ErrorCode::Rejected);
    for (index, token) in tokens.iter().enumerate() {
        finish_event_search_task(
            &state,
            session_id,
            &format!("event-search-query:{index}"),
            token,
        );
    }
    let reused = register_event_search_task(&state, session_id, "event-search-query:0").unwrap();
    finish_event_search_task(&state, session_id, "event-search-query:0", &reused);

    let disconnected =
        register_event_search_task(&state, session_id, "event-search-media:disconnect").unwrap();
    test_control_handler(state.clone()).session_closed(session_id);
    assert!(disconnected.load(Ordering::Acquire));
    finish_event_search_task(
        &state,
        session_id,
        "event-search-media:disconnect",
        &disconnected,
    );
}

#[test]
fn camera_discovery_cancel_is_scoped_to_session() {
    let state = ServerState::empty();
    let owner = SessionId::from_u64(92);
    let other = SessionId::from_u64(93);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(owner, local_test_session());
    let owner_task = state
        .camera_discovery_tasks
        .start(owner, "shared-discovery")
        .unwrap();
    let other_task = state
        .camera_discovery_tasks
        .start(other, "shared-discovery")
        .unwrap();

    let response = test_control_handler(state).handle_for_session(
        owner,
        proto::Request {
            request_id: 92,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::CancelDiscovery(
                        proto::CancelCameraDiscovery {
                            discovery_id: "shared-discovery".to_owned(),
                        },
                    )),
                },
            )),
        },
    );

    assert!(matches!(
        response.response.result,
        Some(control_response::Result::Ok(proto::Ok {
            result: Some(control_ok::Result::CameraDiscoveryResult(
                proto::CameraDiscoveryResult {
                    cancelled: true,
                    ..
                }
            ))
        }))
    ));
    assert!(owner_task.is_cancelled());
    assert!(!other_task.is_cancelled());
}

#[test]
fn camera_discovery_disconnect_cancels_only_owned_tasks() {
    let state = ServerState::empty();
    let owner = SessionId::from_u64(94);
    let other = SessionId::from_u64(95);
    {
        let mut sessions = state.api_session_owners.lock().unwrap();
        sessions.insert(owner, local_test_session());
        sessions.insert(other, local_test_session());
    }
    let owner_task = state
        .camera_discovery_tasks
        .start(owner, "shared-discovery")
        .unwrap();
    let other_task = state
        .camera_discovery_tasks
        .start(other, "shared-discovery")
        .unwrap();

    test_control_handler(state.clone()).session_closed(owner);

    assert!(owner_task.is_cancelled());
    assert!(!other_task.is_cancelled());
    assert!(
        state
            .camera_discovery_tasks
            .snapshot(owner, "shared-discovery")
            .is_err()
    );
    assert!(
        state
            .camera_discovery_tasks
            .snapshot(other, "shared-discovery")
            .is_ok()
    );
}

#[test]
fn missing_stored_media_cursor_state_returns_not_found() {
    let state = ServerState::empty();

    let error = stored_media_cursor_state(&state, SessionId::from_u64(1), "closed-during-refill")
        .unwrap_err();

    assert_eq!(error.code, proto::ErrorCode::NotFound);
    assert_eq!(error._http_status, 404);
}

#[test]
fn stored_media_cursor_opens_seeks_updates_and_releases_demand() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-stored-cursor-{}", rand::random::<u64>()));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let started_at = Instant::now();
    let mut writer = crate::storage::medium_term::MediumTermWriter::create_with_catalog_identity(
        &directory,
        crate::storage::RecordingStreamIdentity::new("127.0.0.1", "sub", "front-door"),
        started_at,
        8 * 1024,
        handle.clone(),
    )
    .unwrap();
    let frame_payload = bytes::Bytes::from_static(&[
        0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce, 0x3c,
        0x80, 0, 0, 0, 1, 0x65,
    ]);
    for offset_ms in [0, 1_000] {
        writer
            .append_one(crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(offset_ms),
                timestamp: Some(Duration::from_millis(offset_ms)),
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec: crate::storage::VideoCodec::H264,
                    is_keyframe: true,
                    width: 640,
                    height: 360,
                    data: frame_payload.clone(),
                }),
            })
            .unwrap();
    }
    writer.finalize().unwrap();
    let fragments = handle
        .media_fragments_in_range("front-door/sub", 0, i64::MAX)
        .unwrap();
    assert_eq!(fragments.len(), 2);
    let mut state = media_test_state();
    state.catalog = Some(handle);
    let open_time = fragments[0].start_ms + 100;
    let end_time = fragments[1]
        .start_ms
        .saturating_add(i64::try_from(fragments[1].duration_ms).unwrap());
    let (_, paused_playback_state, paused_playback_messages) = open_stored_media(
        &state,
        proto::OpenStoredMedia {
            recorded_audio_preview: None,
            stored_media_id: "paused-prebuffer".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            timestamp: Some(millis_timestamp(open_time)),
            end_time: Some(millis_timestamp(end_time)),
            mode: proto::StoredMediaMode::Playback as i32,
            playing: false,
            playback_rate: 1.0,
            media_channel: proto::DataChannelKind::ReliableData as i32,
            data_payload_routes: Vec::new(),
            max_buffer_duration: Some(millis_duration(3_000)),
        },
    )
    .unwrap();
    assert!(!paused_playback_state.playing);
    assert_eq!(
        paused_playback_messages
            .iter()
            .filter(|message| {
                matches!(
                    &message.message.message,
                    Some(proto::message::Message::StoredMedia(message))
                        if matches!(
                            message.message,
                            Some(proto::stored_media_message::Message::Fragment(_))
                        )
                )
            })
            .count(),
        2
    );
    let session_id = SessionId::from_u64(77);
    let foreign_session_id = SessionId::from_u64(78);
    let disconnect_session_id = SessionId::from_u64(79);
    state.api_session_owners.lock().unwrap().extend([
        (session_id, local_test_session()),
        (foreign_session_id, local_test_session()),
        (disconnect_session_id, local_test_session()),
    ]);
    let handler = test_control_handler(state.clone());
    let cursor_id = "review-1";

    let open = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 101,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Open(proto::OpenStoredMedia {
                        recorded_audio_preview: None,
                        stored_media_id: cursor_id.to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        stream_id: "main".to_owned(),
                        timestamp: Some(millis_timestamp(open_time)),
                        end_time: Some(millis_timestamp(end_time)),
                        mode: proto::StoredMediaMode::Scrub as i32,
                        playing: false,
                        playback_rate: 1.0,
                        media_channel: proto::DataChannelKind::ReliableData as i32,
                        data_payload_routes: Vec::new(),
                        max_buffer_duration: Some(millis_duration(500)),
                    })),
                },
            )),
        },
    );

    let Some(control_response::Result::Ok(ok)) = &open.response.result else {
        panic!(
            "indexed stored media open must succeed: {:?}",
            open.response.result
        );
    };
    let Some(control_ok::Result::StoredMediaState(open_state)) = &ok.result else {
        panic!("stored media open must return cursor state");
    };
    assert_eq!(open_state.generation, 1);
    assert_eq!(open_state.status, proto::StoredMediaStatus::Active as i32);
    assert!(
        open_state
            .delivery
            .as_ref()
            .is_some_and(|delivery| delivery.content_type == "video/h264; format=avcc")
    );
    assert_eq!(open_state.mode, proto::StoredMediaMode::Scrub as i32);
    assert!(!open_state.playing);
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 1);
    assert_eq!(open.data_messages.len(), 1);
    let Some(proto::message::Message::StoredMedia(open_message)) =
        &open.data_messages[0].message.message
    else {
        panic!("stored media scrub must emit a stored-media message");
    };
    let Some(proto::stored_media_message::Message::KeyFrame(open_keyframe)) = &open_message.message
    else {
        panic!("stored media scrub must emit one keyframe");
    };
    assert_eq!(open_keyframe.stored_media_id, cursor_id);
    assert_eq!(open_keyframe.generation, 1);
    let configuration = open_keyframe
        .configuration
        .as_ref()
        .expect("stored keyframe must include decoder configuration");
    assert!(
        configuration
            .codec
            .as_ref()
            .is_some_and(|codec| codec.name.eq_ignore_ascii_case("avc1.42001f"))
    );
    let Some(proto::media_data_format::Format::Video(video)) = configuration
        .format
        .as_ref()
        .and_then(|format| format.format.as_ref())
    else {
        panic!("stored keyframe must include a video format");
    };
    assert!(video.width > 0);
    assert!(video.height > 0);
    assert!(!video.decoder_config.is_empty());
    let frame = open_keyframe
        .frame
        .as_ref()
        .expect("stored keyframe must include its encoded frame");
    assert!(frame.key_frame);
    assert_eq!(frame.fragment_count, 1);
    assert!(!frame.payload.is_empty());
    assert!(open.notifications.is_empty());

    let duplicate = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 109,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Open(proto::OpenStoredMedia {
                        recorded_audio_preview: None,
                        stored_media_id: cursor_id.to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        stream_id: "main".to_owned(),
                        timestamp: Some(millis_timestamp(open_time)),
                        end_time: Some(millis_timestamp(end_time)),
                        mode: proto::StoredMediaMode::Scrub as i32,
                        playing: false,
                        playback_rate: 1.0,
                        media_channel: proto::DataChannelKind::ReliableData as i32,
                        data_payload_routes: Vec::new(),
                        max_buffer_duration: Some(millis_duration(500)),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        duplicate.response.result,
        Some(control_response::Result::Error(proto::Error { code, .. }))
            if code == proto::ErrorCode::Rejected as i32
    ));
    assert!(duplicate.data_messages.is_empty());
    assert!(duplicate.notifications.is_empty());
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 1);

    let foreign_close = handler.handle_for_session(
        foreign_session_id,
        proto::Request {
            request_id: 110,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Close(
                        proto::CloseStoredMedia {
                            stored_media_id: cursor_id.to_owned(),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        foreign_close.response.result,
        Some(control_response::Result::Error(proto::Error { code, .. }))
            if code == proto::ErrorCode::NotFound as i32
    ));
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 1);

    let start_playback = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 102,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::SetPlayback(
                        proto::SetStoredMediaPlayback {
                            recorded_audio_preview: None,
                            stored_media_id: cursor_id.to_owned(),
                            playing: Some(true),
                            playback_rate: Some(1.0),
                            mode: Some(proto::StoredMediaMode::Playback as i32),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = start_playback.response.result else {
        panic!("stored media playback transition must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(playback_state)) = ok.result else {
        panic!("stored media playback transition must return cursor state");
    };
    assert_eq!(playback_state.stored_media_id, cursor_id);
    assert_eq!(playback_state.generation, 1);
    assert_eq!(playback_state.mode, proto::StoredMediaMode::Playback as i32);
    assert!(playback_state.playing);
    assert!(start_playback.data_messages.iter().all(|message| {
        matches!(
            &message.message.message,
            Some(proto::message::Message::StoredMedia(message))
                if matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Initialization(initialization))
                        if initialization.generation == 1
                ) || matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Fragment(fragment))
                        if fragment.generation == 1
                )
        )
    }));

    let refill = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 103,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Refill(
                        proto::RefillStoredMedia {
                            stored_media_id: cursor_id.to_owned(),
                            playback_time: Some(millis_timestamp(open_time + 600)),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = refill.response.result else {
        panic!("stored media refill must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(refill_state)) = ok.result else {
        panic!("stored media refill must return cursor state");
    };
    assert_eq!(refill_state.generation, 1);
    assert_eq!(refill_state.status, proto::StoredMediaStatus::Ended as i32);
    assert!(refill.data_messages.iter().all(|message| {
        matches!(
            &message.message.message,
            Some(proto::message::Message::StoredMedia(message))
                if matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Initialization(initialization))
                        if initialization.generation == 1
                ) || matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Fragment(fragment))
                        if fragment.generation == 1
                )
        )
    }));
    assert!(matches!(
        refill.notifications.as_slice(),
        [proto::Notification {
            event: Some(proto::notification::Event::StoredMediaState(state))
        }] if state.status == proto::StoredMediaStatus::Ended as i32
    ));

    let start_scrub = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 104,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::SetPlayback(
                        proto::SetStoredMediaPlayback {
                            recorded_audio_preview: None,
                            stored_media_id: cursor_id.to_owned(),
                            playing: Some(false),
                            playback_rate: None,
                            mode: Some(proto::StoredMediaMode::Scrub as i32),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = start_scrub.response.result else {
        panic!("stored media scrub transition must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(scrub_state)) = ok.result else {
        panic!("stored media scrub transition must return cursor state");
    };
    assert_eq!(scrub_state.generation, 1);
    assert_eq!(scrub_state.mode, proto::StoredMediaMode::Scrub as i32);
    assert!(!scrub_state.playing);
    assert!(start_scrub.data_messages.is_empty());

    let seek = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 105,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Seek(proto::SeekStoredMedia {
                        stored_media_id: cursor_id.to_owned(),
                        timestamp: Some(millis_timestamp(fragments[1].start_ms + 100)),
                    })),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = seek.response.result else {
        panic!("stored media seek must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(seek_state)) = ok.result else {
        panic!("stored media seek must return cursor state");
    };
    assert_eq!(seek_state.generation, 2);
    assert_eq!(seek_state.mode, proto::StoredMediaMode::Scrub as i32);
    assert_eq!(seek_state.stored_media_id, cursor_id);
    assert_eq!(seek.data_messages.len(), 1);
    assert!(matches!(
        &seek.data_messages[0].message.message,
        Some(proto::message::Message::StoredMedia(message))
            if matches!(
                &message.message,
                Some(proto::stored_media_message::Message::KeyFrame(keyframe))
                    if keyframe.generation == 2
                        && keyframe.stored_media_id == cursor_id
            )
    ));

    let resume = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 106,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::SetPlayback(
                        proto::SetStoredMediaPlayback {
                            recorded_audio_preview: None,
                            stored_media_id: cursor_id.to_owned(),
                            playing: Some(true),
                            playback_rate: Some(1.0),
                            mode: Some(proto::StoredMediaMode::Playback as i32),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = resume.response.result else {
        panic!("stored media resume must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(resume_state)) = ok.result else {
        panic!("stored media resume must return cursor state");
    };
    assert_eq!(resume_state.stored_media_id, cursor_id);
    assert_eq!(resume_state.generation, 2);
    assert_eq!(resume_state.mode, proto::StoredMediaMode::Playback as i32);
    assert!(resume_state.playing);
    assert!(resume.data_messages.iter().all(|message| {
        matches!(
            &message.message.message,
            Some(proto::message::Message::StoredMedia(message))
                if matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Initialization(initialization))
                        if initialization.generation == 2
                ) || matches!(
                    &message.message,
                    Some(proto::stored_media_message::Message::Fragment(fragment))
                        if fragment.generation == 2
                )
        )
    }));

    let update = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 107,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::SetPlayback(
                        proto::SetStoredMediaPlayback {
                            recorded_audio_preview: None,
                            stored_media_id: cursor_id.to_owned(),
                            playing: Some(false),
                            playback_rate: Some(2.0),
                            mode: None,
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = update.response.result else {
        panic!("stored media playback update must succeed");
    };
    let Some(control_ok::Result::StoredMediaState(update_state)) = ok.result else {
        panic!("stored media playback update must return cursor state");
    };
    assert!(!update_state.playing);
    assert_eq!(update_state.playback_rate, 2.0);

    let close = handler.handle_for_session(
        session_id,
        proto::Request {
            request_id: 108,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Close(
                        proto::CloseStoredMedia {
                            stored_media_id: cursor_id.to_owned(),
                        },
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(ok)) = close.response.result else {
        panic!("stored media close must succeed");
    };
    assert!(ok.result.is_none());
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 0);

    let disconnect_open = handler.handle_for_session(
        disconnect_session_id,
        proto::Request {
            request_id: 111,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Open(proto::OpenStoredMedia {
                        recorded_audio_preview: None,
                        stored_media_id: "disconnect-review".to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        stream_id: "main".to_owned(),
                        timestamp: Some(millis_timestamp(open_time)),
                        end_time: Some(millis_timestamp(end_time)),
                        mode: proto::StoredMediaMode::Scrub as i32,
                        playing: false,
                        playback_rate: 1.0,
                        media_channel: proto::DataChannelKind::ReliableData as i32,
                        data_payload_routes: Vec::new(),
                        max_buffer_duration: Some(millis_duration(500)),
                    })),
                },
            )),
        },
    );
    assert!(matches!(
        disconnect_open.response.result,
        Some(control_response::Result::Ok(_))
    ));
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 1);

    handler.session_closed(disconnect_session_id);
    assert_eq!(state.recording_demand.viewer_count("front-door/sub"), 0);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(disconnect_session_id, local_test_session());

    let close_after_disconnect = handler.handle_for_session(
        disconnect_session_id,
        proto::Request {
            request_id: 112,
            command: Some(control_request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(stored_media_command::Action::Close(
                        proto::CloseStoredMedia {
                            stored_media_id: "disconnect-review".to_owned(),
                        },
                    )),
                },
            )),
        },
    );
    assert!(matches!(
        close_after_disconnect.response.result,
        Some(control_response::Result::Error(proto::Error { code, .. }))
            if code == proto::ErrorCode::NotFound as i32
    ));

    drop((handler, state));
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn export_job_runs_reports_gaps_and_downloads_verified_file() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-export-job-{}", rand::random::<u64>()));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    let started_at = Instant::now();
    let mut writer = crate::storage::medium_term::MediumTermWriter::create_with_catalog(
        &directory,
        "front-door/sub",
        started_at,
        8 * 1_024,
        handle.clone(),
    )
    .unwrap();
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mut source = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
    let (track_id, timescale, width, height, sps, pps, sample_count) = {
        let (&track_id, track) = source
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(mp4::MediaType::H264))
            .unwrap();
        (
            track_id,
            track.timescale(),
            u32::from(track.width()),
            u32::from(track.height()),
            track.sequence_parameter_set().unwrap().to_vec(),
            track.picture_parameter_set().unwrap().to_vec(),
            track.sample_count(),
        )
    };
    let mut elapsed = Duration::ZERO;
    let mut found_keyframe = false;
    for sample_id in 1..=sample_count {
        let sample = source.read_sample(track_id, sample_id).unwrap().unwrap();
        if !found_keyframe {
            if !sample.is_sync {
                continue;
            }
            found_keyframe = true;
        }
        let mut payload = Vec::with_capacity(sample.bytes.len() + sps.len() + pps.len() + 8);
        if sample.is_sync {
            for parameter_set in [&sps, &pps] {
                payload
                    .extend_from_slice(&u32::try_from(parameter_set.len()).unwrap().to_be_bytes());
                payload.extend_from_slice(parameter_set);
            }
        }
        payload.extend_from_slice(&sample.bytes);
        writer
            .append_one(crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: started_at + elapsed,
                timestamp: Some(elapsed),
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec: crate::storage::VideoCodec::H264,
                    is_keyframe: sample.is_sync,
                    width,
                    height,
                    data: payload.into(),
                }),
            })
            .unwrap();
        let sample_nanos =
            u128::from(sample.duration).saturating_mul(1_000_000_000) / u128::from(timescale);
        elapsed = elapsed.saturating_add(Duration::from_nanos(
            u64::try_from(sample_nanos).unwrap_or(u64::MAX).max(1),
        ));
        if elapsed >= Duration::from_secs(2) {
            break;
        }
    }
    assert!(found_keyframe && elapsed >= Duration::from_millis(900));
    writer.finalize().unwrap();
    let fragments = handle
        .media_fragments_in_range("front-door/sub", 0, i64::MAX)
        .unwrap();
    let start_ms = fragments[0].start_ms;
    let end_ms = fragments
        .last()
        .map(|fragment| {
            fragment
                .start_ms
                .saturating_add(i64::try_from(fragment.duration_ms).unwrap())
        })
        .unwrap();
    let event_store =
        EventStore::new(handle.clone(), &directory.join("event-thumbnails"), 0).unwrap();
    event_store
        .insert(TimelineEvent {
            id: "export-event".to_owned(),
            revision: 1,
            camera_id: "127.0.0.1".to_owned(),
            stream: Some("main".to_owned()),
            source: EventSource::KeepPeek,
            kind: "person".to_owned(),
            start_time_ms: start_ms,
            end_time_ms: Some(end_ms),
            confidence: Some(0.9),
            bbox: None,
            bbox_attachment_id: None,
            zone: None,
            text: None,
            payload: None,
            attachments: vec![EventAttachment {
                id: "snapshot-hero".to_owned(),
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: None,
                ordinal: 0,
                timestamp_ms: Some(start_ms),
                text: None,
            }],
            canonical_attachment_id: Some("snapshot-hero".to_owned()),
            icon_key: "person".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        })
        .unwrap();
    let mut export_event = event_store.event_by_id("export-event").unwrap().unwrap();
    export_event.revision = 2;
    event_store.insert(export_event).unwrap();
    handle
        .mutate_event_bookmark(
            "reviewer",
            false,
            crate::storage::catalog::workflow::BookmarkChange {
                key: crate::storage::catalog::workflow::EventKey {
                    source_id: "127.0.0.1".to_owned(),
                    event_id: "export-event".to_owned(),
                },
                expected_revision: 0,
                active: true,
                note: "Export this evidence".to_owned(),
            },
        )
        .unwrap();
    let mut state = media_test_state();
    state.catalog = Some(handle);
    state.events = Some(event_store);
    state.storage_config.long_term_path = directory.join("export-root");
    let handler = test_control_handler(state.clone());

    let create = handler.handle(proto::Request {
        request_id: 121,
        command: Some(control_request::Command::ExportCommand(
            proto::ExportCommand {
                action: Some(proto::export_command::Action::Create(
                    proto::CreateExportJob {
                        job_id: "export-ready".to_owned(),
                        source_id: "127.0.0.1".to_owned(),
                        stream_id: "main".to_owned(),
                        start_time: Some(millis_timestamp(start_ms)),
                        end_time: Some(millis_timestamp(end_ms)),
                        allow_partial: false,
                        burn_in_timestamp: false,
                        guest_range_preparation: None,
                        event_seed: Some(proto::EventExportSeed {
                            event_id: "export-event".to_owned(),
                            bookmark_revision: None,
                            revision: 2,
                            canonical_attachment: Some(proto::EventAttachmentDescriptor {
                                attachment_id: "snapshot-hero".to_owned(),
                                attachment_type: "snapshot".to_owned(),
                                content_type: "image/jpeg".to_owned(),
                                byte_len: None,
                                ordinal: 0,
                                timestamp: Some(millis_timestamp(start_ms)),
                                text: None,
                            }),
                            icon_key: Some("person".to_owned()),
                            image_availability: proto::EventImageAvailability::Unavailable as i32,
                        }),
                        timelapse: None,
                    },
                )),
            },
        )),
    });
    let Some(control_response::Result::Ok(ok)) = create.response.result else {
        panic!("export creation must succeed");
    };
    let Some(control_ok::Result::ExportJob(created)) = ok.result else {
        panic!("export creation must return a job");
    };
    let seed = created.event_seed.as_ref().unwrap();
    assert_eq!(seed.event_id, "export-event");
    assert_eq!(seed.revision, 2);
    assert_eq!(seed.bookmark_revision, Some(1));
    state
        .catalog
        .as_ref()
        .unwrap()
        .mutate_event_bookmark(
            "reviewer",
            false,
            crate::storage::catalog::workflow::BookmarkChange {
                key: crate::storage::catalog::workflow::EventKey {
                    source_id: "127.0.0.1".to_owned(),
                    event_id: "export-event".to_owned(),
                },
                expected_revision: 1,
                active: false,
                note: "Export this evidence".to_owned(),
            },
        )
        .unwrap();
    assert_eq!(
        created.event_seed.as_ref().unwrap().bookmark_revision,
        Some(1)
    );
    assert_eq!(
        seed.canonical_attachment
            .as_ref()
            .map(|attachment| attachment.attachment_id.as_str()),
        Some("snapshot-hero")
    );
    assert_eq!(
        seed.image_availability,
        proto::EventImageAvailability::Unavailable as i32
    );
    let mut stale_request = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get("export-ready")
        .unwrap()
        .request
        .clone();
    stale_request.job_id = "export-stale-event".to_owned();
    stale_request.event_seed.as_mut().unwrap().revision = 1;
    let stale = create_export_job(&state, "local-administrator", stale_request).unwrap_err();
    assert_eq!(stale.code, proto::ErrorCode::Rejected);
    assert_eq!(stale.message, "export event revision is stale");
    assert_eq!(created.status, proto::ExportJobStatus::Running as i32);

    let deadline = Instant::now() + Duration::from_secs(2);
    let ready = loop {
        let response = handler.handle(proto::Request {
            request_id: 123,
            command: Some(control_request::Command::ExportCommand(
                proto::ExportCommand {
                    action: Some(proto::export_command::Action::Get(proto::GetExportJob {
                        job_id: "export-ready".to_owned(),
                    })),
                },
            )),
        });
        let Some(control_response::Result::Ok(ok)) = response.response.result else {
            panic!("export get must succeed");
        };
        let Some(control_ok::Result::ExportJob(job)) = ok.result else {
            panic!("export get must return a job");
        };
        if job.status == proto::ExportJobStatus::Ready as i32 {
            break job;
        }
        assert!(Instant::now() < deadline, "export did not become ready");
        std::thread::yield_now();
    };
    assert_eq!(ready.progress_per_mille, 1_000);
    assert!(ready.bytes_written > 0);
    assert_eq!(ready.sha256.as_deref().map(str::len), Some(64));
    assert!(ready.expires_at.is_some());
    assert_eq!(
        ready.file_name.as_deref(),
        Some(export_file_name("Front Door", start_ms, end_ms).as_str())
    );

    let download = handler.handle(proto::Request {
        request_id: 125,
        command: Some(control_request::Command::ExportCommand(
            proto::ExportCommand {
                action: Some(proto::export_command::Action::Download(
                    proto::DownloadExport {
                        job_id: "export-ready".to_owned(),
                        channel: proto::DataChannelKind::ReliableData as i32,
                        artifact: 0,
                    },
                )),
            },
        )),
    });
    let Some(control_response::Result::Ok(ok)) = download.response.result else {
        panic!("export download must succeed");
    };
    let Some(control_ok::Result::ExportDownload(delivery)) = ok.result else {
        panic!("export download must return delivery metadata");
    };
    assert_eq!(
        usize::try_from(delivery.chunk_count).unwrap(),
        download.data_messages.len()
    );
    let mut bytes = Vec::new();
    for message in download.data_messages {
        assert_eq!(message.group, "export:export-ready");
        let Some(proto::message::Message::Export(export)) = message.message.message else {
            panic!("export download must use export data messages");
        };
        let Some(proto::export_message::Message::FileChunk(chunk)) = export.message else {
            panic!("export data message must carry a file chunk");
        };
        bytes.extend_from_slice(&chunk.payload);
    }
    assert_eq!(u64::try_from(bytes.len()).unwrap(), ready.bytes_written);
    assert_eq!(
        encode_lower_hex(Sha256::digest(&bytes)),
        ready.sha256.unwrap()
    );
    let downloaded = directory.join("downloaded-export.mp4");
    std::fs::write(&downloaded, bytes).unwrap();
    assert!(mp4::read_mp4(File::open(&downloaded).unwrap()).is_ok());
    assert_independent_player_accepts(&downloaded);

    let artifact_path = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get("export-ready")
        .and_then(|record| record.path.clone())
        .unwrap();
    std::fs::write(&artifact_path, b"tampered export").unwrap();
    let tampered = handler.handle(proto::Request {
        request_id: 126,
        command: Some(control_request::Command::ExportCommand(
            proto::ExportCommand {
                action: Some(proto::export_command::Action::Download(
                    proto::DownloadExport {
                        job_id: "export-ready".to_owned(),
                        channel: proto::DataChannelKind::ReliableData as i32,
                        artifact: 0,
                    },
                )),
            },
        )),
    });
    assert!(matches!(
        tampered.response.result,
        Some(control_response::Result::Error(proto::Error { code, .. }))
            if code == proto::ErrorCode::Unavailable as i32
    ));
    assert!(!artifact_path.exists());
    assert_eq!(
        state
            .export_jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get("export-ready")
            .unwrap()
            .job
            .status,
        proto::ExportJobStatus::Failed as i32
    );

    let partial = create_export_job(
        &state,
        "local-administrator",
        proto::CreateExportJob {
            job_id: "export-partial".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(start_ms)),
            end_time: Some(millis_timestamp(end_ms + 2_000)),
            allow_partial: false,
            burn_in_timestamp: false,
            guest_range_preparation: None,
            event_seed: None,
            timelapse: None,
        },
    )
    .unwrap();
    assert_eq!(partial.status, proto::ExportJobStatus::Partial as i32);
    assert_eq!(partial.missing_ranges.len(), 1);

    let failed = create_export_job(
        &state,
        "local-administrator",
        proto::CreateExportJob {
            job_id: "export-burn-in".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(start_ms)),
            end_time: Some(millis_timestamp(end_ms)),
            allow_partial: false,
            burn_in_timestamp: true,
            guest_range_preparation: None,
            event_seed: None,
            timelapse: None,
        },
    )
    .unwrap();
    assert_eq!(failed.status, proto::ExportJobStatus::Failed as i32);
    assert!(!failed.retryable);
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|error| error.contains("re-encoding"))
    );

    drop(handler);
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn export_range_is_limited_to_two_minutes_and_named_for_the_camera() {
    assert_eq!(
        export_file_name(" Front / Dør ", 0, 120_000),
        "Front-Dør_1970-01-01T00-00-00-000Z_to_1970-01-01T00-02-00-000Z.mp4"
    );
    assert_eq!(
        export_file_name("///", 0, 1),
        "camera_1970-01-01T00-00-00-000Z_to_1970-01-01T00-00-00-001Z.mp4"
    );

    let directory = std::env::temp_dir().join(format!(
        "keeppeek-export-duration-{}",
        rand::random::<u64>()
    ));
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let mut state = media_test_state();
    state.catalog = Some(catalog.handle());
    let allowed = create_export_job(
        &state,
        "local-administrator",
        proto::CreateExportJob {
            job_id: "export-two-minutes".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(0)),
            end_time: Some(millis_timestamp(120_000)),
            allow_partial: false,
            burn_in_timestamp: false,
            guest_range_preparation: None,
            event_seed: None,
            timelapse: None,
        },
    )
    .unwrap();
    assert_eq!(allowed.status, proto::ExportJobStatus::Partial as i32);

    let error = create_export_job(
        &state,
        "local-administrator",
        proto::CreateExportJob {
            job_id: "export-too-long".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(0)),
            end_time: Some(millis_timestamp(120_001)),
            allow_partial: false,
            burn_in_timestamp: false,
            guest_range_preparation: None,
            event_seed: None,
            timelapse: None,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    assert_eq!(error.message, "export range exceeds 2 minutes");

    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

pub(super) fn active_export_fixture(
    state: &ServerState,
    request: &proto::CreateExportJob,
) -> ExportJobRecord {
    let camera = state.camera(&request.source_id).unwrap();
    let stream = recording_stream(&camera, &request.stream_id);
    let now_ms = i64::try_from(unix_time_ms()).unwrap();
    ExportJobRecord {
        recording_stream_id: Some(recording_stream_id(&camera, &request.stream_id)),
        requester_id: "owner".to_owned(),
        artifact_id: "active-attempt".to_owned(),
        source_identity: None,
        owner_key: None,
        media_proof: None,
        request: request.clone(),
        job: proto::ExportJob {
            recorded_audio: Some(recorded_audio::configured(&camera, stream).unwrap()),
            job_id: request.job_id.clone(),
            source_id: request.source_id.clone(),
            stream_id: request.stream_id.clone(),
            requested_start_time: request.start_time,
            requested_end_time: request.end_time,
            status: proto::ExportJobStatus::Running as i32,
            progress_per_mille: 100,
            ..Default::default()
        },
        path: None,
        cancel: Arc::new(AtomicBool::new(false)),
        created_at_ms: now_ms,
        started_at_ms: Some(now_ms),
        updated_at_ms: now_ms,
        completed_at_ms: None,
        downloaded_at_ms: None,
    }
}

fn seeded_running_export() -> (ServerState, proto::CreateExportJob) {
    let mut state = media_test_state();
    state.catalog = None;
    let request = proto::CreateExportJob {
        job_id: "active-export".to_owned(),
        source_id: "127.0.0.1".to_owned(),
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(1_000)),
        end_time: Some(millis_timestamp(2_000)),
        allow_partial: false,
        burn_in_timestamp: false,
        guest_range_preparation: None,
        event_seed: None,
        timelapse: None,
    };
    let active = active_export_fixture(&state, &request);
    state
        .export_jobs
        .lock()
        .unwrap()
        .insert(request.job_id.clone(), active);
    (state, request)
}

#[test]
fn export_active_duplicates_are_requester_scoped_and_option_exact() {
    let (state, request) = seeded_running_export();
    let mut duplicate = request;
    duplicate.job_id = "new-client-id".to_owned();
    let reused = create_export_job(&state, "owner", duplicate.clone()).unwrap();
    assert_eq!(reused.job_id, "active-export");

    duplicate.allow_partial = true;
    let different_options = create_export_job(&state, "owner", duplicate.clone()).unwrap_err();
    assert_eq!(different_options.code, proto::ErrorCode::Unavailable);
    duplicate.allow_partial = false;
    let different_requester = create_export_job(&state, "other", duplicate).unwrap_err();
    assert_eq!(different_requester.code, proto::ErrorCode::Unavailable);
    assert_eq!(
        export_job(&state, "other", "active-export")
            .unwrap_err()
            .code,
        proto::ErrorCode::NotFound
    );
    assert_eq!(export_jobs(&state, "owner").len(), 1);
    assert!(export_jobs(&state, "other").is_empty());
    assert_eq!(
        download_export(
            &state,
            "other",
            proto::DownloadExport {
                job_id: "active-export".to_owned(),
                channel: proto::DataChannelKind::ReliableData as i32,
                artifact: 0,
            },
        )
        .unwrap_err()
        .code,
        proto::ErrorCode::NotFound
    );
    assert!(validate_export_job_id("../recordings").is_err());
    assert!(validate_export_job_id("safe-export_1.2").is_ok());
}

#[test]
fn a_bounded_guest_job_does_not_reuse_an_unbounded_running_export() {
    let (state, mut duplicate) = seeded_running_export();
    duplicate.job_id = "bounded-candidate".to_owned();
    duplicate.guest_range_preparation = Some(true);
    let bounded = create_export_job(&state, "owner", duplicate.clone()).unwrap_err();
    assert_eq!(bounded.code, proto::ErrorCode::Unavailable);
    duplicate.guest_range_preparation = Some(false);
    assert_eq!(
        create_export_job(&state, "owner", duplicate)
            .unwrap()
            .job_id,
        "active-export"
    );
}

#[test]
fn ready_export_is_blocked_when_privacy_activates() {
    use chrono::{Datelike, Timelike};

    let state = media_test_state();
    let now = chrono::Utc::now();
    let minute = i32::try_from(now.time().hour()).unwrap() * 60
        + i32::try_from(now.time().minute()).unwrap();
    let start = (minute + 1_439) % 1_440;
    let end = (minute + 2) % 1_440;
    let weekday = u8::try_from(now.weekday().number_from_monday()).unwrap();
    let previous_weekday = if weekday == 1 { 7 } else { weekday - 1 };
    let mut weekdays = vec![weekday];
    if start > end {
        weekdays.push(previous_weekday);
    }
    state
        .privacy
        .replace_schedules(BTreeMap::from([(
            "127.0.0.1".to_owned(),
            crate::privacy::PrivacySchedule {
                enabled: true,
                timezone: "UTC".to_owned(),
                windows: vec![crate::privacy::PrivacyWindow {
                    weekdays,
                    start: format!("{:02}:{:02}", start / 60, start % 60),
                    end: format!("{:02}:{:02}", end / 60, end % 60),
                }],
                temporary_override: None,
                keep_camera_connected: true,
            },
        )]))
        .unwrap();
    let request = proto::CreateExportJob {
        job_id: "private-ready-export".to_owned(),
        source_id: "127.0.0.1".to_owned(),
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(1_000)),
        end_time: Some(millis_timestamp(2_000)),
        allow_partial: false,
        burn_in_timestamp: false,
        guest_range_preparation: None,
        event_seed: None,
        timelapse: None,
    };
    let now_ms = i64::try_from(unix_time_ms()).unwrap();
    state.export_jobs.lock().unwrap().insert(
        request.job_id.clone(),
        ExportJobRecord {
            recording_stream_id: None,
            requester_id: "owner".to_owned(),
            artifact_id: "private-ready-artifact".to_owned(),
            source_identity: None,
            owner_key: None,
            media_proof: None,
            request: request.clone(),
            job: proto::ExportJob {
                recorded_audio: None,
                job_id: request.job_id.clone(),
                source_id: request.source_id.clone(),
                stream_id: request.stream_id.clone(),
                requested_start_time: request.start_time,
                requested_end_time: request.end_time,
                aligned_start_time: None,
                status: proto::ExportJobStatus::Ready as i32,
                progress_per_mille: 1_000,
                bytes_written: 7,
                estimated_bytes: Some(7),
                file_name: Some("evidence.mp4".to_owned()),
                sha256: Some("deadbeef".to_owned()),
                expires_at: Some(millis_timestamp(now_ms + 60_000)),
                missing_ranges: Vec::new(),
                error: None,
                retryable: false,
                burn_in_timestamp: false,
                event_seed: None,
                timelapse: None,
            },
            path: Some(PathBuf::from("private-ready-export.mp4")),
            cancel: Arc::new(AtomicBool::new(false)),
            created_at_ms: now_ms,
            started_at_ms: Some(now_ms),
            updated_at_ms: now_ms,
            completed_at_ms: Some(now_ms),
            downloaded_at_ms: None,
        },
    );
    let error = download_export(
        &state,
        "owner",
        proto::DownloadExport {
            job_id: request.job_id,
            channel: proto::DataChannelKind::ReliableData as i32,
            artifact: 0,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Rejected);
    assert!(error.message.contains("privacy is active"));
}

#[test]
fn export_monitor_terminalizes_stall_and_worker_panic() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-export-monitor-{}", rand::random::<u64>()));
    let mut state = media_test_state();
    state.storage_config.long_term_path = directory.clone();
    let now_ms = i64::try_from(unix_time_ms()).unwrap();
    let insert_running = |state: &ServerState, job_id: &str| {
        let request = proto::CreateExportJob {
            job_id: job_id.to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "main".to_owned(),
            start_time: Some(millis_timestamp(1_000)),
            end_time: Some(millis_timestamp(2_000)),
            allow_partial: false,
            burn_in_timestamp: false,
            guest_range_preparation: None,
            event_seed: None,
            timelapse: None,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let artifact_id = Uuid::new_v4().simple().to_string();
        state.export_jobs.lock().unwrap().insert(
            job_id.to_owned(),
            ExportJobRecord {
                recording_stream_id: None,
                requester_id: "owner".to_owned(),
                artifact_id: artifact_id.clone(),
                source_identity: None,
                owner_key: None,
                media_proof: None,
                request: request.clone(),
                job: proto::ExportJob {
                    recorded_audio: None,
                    job_id: job_id.to_owned(),
                    source_id: request.source_id,
                    stream_id: request.stream_id,
                    requested_start_time: request.start_time,
                    requested_end_time: request.end_time,
                    aligned_start_time: None,
                    status: proto::ExportJobStatus::Running as i32,
                    progress_per_mille: 100,
                    bytes_written: 0,
                    estimated_bytes: None,
                    file_name: None,
                    sha256: None,
                    expires_at: None,
                    missing_ranges: Vec::new(),
                    error: None,
                    retryable: false,
                    burn_in_timestamp: false,
                    event_seed: None,
                    timelapse: None,
                },
                path: None,
                cancel: cancel.clone(),
                created_at_ms: now_ms,
                started_at_ms: Some(now_ms),
                updated_at_ms: now_ms,
                completed_at_ms: None,
                downloaded_at_ms: None,
            },
        );
        (cancel, artifact_id)
    };

    let (stalled_cancel, stalled_artifact_id) = insert_running(&state, "stalled");
    let stalled_directory = export_attempt_directory(&state, "stalled", &stalled_artifact_id);
    std::fs::create_dir_all(&stalled_directory).unwrap();
    std::fs::write(stalled_directory.join("partial.active"), b"partial").unwrap();
    let (_sender, receiver) = mpsc::sync_channel(1);
    monitor_export_worker(
        &state,
        "stalled",
        &stalled_cancel,
        ExportArtifactTarget {
            path: &stalled_directory.join("final.mp4"),
            file_name: "final.mp4",
            artifact_id: &stalled_artifact_id,
        },
        receiver,
        ExportDeadlines {
            no_progress: Duration::from_millis(5),
            total_runtime: Duration::from_secs(1),
        },
    );
    let jobs = state.export_jobs.lock().unwrap();
    let stalled = jobs.get("stalled").unwrap();
    assert_eq!(stalled.job.status, proto::ExportJobStatus::Failed as i32);
    assert!(stalled.job.retryable);
    assert!(
        stalled
            .job
            .error
            .as_deref()
            .is_some_and(|error| error.contains("no progress"))
    );
    drop(jobs);
    assert!(!stalled_directory.exists());

    let (panic_cancel, panic_artifact_id) = insert_running(&state, "panic");
    let panic_directory = export_attempt_directory(&state, "panic", &panic_artifact_id);
    let (sender, receiver) = mpsc::sync_channel(1);
    let panicked = std::thread::spawn(move || {
        drop(sender);
        panic!("injected export worker panic");
    });
    assert!(panicked.join().is_err());
    monitor_export_worker(
        &state,
        "panic",
        &panic_cancel,
        ExportArtifactTarget {
            path: &panic_directory.join("final.mp4"),
            file_name: "final.mp4",
            artifact_id: &panic_artifact_id,
        },
        receiver,
        ExportDeadlines {
            no_progress: Duration::from_secs(1),
            total_runtime: Duration::from_secs(1),
        },
    );
    let jobs = state.export_jobs.lock().unwrap();
    let panicked = jobs.get("panic").unwrap();
    assert_eq!(panicked.job.status, proto::ExportJobStatus::Failed as i32);
    assert!(
        panicked
            .job
            .error
            .as_deref()
            .is_some_and(|error| error.contains("stopped unexpectedly"))
    );
    drop(jobs);

    let (total_cancel, total_artifact_id) = insert_running(&state, "total-runtime");
    let total_directory = export_attempt_directory(&state, "total-runtime", &total_artifact_id);
    let (sender, receiver) = mpsc::sync_channel(1);
    let heartbeat = std::thread::spawn(move || {
        while sender.send(ExportWorkerEvent::Heartbeat).is_ok() {
            std::thread::yield_now();
        }
    });
    monitor_export_worker(
        &state,
        "total-runtime",
        &total_cancel,
        ExportArtifactTarget {
            path: &total_directory.join("final.mp4"),
            file_name: "final.mp4",
            artifact_id: &total_artifact_id,
        },
        receiver,
        ExportDeadlines {
            no_progress: Duration::from_secs(1),
            total_runtime: Duration::from_millis(5),
        },
    );
    heartbeat.join().unwrap();
    let jobs = state.export_jobs.lock().unwrap();
    assert!(
        jobs.get("total-runtime")
            .unwrap()
            .job
            .error
            .as_deref()
            .is_some_and(|error| error.contains("runtime deadline"))
    );
    drop(jobs);

    let (disk_cancel, disk_artifact_id) = insert_running(&state, "disk-full");
    let disk_directory = export_attempt_directory(&state, "disk-full", &disk_artifact_id);
    let disk_path = disk_directory.join("final.mp4");
    std::fs::create_dir_all(&disk_directory).unwrap();
    std::fs::write(disk_directory.join("partial.active"), b"partial").unwrap();
    finish_export_worker(
        &state,
        "disk-full",
        &disk_cancel,
        ExportArtifactTarget {
            path: &disk_path,
            file_name: "final.mp4",
            artifact_id: &disk_artifact_id,
        },
        Err(anyhow::anyhow!("No space left on device")),
    );
    let jobs = state.export_jobs.lock().unwrap();
    let disk_full = jobs.get("disk-full").unwrap();
    assert_eq!(disk_full.job.status, proto::ExportJobStatus::Failed as i32);
    assert!(
        disk_full
            .job
            .error
            .as_deref()
            .is_some_and(|error| error.contains("No space left"))
    );
    drop(jobs);
    assert!(!disk_directory.exists());

    let (stale_cancel, stale_artifact_id) = insert_running(&state, "retry-race");
    stale_cancel.store(true, Ordering::Release);
    let (retry_cancel, retry_artifact_id) = insert_running(&state, "retry-race");
    let stale_directory = export_attempt_directory(&state, "retry-race", &stale_artifact_id);
    let retry_directory = export_attempt_directory(&state, "retry-race", &retry_artifact_id);
    let retry_artifact = retry_directory.join("new-worker.active");
    std::fs::create_dir_all(&retry_directory).unwrap();
    std::fs::write(&retry_artifact, b"new worker").unwrap();
    let (sender, receiver) = mpsc::sync_channel(1);
    drop(sender);
    monitor_export_worker(
        &state,
        "retry-race",
        &stale_cancel,
        ExportArtifactTarget {
            path: &stale_directory.join("final.mp4"),
            file_name: "final.mp4",
            artifact_id: &stale_artifact_id,
        },
        receiver,
        ExportDeadlines {
            no_progress: Duration::from_secs(1),
            total_runtime: Duration::from_secs(1),
        },
    );
    assert!(retry_artifact.exists());
    assert!(Arc::ptr_eq(
        &state
            .export_jobs
            .lock()
            .unwrap()
            .get("retry-race")
            .unwrap()
            .cancel,
        &retry_cancel
    ));

    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn export_cleanup_expires_artifacts_then_prunes_metadata() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-export-expiry-{}", rand::random::<u64>()));
    let mut state = media_test_state();
    state.storage_config.long_term_path = directory.clone();
    let job_id = "expired-export";
    let artifact_id = "expiry-attempt";
    let artifact = export_attempt_directory(&state, job_id, artifact_id).join("evidence.mp4");
    std::fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    std::fs::write(&artifact, b"evidence").unwrap();
    let now_ms = i64::try_from(unix_time_ms()).unwrap();
    let request = proto::CreateExportJob {
        job_id: job_id.to_owned(),
        source_id: "127.0.0.1".to_owned(),
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(1_000)),
        end_time: Some(millis_timestamp(2_000)),
        allow_partial: false,
        burn_in_timestamp: false,
        guest_range_preparation: None,
        event_seed: None,
        timelapse: None,
    };
    state.export_jobs.lock().unwrap().insert(
        job_id.to_owned(),
        ExportJobRecord {
            recording_stream_id: None,
            requester_id: "owner".to_owned(),
            artifact_id: artifact_id.to_owned(),
            source_identity: None,
            owner_key: None,
            media_proof: None,
            request: request.clone(),
            job: proto::ExportJob {
                recorded_audio: None,
                job_id: job_id.to_owned(),
                source_id: request.source_id,
                stream_id: request.stream_id,
                requested_start_time: request.start_time,
                requested_end_time: request.end_time,
                aligned_start_time: Some(millis_timestamp(1_000)),
                status: proto::ExportJobStatus::Ready as i32,
                progress_per_mille: 1_000,
                bytes_written: 8,
                estimated_bytes: Some(8),
                file_name: Some("evidence.mp4".to_owned()),
                sha256: Some(encode_lower_hex(Sha256::digest(b"evidence"))),
                expires_at: Some(millis_timestamp(now_ms.saturating_sub(1))),
                missing_ranges: Vec::new(),
                error: None,
                retryable: false,
                burn_in_timestamp: false,
                event_seed: None,
                timelapse: None,
            },
            path: Some(artifact.clone()),
            cancel: Arc::new(AtomicBool::new(false)),
            created_at_ms: now_ms,
            started_at_ms: Some(now_ms),
            updated_at_ms: now_ms,
            completed_at_ms: Some(now_ms),
            downloaded_at_ms: None,
        },
    );

    cleanup_expired_exports(&state);
    assert!(!artifact.exists());
    let mut jobs = state.export_jobs.lock().unwrap();
    let expired = jobs.get_mut(job_id).unwrap();
    assert_eq!(expired.job.status, proto::ExportJobStatus::Expired as i32);
    expired.updated_at_ms = now_ms.saturating_sub(
        i64::try_from(EXPORT_METADATA_RETENTION.as_millis()).unwrap_or(i64::MAX) + 1,
    );
    drop(jobs);

    cleanup_expired_exports(&state);
    assert!(!state.export_jobs.lock().unwrap().contains_key(job_id));
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn export_checksum_honors_cancellation() {
    let path = std::env::temp_dir().join(format!(
        "keeppeek-export-checksum-{}",
        rand::random::<u64>()
    ));
    std::fs::write(&path, vec![1u8; 128 * 1_024]).unwrap();
    let cancelled = AtomicBool::new(true);

    let error = sha256_file_with_progress(&path, &cancelled, 128 * 1_024, |_| {}).unwrap_err();

    assert!(error.to_string().contains("cancelled"));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn export_history_recovers_ready_and_interrupted_jobs() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-export-history-{}", rand::random::<u64>()));
    let history_path = directory.join(EXPORT_HISTORY_FILE);
    let ready_path = directory
        .join("ready-job")
        .join("ready-job-attempt")
        .join("ready.mp4");
    std::fs::create_dir_all(ready_path.parent().unwrap()).unwrap();
    std::fs::write(&ready_path, b"ready export").unwrap();
    let now_ms = i64::try_from(unix_time_ms()).unwrap();
    let request = |job_id: &str| proto::CreateExportJob {
        job_id: job_id.to_owned(),
        source_id: "front-door".to_owned(),
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(1_000)),
        end_time: Some(millis_timestamp(2_000)),
        allow_partial: false,
        burn_in_timestamp: false,
        guest_range_preparation: None,
        event_seed: None,
        timelapse: None,
    };
    let job =
        |job_id: &str, status: proto::ExportJobStatus, file_name: Option<&str>| proto::ExportJob {
            recorded_audio: None,
            job_id: job_id.to_owned(),
            source_id: "front-door".to_owned(),
            stream_id: "main".to_owned(),
            requested_start_time: Some(millis_timestamp(1_000)),
            requested_end_time: Some(millis_timestamp(2_000)),
            aligned_start_time: Some(millis_timestamp(1_000)),
            status: status as i32,
            progress_per_mille: 500,
            bytes_written: 12,
            estimated_bytes: Some(12),
            file_name: file_name.map(str::to_owned),
            sha256: Some("checksum".to_owned()),
            expires_at: Some(millis_timestamp(now_ms.saturating_add(60_000))),
            missing_ranges: Vec::new(),
            error: None,
            retryable: false,
            burn_in_timestamp: false,
            event_seed: None,
            timelapse: None,
        };
    let record = |request: proto::CreateExportJob, job: proto::ExportJob, path| ExportJobRecord {
        recording_stream_id: None,
        requester_id: "local-administrator".to_owned(),
        artifact_id: format!("{}-attempt", job.job_id),
        source_identity: None,
        owner_key: None,
        media_proof: None,
        request,
        job,
        path,
        cancel: Arc::new(AtomicBool::new(false)),
        created_at_ms: now_ms,
        started_at_ms: Some(now_ms),
        updated_at_ms: now_ms,
        completed_at_ms: None,
        downloaded_at_ms: None,
    };
    let mut jobs = HashMap::new();
    jobs.insert(
        "ready-job".to_owned(),
        record(
            request("ready-job"),
            job(
                "ready-job",
                proto::ExportJobStatus::Ready,
                Some("ready.mp4"),
            ),
            Some(ready_path.clone()),
        ),
    );
    jobs.insert(
        "running-job".to_owned(),
        record(
            request("running-job"),
            job("running-job", proto::ExportJobStatus::Running, None),
            None,
        ),
    );
    jobs.insert(
        "missing-ready".to_owned(),
        record(
            request("missing-ready"),
            job(
                "missing-ready",
                proto::ExportJobStatus::Ready,
                Some("missing.mp4"),
            ),
            None,
        ),
    );
    let interrupted_path = directory
        .join("running-job")
        .join("running-job-attempt")
        .join("partial.mp4.active");
    std::fs::create_dir_all(interrupted_path.parent().unwrap()).unwrap();
    std::fs::write(&interrupted_path, b"partial").unwrap();

    persist_export_jobs(&history_path, &jobs).unwrap();
    let recovered = load_export_jobs(&history_path, &directory, None).unwrap();

    let ready = recovered.get("ready-job").unwrap();
    assert_eq!(ready.job.status, proto::ExportJobStatus::Ready as i32);
    assert_eq!(ready.path.as_deref(), Some(ready_path.as_path()));
    let interrupted = recovered.get("running-job").unwrap();
    assert_eq!(
        interrupted.job.status,
        proto::ExportJobStatus::Failed as i32
    );
    assert!(interrupted.job.retryable);
    assert!(
        interrupted
            .job
            .error
            .as_deref()
            .is_some_and(|error| error.contains("restarted"))
    );
    assert!(interrupted.completed_at_ms.is_some());
    assert!(!interrupted_path.exists());
    let missing = recovered.get("missing-ready").unwrap();
    assert_eq!(missing.job.status, proto::ExportJobStatus::Failed as i32);
    assert!(missing.job.retryable);

    let relocated_history = directory.join("metadata").join(EXPORT_HISTORY_FILE);
    std::fs::create_dir_all(relocated_history.parent().unwrap()).unwrap();
    std::fs::rename(&history_path, &relocated_history).unwrap();
    let relocated = load_export_jobs(&relocated_history, &directory, None).unwrap();
    let ready = relocated.get("ready-job").unwrap();
    assert_eq!(ready.job.status, proto::ExportJobStatus::Ready as i32);
    assert_eq!(ready.path.as_deref(), Some(ready_path.as_path()));

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn export_history_rejects_oversized_input_before_reading() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-export-history-limit-{}",
        rand::random::<u64>()
    ));
    let history_path = directory.join(EXPORT_HISTORY_FILE);
    std::fs::create_dir_all(&directory).unwrap();
    let file = File::create(&history_path).unwrap();
    file.set_len(MAX_EXPORT_HISTORY_BYTES + 1).unwrap();

    let error = match load_export_jobs(&history_path, &directory, None) {
        Ok(_) => panic!("oversized export history must be rejected"),
        Err(error) => error,
    };

    assert!(error.to_string().contains("export history exceeds"));
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn data_channel_logging_command_persists_and_returns_settings() {
    let (state, _logging, dispatch, filter_file) = logging_test_state("error");
    let handler = test_control_handler(state);
    let response = tracing::dispatcher::with_default(&dispatch, || {
        handler
            .handle(proto::Request {
                request_id: 75,
                command: Some(control_request::Command::LoggingCommand(
                    proto::LoggingCommand {
                        action: Some(logging_command::Action::SetFilter(
                            proto::SetLoggingFilter {
                                filter: "info,str0m=warn".to_owned(),
                            },
                        )),
                    },
                )),
            })
            .response
    });

    assert_eq!(response.request_id, 75);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("valid logging command must succeed");
    };
    let Some(control_ok::Result::LoggingSettingsResult(settings)) = ok.result else {
        panic!("logging command must return settings");
    };
    assert_eq!(settings.active_filter, "info,str0m=warn");
    assert_eq!(
        std::fs::read_to_string(filter_file.path()).unwrap(),
        "info,str0m=warn"
    );
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn data_channel_restart_runs_only_after_response_dispatch() {
    let shutdown = Shutdown::new();
    let restart = Restart::default();
    let handler = test_control_handler(
        ServerState::empty().with_restart_control(shutdown.clone(), restart.clone()),
    );
    let dispatch = handler.handle(proto::Request {
        request_id: 77,
        command: Some(control_request::Command::ServerCommand(
            proto::ServerCommand {
                action: Some(server_command::Action::Restart(proto::RestartServer {})),
            },
        )),
    });

    assert!(!shutdown.is_cancelled());
    assert!(!restart.is_requested());
    let Some(control_response::Result::Ok(ok)) = dispatch.response.result else {
        panic!("restart command must return a success response");
    };
    assert!(matches!(
        ok.result,
        Some(control_ok::Result::RestartResult(proto::RestartResult {
            restarting: true
        }))
    ));
    dispatch
        .after_send
        .expect("restart must schedule a post-send action")();
    assert!(shutdown.is_cancelled());
    assert!(restart.is_requested());
}

#[test]
fn data_channel_access_key_management_is_loopback_only_and_rotates_live_state() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-server-access-key-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    config::write_private_file(
        &config_path,
        b"access_key = \"{secret:KEEPPEEK_ACCESS_KEY}\"\n",
    )
    .unwrap();
    config::write_private_file(
        &config::secrets_path(&config_path),
        b"KEEPPEEK_ACCESS_KEY = \"550e8400-e29b-41d4-a716-446655440000\"\n",
    )
    .unwrap();
    let access_key = AccessKey::parse("550e8400-e29b-41d4-a716-446655440000").unwrap();
    let state = ServerState::empty()
        .with_access_manager(AccessManager::open(&config_path, access_key).unwrap())
        .with_camera_config_path(config_path.clone());
    *state.access_key.write().unwrap() = access_key;
    let loopback_session = SessionId::from_u64(81);
    let remote_session = SessionId::from_u64(82);
    let authorization = format!("Bearer {}", access_key.canonical());
    let remote_credential = state
        .access_manager
        .authenticate(
            "203.0.113.7".parse().unwrap(),
            &[&authorization],
            i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
            Instant::now(),
        )
        .unwrap();
    state.api_session_owners.lock().unwrap().extend([
        (loopback_session, local_test_session()),
        (
            remote_session,
            test_session_record(
                ApiPrincipal::credential(remote_credential),
                "203.0.113.7".parse().unwrap(),
                ClientClassificationReason::DirectRemote,
            ),
        ),
    ]);
    let handler = test_control_handler(state.clone());

    let remote = handler.handle_for_session(
        remote_session,
        proto::Request {
            request_id: 80,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(server_command::Action::GetAccessKey(proto::GetAccessKey {})),
                },
            )),
        },
    );
    assert!(matches!(
        remote.response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::Rejected as i32
    ));

    let reveal = handler.handle_for_session(
        loopback_session,
        proto::Request {
            request_id: 81,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(server_command::Action::GetAccessKey(proto::GetAccessKey {})),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(reveal)) = reveal.response.result else {
        panic!("loopback access key reveal must succeed");
    };
    assert!(matches!(
        reveal.result,
        Some(control_ok::Result::AccessKeyResult(proto::AccessKeyResult {
            access_key: ref value,
            rotated: false,
        })) if value == "550e8400-e29b-41d4-a716-446655440000"
    ));

    let rotation = handler.handle_for_session(
        loopback_session,
        proto::Request {
            request_id: 82,
            command: Some(control_request::Command::ServerCommand(
                proto::ServerCommand {
                    action: Some(server_command::Action::RotateAccessKey(
                        proto::RotateAccessKey {},
                    )),
                },
            )),
        },
    );
    let Some(control_response::Result::Ok(rotation_result)) = rotation.response.result else {
        panic!("loopback access key rotation must succeed");
    };
    let Some(control_ok::Result::AccessKeyResult(result)) = rotation_result.result else {
        panic!("rotation must return the replacement access key");
    };
    assert!(result.rotated);
    assert_ne!(result.access_key, access_key.canonical());
    let rotated = AccessKey::parse(&result.access_key).unwrap();
    assert_eq!(*state.access_key.read().unwrap(), rotated);
    assert!(
        state
            .api_session_owners
            .lock()
            .unwrap()
            .get(&remote_session)
            .is_none()
    );
    let secret_file = std::fs::read_to_string(config::secrets_path(&config_path)).unwrap();
    assert!(secret_file.contains(&result.access_key));
    assert!(!secret_file.contains(&access_key.canonical()));
    rotation
        .after_send
        .expect("rotation must defer remote session closure")();

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn data_channel_access_key_reveal_rejects_an_unset_key() {
    let state = ServerState::empty();
    let loopback_session = SessionId::from_u64(83);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(loopback_session, local_test_session());
    let response = test_control_handler(state)
        .handle_for_session(
            loopback_session,
            proto::Request {
                request_id: 83,
                command: Some(control_request::Command::ServerCommand(
                    proto::ServerCommand {
                        action: Some(server_command::Action::GetAccessKey(proto::GetAccessKey {})),
                    },
                )),
            },
        )
        .response;

    assert!(matches!(
        response.result,
        Some(control_response::Result::Error(proto::Error {
            code,
            ..
        })) if code == proto::ErrorCode::Unavailable as i32
    ));
}

#[test]
fn data_channel_camera_discovery_rejects_out_of_range_prefix() {
    let handler = test_control_handler(ServerState::empty());
    let response = handler
        .handle(proto::Request {
            request_id: 79,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Discover(
                        proto::DiscoverCameras {
                            subnets: vec![256],
                            networks: Vec::new(),
                            discovery_id: String::new(),
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 79);
    let Some(control_response::Result::Error(error)) = response.result else {
        panic!("invalid discovery prefix must return an error");
    };
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest as i32);
    assert!(error.message.contains("0 and 255"));
}

#[test]
fn data_channel_camera_stream_probe_requires_credentials() {
    let handler = test_control_handler(ServerState::empty());
    let response = handler
        .handle(proto::Request {
            request_id: 80,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::ProbeStreams(
                        proto::ProbeCameraStreams {
                            ip: "192.0.2.50".to_owned(),
                            username: String::new(),
                            password: String::new(),
                            onvif_port: Some(8000),
                            ..Default::default()
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 80);
    let Some(control_response::Result::Error(error)) = response.result else {
        panic!("probe without credentials must return an error");
    };
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest as i32);
    assert!(error.message.contains("username and password"));
}

#[test]
fn data_channel_camera_catalog_uses_injected_test_cameras() {
    let handler = test_control_handler(
        ServerState::for_test().with_test_camera_catalog(TestCameraCatalog::standard()),
    );
    let metadata = handler
        .handle(proto::Request {
            request_id: 80,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::GetCatalog(
                        proto::GetCameraCatalog {},
                    )),
                },
            )),
        })
        .response;

    let Some(control_response::Result::Ok(ok)) = metadata.result else {
        panic!("test catalog metadata must succeed");
    };
    let Some(control_ok::Result::CameraCatalogInfo(info)) = ok.result else {
        panic!("test catalog must return metadata");
    };
    assert_eq!(info.version, "test");
    assert_eq!(info.camera_count, 3);

    let search = handler
        .handle(proto::Request {
            request_id: 81,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::SearchCatalog(
                        proto::SearchCameraCatalog {
                            query: "RLC-Test".to_owned(),
                            limit: Some(1),
                            ip: Some("192.0.2.77".to_owned()),
                        },
                    )),
                },
            )),
        })
        .response;

    let Some(control_response::Result::Ok(ok)) = search.result else {
        panic!("test catalog search must succeed");
    };
    let Some(control_ok::Result::CameraCatalogSearchResult(result)) = ok.result else {
        panic!("test catalog search must return matching cameras");
    };
    let [camera] = result.cameras.as_slice() else {
        panic!("test catalog search must return one camera");
    };
    assert_eq!(camera.id, "keeppeek-test-reolink");
    assert_eq!(camera.brand, "Reolink");
    assert_eq!(camera.model, "RLC-Test");
    let hints = camera
        .stream_hints
        .as_ref()
        .expect("test catalog camera must include stream hints");
    assert_eq!(
        hints.main_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77/main")
    );
    assert_eq!(hints.sub_rtsp_url.as_deref(), Some("rtsp://192.0.2.77/sub"));
}

#[test]
fn data_channel_camera_update_preserves_secrets_and_supports_clear_and_remove() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-control-camera-{}", rand::random::<u64>()));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        br#"
            [camera_defaults]
            username = "{secret:CAMERA_USERNAME}"

            [cameras.gate]
            ip = "192.0.2.77"
            password = "{secret:GATE_PASSWORD}"
            main_rtsp_url = "rtsp://192.0.2.77/main"
            sub_rtsp_url = "rtsp://{secret:GATE_HOST}/sub"
        "#,
    )
    .unwrap();
    crate::config::write_private_file(
        &crate::config::secrets_path(&config_path),
        br#"
            CAMERA_USERNAME = "operator"
            GATE_PASSWORD = "preserved-secret"
            GATE_HOST = "192.0.2.77"
        "#,
    )
    .unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let handler = ServerControlHandler::new(state, router_tx);
    let response = handler
        .handle(proto::Request {
            request_id: 81,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Update(
                        proto::UpdateCameraConfiguration {
                            ip: "192.0.2.77".to_owned(),
                            display_name: Some(proto::OptionalStringUpdate {
                                value: Some(optional_string_update::Value::Set(
                                    "Updated Gate".to_owned(),
                                )),
                            }),
                            manufacturer: None,
                            username: None,
                            password: None,
                            onvif_port: None,
                            http_port: None,
                            main_rtsp_url: Some(proto::OptionalStringUpdate {
                                value: Some(optional_string_update::Value::Clear(true)),
                            }),
                            sub_rtsp_url: None,
                            uid: None,
                            backend: None,
                            transport: None,
                            record_generic_motion_events: None,
                            recording_mode: Some(proto::CameraRecordingMode::Off as i32),
                            event_recording_duration_secs: Some(90),
                            event_pre_recording_duration_secs: Some(12),
                            event_recording_stream: Some(proto::EventRecordingStream::Sub as i32),
                            expected_configuration_revision: String::new(),
                            recorded_audio: None,
                            live_audio: None,
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("valid camera patch must succeed");
    };
    let Some(control_ok::Result::CameraConfigurationResult(result)) = ok.result else {
        panic!("camera patch must return camera configuration");
    };
    let camera = result.camera.expect("camera patch must return the camera");
    assert_eq!(camera.display_name.as_deref(), Some("Updated Gate"));
    assert!(camera.password_configured);
    assert_eq!(camera.main_rtsp_url, None);
    assert_eq!(
        camera.sub_rtsp_url.as_deref(),
        Some("rtsp://{secret:GATE_HOST}/sub")
    );
    assert_eq!(
        camera.recording_mode,
        proto::CameraRecordingMode::Off as i32
    );
    assert_eq!(camera.event_recording_duration_secs, 90);
    assert_eq!(camera.event_pre_recording_duration_secs, 12);
    assert_eq!(
        camera.event_recording_stream,
        proto::EventRecordingStream::Sub as i32
    );
    let persisted = crate::config::load_cameras(&config_path).unwrap();
    assert_eq!(persisted["cameras"][0].password, "preserved-secret");
    assert_eq!(
        persisted["cameras"][0].recording_mode,
        CameraRecordingMode::Off
    );
    assert_eq!(persisted["cameras"][0].event_recording_duration_secs, 90);
    assert_eq!(
        persisted["cameras"][0].event_pre_recording_duration_secs,
        12
    );
    assert_eq!(
        persisted["cameras"][0].event_recording_stream,
        crate::cameras::EventRecordingStream::Sub
    );
    let raw = std::fs::read_to_string(&config_path).unwrap();
    assert!(raw.contains("password = \"{secret:GATE_PASSWORD}\""));
    assert!(raw.contains("sub_rtsp_url = \"rtsp://{secret:GATE_HOST}/sub\""));
    assert!(!raw.contains("preserved-secret"));

    let removed = handler
        .handle(proto::Request {
            request_id: 83,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Remove(
                        proto::RemoveCameraConfiguration {
                            ip: "192.0.2.77".to_owned(),
                            expected_configuration_revision: String::new(),
                        },
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = removed.result else {
        panic!("camera remove must succeed");
    };
    assert!(matches!(
        ok.result,
        Some(control_ok::Result::CameraConfigurationResult(
            proto::CameraConfigurationResult { removed: true, .. }
        ))
    ));
    assert!(
        crate::config::load_cameras(&config_path)
            .unwrap()
            .get("cameras")
            .is_none_or(Vec::is_empty)
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn data_channel_new_camera_update_persists_references_without_resolved_values() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-control-new-camera-secret-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(&config_path, b"").unwrap();
    crate::config::write_private_file(
        &crate::config::secrets_path(&config_path),
        br#"
            CAMERA_USERNAME = "operator"
            CAMERA_PASSWORD = "resolved-camera-password"
            CAMERA_HOST = "192.0.2.88"
        "#,
    )
    .unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let handler = ServerControlHandler::new(state, router_tx);
    let response = handler
        .handle(proto::Request {
            request_id: 82,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Update(
                        proto::UpdateCameraConfiguration {
                            ip: "192.0.2.88".to_owned(),
                            display_name: Some(proto::OptionalStringUpdate {
                                value: Some(optional_string_update::Value::Set(
                                    "Front Gate".to_owned(),
                                )),
                            }),
                            manufacturer: None,
                            username: Some("{secret:CAMERA_USERNAME}".to_owned()),
                            password: Some("{secret:CAMERA_PASSWORD}".to_owned()),
                            onvif_port: None,
                            http_port: None,
                            main_rtsp_url: Some(proto::OptionalStringUpdate {
                                value: Some(optional_string_update::Value::Set(
                                    "rtsp://{secret:CAMERA_HOST}/main".to_owned(),
                                )),
                            }),
                            sub_rtsp_url: None,
                            uid: None,
                            backend: None,
                            transport: None,
                            record_generic_motion_events: None,
                            recording_mode: None,
                            event_recording_duration_secs: None,
                            event_pre_recording_duration_secs: None,
                            event_recording_stream: None,
                            expected_configuration_revision: String::new(),
                            recorded_audio: None,
                            live_audio: None,
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("new camera update with valid references must succeed");
    };
    let Some(control_ok::Result::CameraConfigurationResult(result)) = ok.result else {
        panic!("new camera update must return camera configuration");
    };
    let camera = result
        .camera
        .expect("new camera result must include the camera");
    assert_eq!(
        camera.main_rtsp_url.as_deref(),
        Some("rtsp://{secret:CAMERA_HOST}/main")
    );
    let raw = std::fs::read_to_string(&config_path).unwrap();
    assert!(raw.contains("username = \"{secret:CAMERA_USERNAME}\""));
    assert!(raw.contains("password = \"{secret:CAMERA_PASSWORD}\""));
    assert!(raw.contains("main_rtsp_url = \"rtsp://{secret:CAMERA_HOST}/main\""));
    assert!(!raw.contains("operator"));
    assert!(!raw.contains("resolved-camera-password"));
    let loaded = crate::config::load_cameras(&config_path).unwrap();
    let camera = &loaded["cameras"][0];
    assert_eq!(camera.username, "operator");
    assert_eq!(camera.password, "resolved-camera-password");
    assert_eq!(
        camera.main_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.88/main")
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn data_channel_runtime_configuration_requires_storage_contract() {
    let handler = test_control_handler(ServerState::empty());
    let response = handler
        .handle(proto::Request {
            request_id: 85,
            command: Some(control_request::Command::RuntimeConfigurationCommand(
                proto::RuntimeConfigurationCommand {
                    action: Some(runtime_configuration_command::Action::Update(
                        proto::UpdateRuntimeConfiguration {
                            host: "127.0.0.1".to_owned(),
                            port: 3000,
                            storage: None,
                            move_existing_recordings: false,
                            expected_configuration_revision: String::new(),
                        },
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 85);
    let Some(control_response::Result::Error(error)) = response.result else {
        panic!("runtime command without storage must fail");
    };
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest as i32);
    assert!(error.message.contains("requires storage"));
}

#[test]
fn runtime_configuration_distinguishes_omitted_safety_fields_from_zero() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-runtime-optional-storage-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    let recordings = directory.join("recordings");
    // Keep non-zero safety thresholds small so CI runners with limited free disk still validate.
    let config = Config {
        storage: StorageToml {
            medium_term_path: Some(recordings.to_string_lossy().into_owned()),
            long_term_path: Some(recordings.to_string_lossy().into_owned()),
            long_term_max_gb: 24,
            minimum_free_gb: 1,
            maximum_used_percent: Some(99),
            warning_free_gb: 2,
            critical_free_gb: 1,
            cleanup_hysteresis_gb: 1,
            pre_recording_stream_max_bytes: 33_554_432,
            pre_recording_global_max_bytes: 134_217_728,
            ..StorageToml::default()
        },
        ..Config::default()
    };
    crate::config::write_private_file(
        &config_path,
        toml::to_string_pretty(&config).unwrap().as_bytes(),
    )
    .unwrap();
    let storage_config = StorageConfig::from_toml(&config.storage);
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage_config,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_camera_config_path(config_path.clone());
    let handler = test_control_handler(state);
    let storage_update = |safety: Option<u64>| proto::RuntimeStorageConfiguration {
        archive: None,
        named_volumes: None,
        medium_term_path: recordings.to_string_lossy().into_owned(),
        long_term_path: recordings.to_string_lossy().into_owned(),
        recording_catalog_path: recordings
            .join("recordings.db")
            .to_string_lossy()
            .into_owned(),
        event_thumbnail_path: recordings
            .join(".event-thumbnails")
            .to_string_lossy()
            .into_owned(),
        event_thumbnail_max_mb: 1_024,
        short_term_secs: 120,
        medium_term_secs: 1_800,
        flush_interval_secs: 60,
        write_buffer_bytes: 8_192,
        long_term_max_gb: 24,
        minimum_free_gb: safety,
        maximum_used_percent: safety.map(|_| 0),
        warning_free_gb: safety,
        critical_free_gb: safety,
        cleanup_hysteresis_gb: safety,
        pre_recording_stream_max_bytes: None,
        pre_recording_global_max_bytes: None,
    };
    let update = |request_id, revision: String, storage| proto::Request {
        request_id,
        command: Some(control_request::Command::RuntimeConfigurationCommand(
            proto::RuntimeConfigurationCommand {
                action: Some(runtime_configuration_command::Action::Update(
                    proto::UpdateRuntimeConfiguration {
                        host: "0.0.0.0".to_owned(),
                        port: 8081,
                        storage: Some(storage),
                        move_existing_recordings: false,
                        expected_configuration_revision: revision,
                    },
                )),
            },
        )),
    };

    let preserved = handler.handle(update(86, String::new(), storage_update(None)));
    let Some(control_response::Result::Ok(ok)) = preserved.response.result else {
        panic!("legacy runtime update must succeed");
    };
    let Some(control_ok::Result::RuntimeConfigurationResult(result)) = ok.result else {
        panic!("legacy runtime update must return configuration");
    };
    let preserved = result.config.unwrap();
    let preserved_storage = preserved.storage.unwrap();
    assert_eq!(preserved_storage.minimum_free_gb, Some(1));
    assert_eq!(preserved_storage.maximum_used_percent, Some(99));
    assert_eq!(preserved_storage.warning_free_gb, Some(2));
    assert_eq!(preserved_storage.critical_free_gb, Some(1));
    assert_eq!(preserved_storage.cleanup_hysteresis_gb, Some(1));
    assert_eq!(
        preserved_storage.pre_recording_stream_max_bytes,
        Some(33_554_432)
    );
    assert_eq!(
        preserved_storage.pre_recording_global_max_bytes,
        Some(134_217_728)
    );
    let before = std::fs::read(&config_path).unwrap();
    let mut invalid_budget = storage_update(None);
    invalid_budget.pre_recording_global_max_bytes = Some(0);
    let rejected = handler.handle(update(
        89,
        preserved.configuration_revision.clone(),
        invalid_budget,
    ));
    assert!(matches!(
        rejected.response.result,
        Some(control_response::Result::Error(_))
    ));
    assert_eq!(std::fs::read(&config_path).unwrap(), before);

    let disabled = handler.handle(update(
        87,
        preserved.configuration_revision,
        storage_update(Some(0)),
    ));
    let Some(control_response::Result::Ok(ok)) = disabled.response.result else {
        panic!("explicit zero runtime update must succeed");
    };
    let Some(control_ok::Result::RuntimeConfigurationResult(result)) = ok.result else {
        panic!("explicit zero runtime update must return configuration");
    };
    let disabled_storage = result.config.unwrap().storage.unwrap();
    assert_eq!(disabled_storage.minimum_free_gb, Some(0));
    assert_eq!(disabled_storage.maximum_used_percent, Some(0));
    assert_eq!(disabled_storage.warning_free_gb, Some(0));
    assert_eq!(disabled_storage.critical_free_gb, Some(0));
    assert_eq!(disabled_storage.cleanup_hysteresis_gb, Some(0));

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn storage_write_probe_flushes_renames_and_cleans_up() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-storage-write-probe-{}",
        rand::random::<u64>()
    ));

    storage_write_probe(&directory).unwrap();

    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn named_settings_validation_does_not_create_offline_roots() {
    let missing = std::env::temp_dir().join(format!("offline-named-{}", uuid::Uuid::new_v4()));
    let mut storage = StorageConfig::from_toml(&StorageToml::default());
    storage.named_volumes = Some(Default::default());
    storage.medium_term_path = missing.join("active");
    storage.long_term_path = missing.join("archive");
    storage.event_thumbnail_path = missing.join("images");
    storage.recording_catalog_path = missing.join("metadata/catalog.db");
    let state = ServerState::empty();
    validate_storage_destination(&state, &storage, false).unwrap();
    assert!(validate_storage_destination(&state, &storage, true).is_err());
    assert!(!missing.exists());
}

#[test]
fn data_channel_runtime_configuration_get_returns_sanitized_evidence() {
    let handler = test_control_handler(ServerState::empty());
    let response = handler
        .handle(proto::Request {
            request_id: 87,
            command: Some(control_request::Command::RuntimeConfigurationCommand(
                proto::RuntimeConfigurationCommand {
                    action: Some(runtime_configuration_command::Action::Get(
                        proto::GetRuntimeConfiguration {},
                    )),
                },
            )),
        })
        .response;

    assert_eq!(response.request_id, 87);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("runtime configuration get must succeed");
    };
    let Some(control_ok::Result::RuntimeConfigurationResult(result)) = ok.result else {
        panic!("runtime configuration get must return sanitized configuration");
    };
    assert!(!result.restart_required);
    let config = result
        .config
        .expect("runtime configuration must be present");
    assert_eq!(config.host, "0.0.0.0");
    assert!(config.storage.is_some());
    assert!(config.recording_estimate.is_some());
}

#[test]
fn runtime_configuration_returns_references_instead_of_secret_values() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-runtime-secret-response-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        br#"
            host = "{secret:BIND_HOST}"

            [storage]
            medium_term_path = "{secret:RECORDING_PATH}"
            long_term_path = "{secret:RECORDING_PATH}"
        "#,
    )
    .unwrap();
    crate::config::write_private_file(
        &crate::config::secrets_path(&config_path),
        br#"
            BIND_HOST = "127.0.0.1"
            RECORDING_PATH = "/private/recordings"
        "#,
    )
    .unwrap();
    let handler = test_control_handler(ServerState::empty().with_camera_config_path(config_path));

    let response = handler
        .handle(proto::Request {
            request_id: 871,
            command: Some(control_request::Command::RuntimeConfigurationCommand(
                proto::RuntimeConfigurationCommand {
                    action: Some(runtime_configuration_command::Action::Get(
                        proto::GetRuntimeConfiguration {},
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("runtime configuration get must succeed");
    };
    let Some(control_ok::Result::RuntimeConfigurationResult(result)) = ok.result else {
        panic!("runtime configuration get must return sanitized configuration");
    };
    let config = result
        .config
        .expect("runtime configuration must be present");
    let storage = config
        .storage
        .as_ref()
        .expect("storage configuration must be present");
    assert_eq!(config.host, "{secret:BIND_HOST}");
    assert_eq!(storage.long_term_path, "{secret:RECORDING_PATH}");
    let debug = format!("{config:?}");
    assert!(!debug.contains("127.0.0.1"));
    assert!(!debug.contains("/private/recordings"));

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn data_channel_health_get_returns_typed_snapshot() {
    let state = ServerState::empty();
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state, router_tx)
        .handle(proto::Request {
            request_id: 88,
            command: Some(control_request::Command::HealthCommand(
                proto::HealthCommand {
                    action: Some(health_command::Action::Get(proto::GetHealth {})),
                },
            )),
        })
        .response;

    assert_eq!(router_thread.join().unwrap(), 1);
    assert_eq!(response.request_id, 88);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("health get must succeed");
    };
    let Some(control_ok::Result::HealthResult(health)) = ok.result else {
        panic!("health get must return a typed snapshot");
    };
    let has_degrading_issue = health
        .issues
        .iter()
        .any(|issue| matches!(issue.severity.as_str(), "critical" | "warning"));
    assert_eq!(
        health.status,
        if has_degrading_issue {
            "degraded"
        } else {
            "healthy"
        }
    );
    assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    assert!(health.generated_at_ms > 0);
    assert_eq!(
        health
            .totals
            .as_ref()
            .map(|totals| totals.configured_cameras),
        Some(0)
    );
    assert_eq!(
        health
            .system
            .as_ref()
            .and_then(|system| system.process.as_ref())
            .map(|process| process.pid),
        Some(std::process::id())
    );
    assert!(
        health
            .storage
            .as_ref()
            .and_then(|storage| storage.demand.as_ref())
            .is_some()
    );
    assert!(health.webrtc.is_some());
    assert!(health.cameras.is_empty());
}

#[test]
fn embedded_ui_serves_root_and_client_routes() {
    let root = serve_ui(&Request::fake_http("GET", "/", Vec::new(), Vec::new()));
    assert_eq!(root.status_code, 200);
    assert!(root.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Content-Type") && value.starts_with("text/html")
    }));
    let root_body = response_data(root);
    assert!(!root_body.is_empty());

    let route = serve_ui(&Request::fake_http(
        "GET",
        "/camera?camera=front-door",
        Vec::new(),
        Vec::new(),
    ));
    assert_eq!(route.status_code, 200);
    assert_eq!(response_data(route), root_body);
}

fn logging_test_state(
    initial_filter: &str,
) -> (
    ServerState,
    LoggingService,
    tracing::Dispatch,
    LogFilterFile,
) {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-server-logging-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&directory).unwrap();
    let filter_file = LogFilterFile::new(directory.join("log-filter"));
    let (logging, dispatch) = LoggingService::for_test(filter_file.clone(), initial_filter);
    (
        ServerState::empty().with_logging(logging.clone()),
        logging,
        dispatch,
        filter_file,
    )
}

#[test]
fn live_server_serves_captured_logs_over_webrtc_and_retires_http_logs() {
    let (state, logging, dispatch, filter_file) = logging_test_state("trace");
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::info!(
            target: "keeppeek::integration",
            camera_id = "test-camera",
            "low-level server log"
        );
    });

    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    for retired_path in ["/logs?tail=10", "/logs/snapshot"] {
        let retired = handle_request(
            &Request::fake_http("GET", retired_path, Vec::new(), Vec::new()),
            &router_tx,
            &state,
        );
        assert_eq!(retired.status_code, 404, "{retired_path} should be retired");
    }

    let session_id = SessionId::from_u64(9001);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let notifications = state.webrtc.stage_test_api_session(session_id, 16);
    let handler = ServerControlHandler::new(state, router_tx);
    let sub_resp = handler
        .handle_for_session(
            session_id,
            proto::Request {
                request_id: 1,
                command: Some(control_request::Command::LoggingCommand(
                    proto::LoggingCommand {
                        action: Some(logging_command::Action::SubscribeLogs(
                            proto::SubscribeLogs {
                                after_sequence: None,
                                tail: 10,
                            },
                        )),
                    },
                )),
            },
        )
        .response;
    assert!(matches!(
        sub_resp.result,
        Some(control_response::Result::Ok(_))
    ));
    let event = notifications
        .recv_notification_timeout(Duration::from_secs(2))
        .expect("expected initial replayed LogStreamEvent notification");
    let Some(proto::notification::Event::LogStreamEvent(stream_event)) = event.event else {
        panic!("expected LogStreamEvent, got {event:?}");
    };
    let Some(proto::log_stream_event::Event::Entry(entry)) = stream_event.event else {
        panic!("expected log Entry, got {stream_event:?}");
    };
    assert_eq!(entry.message, "low-level server log");

    logging.close_streams();
    let _ = std::fs::remove_dir_all(filter_file.path().parent().unwrap());
}

struct LogShutdownTestCleanup {
    shutdown: Shutdown,
    directory: PathBuf,
}

impl Drop for LogShutdownTestCleanup {
    fn drop(&mut self) {
        self.shutdown.cancel();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn subscribe_logs_request(request_id: u64, tail: u32) -> proto::Request {
    proto::Request {
        request_id,
        command: Some(control_request::Command::LoggingCommand(
            proto::LoggingCommand {
                action: Some(logging_command::Action::SubscribeLogs(
                    proto::SubscribeLogs {
                        after_sequence: None,
                        tail,
                    },
                )),
            },
        )),
    }
}

fn assert_server_stopped(
    stopped_rx: &std::sync::mpsc::Receiver<()>,
    server: std::thread::JoinHandle<anyhow::Result<std::net::SocketAddr>>,
) {
    match stopped_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(()) => {
            server.join().unwrap().unwrap();
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            server.join().unwrap().unwrap();
            panic!("server stopped without sending shutdown completion signal");
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("server did not stop within 10s while a log stream remained subscribed");
        }
    }
}

#[test]
fn live_server_shutdown_closes_active_log_stream() {
    let (state, logging, _dispatch, filter_file) = logging_test_state("trace");
    let session_id = SessionId::from_u64(9002);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let _notifications = state.webrtc.stage_test_api_session(session_id, 16);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let shutdown = Shutdown::new();
    let _cleanup = LogShutdownTestCleanup {
        shutdown: shutdown.clone(),
        directory: filter_file.path().parent().unwrap().to_path_buf(),
    };
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let handler = ServerControlHandler::new(state.clone(), router_tx.clone());
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
    let (stopped_tx, stopped_rx) = std::sync::mpsc::sync_channel(1);
    let server_state = state.clone();
    let server_shutdown = shutdown.clone();
    let server = std::thread::spawn(move || {
        let result = serve_with_state_on_listener_ready(
            listener,
            server_shutdown,
            router_tx,
            server_state,
            ready_tx,
        );
        let _ = stopped_tx.send(());
        result
    });
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("live test server must bind and start before shutdown");

    let sub_resp = handler
        .handle_for_session(session_id, subscribe_logs_request(1, 10))
        .response;
    assert!(matches!(
        sub_resp.result,
        Some(control_response::Result::Ok(_))
    ));

    shutdown.cancel();
    assert_server_stopped(&stopped_rx, server);
    assert!(
        matches!(
            logging.subscribe_raw(None, 1),
            Err(crate::logging::LogStreamError::Closed)
        ),
        "server shutdown must close the log stream hub"
    );
    assert!(
        state.log_streams.lock().unwrap().is_empty(),
        "server shutdown must close active log stream workers"
    );
}

#[test]
fn logging_filter_update_persists_and_applies_valid_directive() {
    let (state, logging, dispatch, filter_file) = logging_test_state("error");
    let settings = tracing::dispatcher::with_default(&dispatch, || {
        let settings = set_logging_filter(&state, "info,str0m=warn").unwrap();
        tracing::info!(target: "keeppeek::test", "included after update");
        tracing::info!(target: "str0m", "filtered after update");
        tracing::warn!(target: "str0m", "included after update");
        settings
    });

    assert_eq!(settings.active_filter, "info,str0m=warn");
    assert_eq!(
        std::fs::read_to_string(filter_file.path()).unwrap(),
        "info,str0m=warn"
    );
    let snapshot = logging.snapshot(None, 100);
    assert!(snapshot.entries.iter().any(|entry| {
        entry.target == "keeppeek::test" && entry.message == "included after update"
    }));
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| { entry.target == "str0m" && entry.message == "included after update" })
    );
    assert!(
        !snapshot
            .entries
            .iter()
            .any(|entry| entry.message == "filtered after update")
    );
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn logging_filter_update_rejects_invalid_directive_without_mutation() {
    let (state, logging, dispatch, filter_file) = logging_test_state("warn");
    filter_file.write_log_filter("warn").unwrap();
    let error = tracing::dispatcher::with_default(&dispatch, || {
        let error = set_logging_filter(&state, "keeppeek=verbose").unwrap_err();
        tracing::info!(target: "keeppeek::test", "still filtered");
        tracing::warn!(target: "keeppeek::test", "still included");
        error
    });

    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    assert_eq!(logging.active_filter(), "warn");
    assert_eq!(std::fs::read_to_string(filter_file.path()).unwrap(), "warn");
    let snapshot = logging.snapshot(None, 100);
    assert!(
        !snapshot
            .entries
            .iter()
            .any(|entry| entry.message == "still filtered")
    );
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.message == "still included")
    );
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn log_snapshot_applies_cursor_and_limit() {
    let (_state, logging, dispatch, filter_file) = logging_test_state("trace");
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "keeppeek::test", "one");
        tracing::info!(target: "keeppeek::test", "two");
        tracing::info!(target: "keeppeek::test", "three");
    });
    let snapshot = logging.snapshot(Some(1), 1);
    assert_eq!(snapshot.entries.len(), 1);
    assert_eq!(snapshot.entries[0].sequence, 2);
    assert_eq!(snapshot.entries[0].message, "two");
    assert!(snapshot.truncated);
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn logging_get_snapshot_command_returns_the_retained_buffer() {
    let (state, _logging, dispatch, filter_file) = logging_test_state("trace");
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "keeppeek::test", "one");
        tracing::warn!(target: "keeppeek::test", "two");
    });

    let response = ServerControlHandler::new(state, router_tx)
        .handle(proto::Request {
            request_id: 1,
            command: Some(control_request::Command::LoggingCommand(
                proto::LoggingCommand {
                    action: Some(logging_command::Action::GetSnapshot(
                        proto::GetLogSnapshot {},
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("LoggingCommand::GetSnapshot must succeed");
    };
    let Some(control_ok::Result::LogSnapshotResult(snapshot)) = ok.result else {
        panic!("expected LogSnapshotResult");
    };
    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.entries[0].message, "one");
    assert_eq!(snapshot.entries[1].message, "two");
    assert!(!snapshot.truncated);
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn config_export_http_returns_only_the_two_toml_files_without_retention() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-config-export-http-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).unwrap();
    let config_path = directory.join("config.toml");
    let config = "[storage]\nlong_term_max_gb = 10\n";
    let secrets = "CAMERA_PASSWORD = \"private\"\n";
    std::fs::write(&config_path, config).unwrap();
    std::fs::write(crate::config::secrets_path(&config_path), secrets).unwrap();
    std::fs::write(directory.join("recordings.db"), "not configuration").unwrap();
    let state = ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let response = handle_request(
        &Request::fake_http("GET", "/config/export", Vec::new(), Vec::new()),
        &router_tx,
        &state,
    );

    assert_eq!(response.status_code, 200);
    assert!(response.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Content-Type") && value == "application/zip"
    }));
    let mut archive = zip::ZipArchive::new(Cursor::new(response_data(response))).unwrap();
    assert_eq!(archive.len(), 2);
    let mut archived_config = String::new();
    archive
        .by_name("config.toml")
        .unwrap()
        .read_to_string(&mut archived_config)
        .unwrap();
    let mut archived_secrets = String::new();
    archive
        .by_name("secrets.toml")
        .unwrap()
        .read_to_string(&mut archived_secrets)
        .unwrap();
    assert_eq!(archived_config, config);
    assert_eq!(archived_secrets, secrets);
    assert!(archive.by_name("recordings.db").is_err());
    assert_eq!(
        std::fs::read_dir(directory.join(".backups"))
            .unwrap()
            .count(),
        0
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn config_apply_http_stages_both_toml_files_and_preserves_recording_storage() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-config-apply-http-{}",
        uuid::Uuid::new_v4()
    ));
    let source = directory.join("source");
    let target = directory.join("target");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let source_config = source.join("config.toml");
    let target_config = target.join("config.toml");
    let target_recordings = target.join(r"recordings\archive");
    let source_contents = format!(
        "host = \"source.example\"\n[storage]\nlong_term_path = {:?}\n",
        source.join("recordings")
    );
    let target_contents =
        format!("host = \"target.example\"\n[storage]\nlong_term_path = {target_recordings:?}\n");
    std::fs::write(&source_config, source_contents).unwrap();
    std::fs::write(source.join("secrets.toml"), "TOKEN = \"source-secret\"\n").unwrap();
    std::fs::write(&target_config, &target_contents).unwrap();
    std::fs::write(target.join("secrets.toml"), "TOKEN = \"target-secret\"\n").unwrap();
    std::fs::write(target.join("recordings.db"), "catalog-must-remain").unwrap();
    let (bundle, _) = crate::backup::create_bundle(
        Cursor::new(Vec::new()),
        crate::backup::CreateBundleOptions {
            config_path: &source_config,
            sections: &[],
            created_at_unix_ms: 1_788_000_000_000,
        },
    )
    .unwrap();
    let bytes = bundle.into_inner();
    let state = ServerState::empty()
        .with_backup_manager(BackupManager::open(target_config.clone()).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let response = handle_request(
        &Request::fake_http(
            "POST",
            "/config/apply",
            vec![
                ("Content-Type".to_owned(), "application/zip".to_owned()),
                ("Content-Length".to_owned(), bytes.len().to_string()),
            ],
            bytes,
        ),
        &router_tx,
        &state,
    );

    assert_eq!(response.status_code, 202);
    let staged: crate::backup::RestoreRecord =
        serde_json::from_slice(&response_data(response)).unwrap();
    assert_eq!(staged.state, crate::backup::RestoreState::AwaitingRestart);
    assert_eq!(
        std::fs::read_to_string(&target_config).unwrap(),
        target_contents
    );

    crate::backup::recover_pending_restore(&target_config, 1_788_000_000_001).unwrap();
    let applied = std::fs::read_to_string(&target_config).unwrap();
    let applied: toml::Value = toml::from_str(&applied).unwrap();
    assert_eq!(applied["host"].as_str().unwrap(), "source.example");
    assert_eq!(
        applied["storage"]["long_term_path"].as_str().unwrap(),
        target_recordings.to_str().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(target.join("secrets.toml")).unwrap(),
        "TOKEN = \"source-secret\"\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("recordings.db")).unwrap(),
        "catalog-must-remain"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn legacy_backup_http_routes_are_not_exposed() {
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    for (method, path) in [
        ("GET", "/api/backups"),
        ("POST", "/api/backups"),
        ("GET", "/api/backups/capabilities"),
        ("POST", "/api/backups/uploads"),
        ("POST", "/api/backups/restores"),
    ] {
        let response = handle_request(
            &Request::fake_http(method, path, Vec::new(), Vec::new()),
            &router_tx,
            &state,
        );
        assert_eq!(response.status_code, 404, "{method} {path}");
    }
}

#[test]
fn config_http_rejects_invalid_archives_without_mutating_live_files() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-config-http-invalid-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let config_path = directory.join("config.toml");
    let original_config = "host = \"localhost\"\n";
    let original_secrets = "TOKEN = \"original\"\n";
    std::fs::write(&config_path, original_config).unwrap();
    std::fs::write(directory.join("secrets.toml"), original_secrets).unwrap();
    let state =
        ServerState::empty().with_backup_manager(BackupManager::open(config_path.clone()).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let bytes = b"provider-token at /private/path is not a ZIP";

    let response = handle_request(
        &Request::fake_http(
            "POST",
            "/config/apply",
            vec![
                ("Content-Type".to_owned(), "application/zip".to_owned()),
                ("Content-Length".to_owned(), bytes.len().to_string()),
            ],
            bytes.to_vec(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(response.status_code, 400);
    let error: crate::api::Status = serde_json::from_slice(&response_data(response)).unwrap();
    assert_eq!(error.code, 400);
    assert!(!error.message.contains("provider-token"));
    assert!(!error.message.contains("/private/path"));
    assert_eq!(
        std::fs::read_to_string(config_path).unwrap(),
        original_config
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("secrets.toml")).unwrap(),
        original_secrets
    );
    assert_eq!(
        std::fs::read_dir(directory.join(".backups"))
            .unwrap()
            .count(),
        0
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn config_http_rejects_empty_oversized_and_truncated_uploads() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-config-http-length-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let config_path = directory.join("config.toml");
    std::fs::write(&config_path, "host = \"localhost\"\n").unwrap();
    let state = ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    for (length, expected_status) in [(0, 400), (1_073_741_825, 413), (10, 400), (1, 400)] {
        let response = handle_request(
            &Request::fake_http(
                "POST",
                "/config/apply",
                vec![
                    ("Content-Type".to_owned(), "application/zip".to_owned()),
                    ("Content-Length".to_owned(), length.to_string()),
                ],
                b"no".to_vec(),
            ),
            &router_tx,
            &state,
        );
        assert_eq!(response.status_code, expected_status, "length {length}");
    }
    assert_eq!(
        std::fs::read_dir(directory.join(".backups"))
            .unwrap()
            .count(),
        0
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn config_http_rejects_remote_user_role() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-backup-http-user-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).unwrap();
    let config_path = directory.join("config.toml");
    std::fs::write(&config_path, "[storage]\nlong_term_max_gb = 10\n").unwrap();
    let mut state =
        ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap());
    state.require_secure_remote = false;
    let issued = state
        .access_manager
        .create_credential("Viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let remote = SocketAddr::from(([203, 0, 113, 8], 42_000));
    for (method, path) in [("GET", "/config/export"), ("POST", "/config/apply")] {
        let response = handle_request(
            &Request::fake_http_from(
                remote,
                method,
                path,
                vec![(
                    "Authorization".to_owned(),
                    format!("Bearer {}", issued.access_key.canonical()),
                )],
                Vec::new(),
            ),
            &router_tx,
            &state,
        );
        assert_eq!(response.status_code, 403, "{method} {path}");
    }
    assert_eq!(
        std::fs::read_dir(directory.join(".backups"))
            .unwrap()
            .count(),
        0
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn config_http_preflight_advertises_one_complete_method_set() {
    let mut state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let rejected = handle_request(
        &Request::fake_http(
            "OPTIONS",
            "/config/apply",
            vec![("Origin".to_owned(), "http://localhost".to_owned())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(rejected.status_code, 403);
    assert!(
        rejected
            .headers
            .iter()
            .all(|(name, _)| !name.eq_ignore_ascii_case("Access-Control-Allow-Methods"))
    );

    state.allowed_origins = Arc::new(HashSet::from(["http://localhost".to_owned()]));
    let allowed = handle_request(
        &Request::fake_http(
            "OPTIONS",
            "/config/apply",
            vec![("Origin".to_owned(), "http://localhost".to_owned())],
            Vec::new(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(allowed.status_code, 204);
    let methods = allowed
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("Access-Control-Allow-Methods"))
        .map(|(_, value)| value.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(methods, ["GET, POST, OPTIONS"]);
}

#[test]
fn config_http_audits_rejected_zip_requests() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-backup-http-audit-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).unwrap();
    let config_path = directory.join("config.toml");
    std::fs::write(&config_path, "[storage]\nlong_term_max_gb = 10\n").unwrap();
    let state = ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let response = handle_request(
        &Request::fake_http(
            "POST",
            "/config/apply",
            vec![("Content-Type".to_owned(), "text/plain".to_owned())],
            b"not a ZIP".to_vec(),
        ),
        &router_tx,
        &state,
    );

    assert_eq!(response.status_code, 415);
    assert!(
        state
            .access_manager
            .list_audit(10)
            .iter()
            .any(|event| { event.action == "config_apply" && event.result == "failed" })
    );
    let response = handle_request(
        &Request::fake_http(
            "POST",
            "/config/apply",
            vec![("Content-Type".to_owned(), "application/zip".to_owned())],
            b"not a ZIP".to_vec(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(response.status_code, 411);
    assert!(
        state
            .access_manager
            .list_audit(10)
            .iter()
            .any(|event| { event.action == "config_apply" && event.result == "failed" })
    );
    let metrics = state
        .backup_manager
        .as_ref()
        .unwrap()
        .metric_snapshot(1_000)
        .unwrap();
    assert_eq!(metrics.operation_successes, 0);
    assert_eq!(metrics.operation_failures, 2);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn config_http_errors_are_typed_and_hide_internal_details() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-backup-http-errors-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir(&directory).unwrap();
    let config_path = directory.join("config.toml");
    std::fs::write(&config_path, "[storage]\nlong_term_max_gb = 10\n").unwrap();
    let state = ServerState::empty().with_backup_manager(BackupManager::open(config_path).unwrap());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let response = handle_request(
        &Request::fake_http(
            "POST",
            "/config/apply",
            vec![("Content-Type".to_owned(), "text/plain".to_owned())],
            b"private/path/token".to_vec(),
        ),
        &router_tx,
        &state,
    );
    assert_eq!(response.status_code, 415);
    let error: crate::api::Status = serde_json::from_slice(&response_data(response)).unwrap();
    assert_eq!(error.code, 415);
    assert!(!error.message.contains("private"));

    let response = backup_error_from_anyhow(anyhow::anyhow!(
        "database /private/path contains provider-token"
    ));
    assert_eq!(response.status_code, 500);
    let body = String::from_utf8(response_data(response)).unwrap();
    assert!(!body.contains("/private/path"));
    assert!(!body.contains("provider-token"));
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn logging_subscribe_command_replays_after_sequence_over_webrtc() {
    let (state, logging, dispatch, filter_file) = logging_test_state("trace");
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    tracing::dispatcher::with_default(&dispatch, || {
        tracing::info!(target: "keeppeek::test", "streamed");
    });
    let session_id = SessionId::from_u64(9003);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(session_id, local_test_session());
    let notifications = state.webrtc.stage_test_api_session(session_id, 16);
    let handler = ServerControlHandler::new(state, router_tx);
    let response = handler
        .handle_for_session(
            session_id,
            proto::Request {
                request_id: 1,
                command: Some(control_request::Command::LoggingCommand(
                    proto::LoggingCommand {
                        action: Some(logging_command::Action::SubscribeLogs(
                            proto::SubscribeLogs {
                                after_sequence: Some(0),
                                tail: 20,
                            },
                        )),
                    },
                )),
            },
        )
        .response;
    assert!(matches!(
        response.result,
        Some(control_response::Result::Ok(_))
    ));
    let event = notifications
        .recv_notification_timeout(Duration::from_secs(2))
        .expect("expected replayed LogStreamEvent");
    let Some(proto::notification::Event::LogStreamEvent(stream_event)) = event.event else {
        panic!("expected LogStreamEvent, got {event:?}");
    };
    let Some(proto::log_stream_event::Event::Entry(entry)) = stream_event.event else {
        panic!("expected log entry, got {stream_event:?}");
    };
    assert_eq!(entry.sequence, 1);
    assert_eq!(entry.message, "streamed");

    let unsub = handler
        .handle_for_session(
            session_id,
            proto::Request {
                request_id: 2,
                command: Some(control_request::Command::LoggingCommand(
                    proto::LoggingCommand {
                        action: Some(logging_command::Action::UnsubscribeLogs(
                            proto::UnsubscribeLogs {},
                        )),
                    },
                )),
            },
        )
        .response;
    assert!(matches!(
        unsub.result,
        Some(control_response::Result::Ok(_))
    ));
    logging.close_streams();
    std::fs::remove_dir_all(filter_file.path().parent().unwrap()).unwrap();
}

#[test]
fn health_command_returns_runtime_and_resource_sections() {
    let state = ServerState::empty();
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state, router_tx)
        .handle(proto::Request {
            request_id: 95,
            command: Some(control_request::Command::HealthCommand(
                proto::HealthCommand {
                    action: Some(health_command::Action::Get(proto::GetHealth {})),
                },
            )),
        })
        .response;

    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("health command must succeed");
    };
    let Some(control_ok::Result::HealthResult(health)) = ok.result else {
        panic!("health command must return a typed snapshot");
    };
    assert!(matches!(health.status.as_str(), "healthy" | "degraded"));
    let system = health.system.expect("health must include system evidence");
    let process = system
        .process
        .expect("health must include process evidence");
    assert_eq!(process.pid, std::process::id());
    assert!(process.cpu_capacity_percent.is_some());
    assert!(process.cpu_core_equivalents.is_some());
    assert!(process.memory_capacity_percent.is_some());
    assert!(system.memory.is_some());
    let storage = health
        .storage
        .expect("health must include storage evidence");
    assert!(storage.demand.is_some());
    assert!(storage.minimum_free_bytes > 0);
    let safety = storage
        .safety
        .expect("health must include storage safety evidence");
    assert_eq!(safety.pressure, "normal");
    assert_eq!(safety.recording_state, "active");
    assert!(health.webrtc.is_some());
}

#[test]
fn metrics_route_includes_native_events_before_video_health_arrives() {
    let state = ServerState::empty();
    let config: CameraConfig = toml::from_str(
        "ip='192.0.2.1'\nname='front'\nusername='private-user'\npassword='private-password'",
    )
    .unwrap();
    state.upsert_camera(camera_entry(&config, None));
    state.health.events.record_kind(config.ip, "digital_input");
    assert!(state.health.snapshot().is_empty());
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let request = Request::fake_http("GET", "/metrics", Vec::new(), Vec::new());
    let response = handle_request(&request, &router_tx, &state);
    assert_eq!(response.status_code, 200);
    let body = String::from_utf8(response_data(response)).unwrap();
    assert!(body.contains("# TYPE keeppeek_camera_events_pulls counter"));
    assert!(body.contains(
        "keeppeek_camera_events_pull_capable{camera_id=\"192.0.2.1\",camera_name=\"front\"} 0"
    ));
    assert!(!body.contains("private-user"));
    assert!(!body.contains("private-password"));
    assert!(!body.contains("digital_input"));
    assert_eq!(router_thread.join().unwrap(), 1);
}

#[test]
fn metrics_route_returns_prometheus_text_exposition() {
    let state = ServerState::empty();
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let request = Request::fake_http("GET", "/metrics", Vec::new(), Vec::new());

    let response = handle_request(&request, &router_tx, &state);

    assert_eq!(response.status_code, 200);
    assert!(response.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("Content-Type")
            && value == "text/plain; version=0.0.4; charset=utf-8"
    }));
    let body = String::from_utf8(response_data(response)).unwrap();
    assert!(body.contains("# HELP keeppeek_server_info"));
    assert!(body.contains("# TYPE keeppeek_ingress_frames counter"));
    assert!(body.contains("keeppeek_ingress_frames_total 0"));
    assert!(body.contains("keeppeek_system_memory_total_bytes"));
    assert!(body.contains("keeppeek_webrtc_active_sessions"));
    assert!(body.contains("keeppeek_storage_minimum_free_bytes"));
    assert!(body.contains("keeppeek_storage_pressure_state 0"));
    assert!(body.contains("keeppeek_storage_recording_paused 0"));
    assert!(body.contains("keeppeek_storage_last_cleanup_files_removed 0"));
    assert!(body.contains("keeppeek_external_analysis_sessions_active 0"));
    assert!(body.contains("keeppeek_external_analysis_media_subscriptions_active 0"));
    assert!(body.contains("keeppeek_external_analysis_event_subscriptions_active 0"));
    assert!(body.contains("keeppeek_external_analysis_event_delivery_queue_depth 0"));
    assert!(body.contains("keeppeek_external_analysis_event_delivery_pending_bytes 0"));
    assert!(body.contains("keeppeek_external_analysis_event_delivery_drops_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publications_active 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_staged_bytes 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_starts_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_commits_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_aborts_total 0"));
    assert!(body.contains("keeppeek_external_analysis_publish_events_accepted_total 0"));
    assert!(body.contains("keeppeek_external_analysis_publish_events_rate_limited_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_rate_limited_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_expirations_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_rejections_total 0"));
    assert!(body.contains("keeppeek_external_analysis_event_publication_storage_failures_total 0"));
    assert!(body.contains(
        "keeppeek_external_analysis_event_publication_commit_latency_milliseconds{quantile=\"p50\"} 0"
    ));
    assert!(body.contains(
        "keeppeek_external_analysis_event_publication_commit_latency_milliseconds{quantile=\"p95\"} 0"
    ));
    assert!(body.contains("keeppeek_external_analysis_worker_reports_total 0"));
    assert!(body.contains("keeppeek_external_analysis_worker_keepalives_total 0"));
    assert!(body.contains("keeppeek_external_analysis_workers_active 0"));
    assert_eq!(router_thread.join().unwrap(), 1);
}

#[test]
fn recording_coverage_route_pages_one_catalog_revision() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-recording-coverage-route-{}",
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let catalog_handle = catalog.handle();
    let camera = |ip: &str, name: &str| CameraConfig {
        events: Default::default(),
        ip: ip.parse().unwrap(),
        name: Some(name.to_owned()),
        display_name: Some(name.replace('-', " ")),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::Main,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let camera_configs = HashMap::from([
        (
            "Exterior".to_owned(),
            vec![camera("192.0.2.10", "front-door")],
        ),
        (
            "Interior".to_owned(),
            vec![camera("192.0.2.11", "workshop")],
        ),
    ]);
    let state = ServerState::new(
        &Config::default(),
        &camera_configs,
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    )
    .with_recording_catalog(catalog_handle.clone());
    let end_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let start_ms = end_ms.saturating_sub(60_000);
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state.clone(), router_tx)
        .handle(proto::Request {
            request_id: 1,
            command: Some(control_request::Command::RecordingCoverageCommand(
                proto::RecordingCoverageCommand {
                    action: Some(proto::recording_coverage_command::Action::Get(
                        proto::GetRecordingCoverage {
                            start_ms: Some(start_ms),
                            end_ms: Some(end_ms),
                            page_size: Some(1),
                            ..Default::default()
                        },
                    )),
                },
            )),
        })
        .response;
    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("RecordingCoverageCommand must succeed");
    };
    let Some(control_ok::Result::RecordingCoverageResult(first)) = ok.result else {
        panic!("expected RecordingCoverageResult");
    };
    assert_eq!(first.cameras.len(), 1);
    assert_eq!(first.groups, vec!["Exterior", "Interior"]);
    let first_camera_id = first.cameras[0].camera_id.clone();
    assert_eq!(first.cameras[0].streams[0].coverage_percent, 0.0);
    let token = first.next_page_token.expect("expected next_page_token");

    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let metrics = handle_request(
        &Request::fake_http("GET", "/metrics", Vec::new(), Vec::new()),
        &router_tx,
        &state,
    );
    assert_eq!(metrics.status_code, 200);
    assert_eq!(router_thread.join().unwrap(), 1);
    let metrics = String::from_utf8(response_data(metrics)).unwrap();
    assert!(metrics.contains("keeppeek_recording_coverage_snapshot_available 1"));
    assert!(metrics.contains(&format!(
        "keeppeek_recording_coverage_ratio{{camera_id=\"{first_camera_id}\""
    )));
    assert!(metrics.contains("stream=\"main\"} 0"));

    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state.clone(), router_tx)
        .handle(proto::Request {
            request_id: 2,
            command: Some(control_request::Command::RecordingCoverageCommand(
                proto::RecordingCoverageCommand {
                    action: Some(proto::recording_coverage_command::Action::Get(
                        proto::GetRecordingCoverage {
                            page_token: Some(token.clone()),
                            ..Default::default()
                        },
                    )),
                },
            )),
        })
        .response;
    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("paged RecordingCoverageCommand must succeed");
    };
    let Some(control_ok::Result::RecordingCoverageResult(second)) = ok.result else {
        panic!("expected RecordingCoverageResult");
    };
    assert_eq!(second.cameras.len(), 1);
    assert!(second.next_page_token.is_none());

    catalog_handle
        .upsert_recording(crate::storage::CatalogRecording {
            id: "revision-change".to_owned(),
            stream_id: "front-door/main".to_owned(),
            source_id: Some("192.0.2.10".to_owned()),
            logical_stream_id: Some("main".to_owned()),
            started_at_ms: start_ms,
            ended_at_ms: None,
            path: directory
                .join("revision-change.mp4.active")
                .to_string_lossy()
                .into_owned(),
            init_offset: 0,
            init_len: 8,
            finalized: false,
        })
        .unwrap();
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state.clone(), router_tx)
        .handle(proto::Request {
            request_id: 3,
            command: Some(control_request::Command::RecordingCoverageCommand(
                proto::RecordingCoverageCommand {
                    action: Some(proto::recording_coverage_command::Action::Get(
                        proto::GetRecordingCoverage {
                            page_token: Some(token),
                            ..Default::default()
                        },
                    )),
                },
            )),
        })
        .response;
    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Error(error)) = response.result else {
        panic!("stale page_token must return conflict error");
    };
    assert_eq!(error.code, proto::ErrorCode::Rejected as i32);

    drop(state);
    drop(catalog_handle);
    catalog.shutdown();
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn health_command_reports_bytes_for_a_custom_recording_catalog_path() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-custom-catalog-health-{}",
        rand::random::<u64>()
    ));
    let catalog_path = directory.join("metadata/recordings.db");
    std::fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
    std::fs::write(&catalog_path, b"catalog").unwrap();
    let config = Config {
        host: "0.0.0.0".to_owned(),
        port: 3000,
        storage: StorageToml {
            recording_catalog_path: Some(catalog_path.to_string_lossy().into_owned()),
            ..StorageToml::default()
        },
        ..Config::default()
    };
    let storage = StorageConfig::from_toml(&config.storage);
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state, router_tx)
        .handle(proto::Request {
            request_id: 97,
            command: Some(control_request::Command::HealthCommand(
                proto::HealthCommand {
                    action: Some(health_command::Action::Get(proto::GetHealth {})),
                },
            )),
        })
        .response;

    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("health command must succeed");
    };
    let Some(control_ok::Result::HealthResult(health)) = ok.result else {
        panic!("health command must return a typed snapshot");
    };
    assert_eq!(
        health.storage.and_then(|storage| storage.catalog_bytes),
        Some(7)
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn configured_camera_capabilities_are_visible_while_lifecycle_is_starting() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.10".parse().unwrap(),
        name: Some("north".to_owned()),
        display_name: Some("North Courtyard".to_owned()),
        manufacturer: None,
        username: "operator".to_owned(),
        password: "secret".to_owned(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Auto,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let camera_configs = HashMap::from([("cameras".to_owned(), vec![camera])]);

    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );

    let (mut router, router_tx) = crate::runtime::Router::new().unwrap();
    router_tx
        .send(RouterMessage::WorkerEvent(
            crate::runtime::WorkerEvent::StatusChanged(crate::api::CameraStatus {
                id: crate::api::CameraId::new("north"),
                lifecycle: crate::api::CameraLifecycle::Starting,
                expected_streams: Vec::new(),
                connected_streams: Vec::new(),
                last_error: None,
            }),
        ))
        .unwrap();
    assert_eq!(router.wait_and_drain(Some(Duration::ZERO)).unwrap(), 1);

    let handler = ServerControlHandler::new(state, router_tx);
    let capabilities = handler
        .initial_capabilities(SessionId::from_u64(0))
        .expect("server handler must provide initial capabilities");
    let camera = capabilities
        .cameras
        .iter()
        .find(|camera| camera.source_id == "192.0.2.10")
        .expect("configured camera must be advertised while starting");
    assert_eq!(camera.display_name, "North Courtyard");
    let stored_source = capabilities
        .stored_media_sources
        .iter()
        .find(|source| source.source_id == "192.0.2.10")
        .expect("configured camera streams must be advertised while starting");
    assert_eq!(stored_source.streams.len(), 2);

    let router_thread = spawn_router_query_worker(router);
    let settings = handler
        .handle(proto::Request {
            request_id: 89,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Get(
                        proto::GetCameraConfigurations {},
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = settings.result else {
        panic!("camera configuration get must succeed");
    };
    let Some(control_ok::Result::CameraConfigurationResult(result)) = ok.result else {
        panic!("camera configuration get must return settings");
    };
    assert_eq!(result.cameras.len(), 1);
    assert_eq!(
        result.cameras[0].display_name.as_deref(),
        Some("North Courtyard")
    );
    assert_eq!(result.cameras[0].health.as_deref(), Some("starting"));
    assert!(result.cameras[0].username_configured);
    assert!(result.cameras[0].password_configured);
    assert_eq!(router_thread.join().unwrap(), 1);
}

#[test]
fn onvif_metadata_enrichment_updates_camera_identity_and_profiles() {
    let config = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.81".parse().unwrap(),
        name: Some("front_gate".to_owned()),
        display_name: Some("Front Gate".to_owned()),
        manufacturer: None,
        username: "operator".to_owned(),
        password: "camera-password".to_owned(),
        onvif_port: Some(8000),
        http_port: Some(80),
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::ReoProto,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let configs = HashMap::from([("cameras".to_owned(), vec![config.clone()])]);
    let state = ServerState::new(
        &Config::default(),
        &configs,
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    )
    .with_test_camera_catalog(
        TestCameraCatalog::new([crate::test_support::TestCatalogCamera::new(
            "reolink-rlc-820a",
            "Reolink",
            "RLC-820A",
        )])
        .unwrap(),
    );
    let probe = crate::cameras::ProbedOnvifCamera {
        onvif_port: 8000,
        hostname: None,
        mac_address: None,
        ports: crate::cameras::CameraPorts::default(),
        scopes: Vec::new(),
        event_service: None,
        device: crate::cameras::DeviceInfo {
            manufacturer: Some("Manufacturer".to_owned()),
            model: Some("RLC-820A".to_owned()),
            firmware_version: Some("v3.1".to_owned()),
            serial_number: Some("serial-81".to_owned()),
            hardware_id: Some("IPC".to_owned()),
            p2p_uid: None,
        },
        profiles: vec![crate::cameras::MediaProfile {
            token: "main".to_owned(),
            name: "Main".to_owned(),
            stream_uri: None,
            snapshot_uri: None,
            video: Some(crate::cameras::VideoConfig {
                encoding: crate::cameras::VideoEncoding::H265,
                width: 3840,
                height: 2160,
                framerate: 25.0,
                bitrate_kbps: Some(8192),
                quality: None,
                gov_length: Some(25),
                h264_profile: None,
            }),
            audio: None,
        }],
        ptz: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
    };

    let previous = state.camera("192.0.2.81").unwrap();
    state.apply_camera_metadata(&previous, &probe);

    let camera = state.camera("192.0.2.81").unwrap();
    assert_eq!(camera.info.manufacturer.as_deref(), Some("Reolink"));
    assert_eq!(camera.info.model.as_deref(), Some("RLC-820A"));
    assert_eq!(camera.info.firmware_version.as_deref(), Some("v3.1"));
    assert_eq!(camera.info.serial_number.as_deref(), Some("serial-81"));
    assert_eq!(camera.info.hardware_id.as_deref(), Some("IPC"));
    assert_eq!(camera.info.profiles[0].encoding.as_deref(), Some("h265"));
    assert_eq!(
        camera.info.profiles[0].resolution.as_deref(),
        Some("3840x2160")
    );
    state.upsert_camera(camera_entry(&config, None));
    state.apply_camera_metadata(&previous, &probe);
    assert!(state.camera("192.0.2.81").unwrap().info.model.is_none());
}

#[test]
fn identified_camera_enriches_missing_fields_ports_and_profiles_from_database() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let mut camera_cfg =
        test_camera_config("192.0.2.82", Some("Annke C800"), CameraBackend::Retina);
    camera_cfg.manufacturer = Some("Annke".to_owned());
    let state = ServerState::new(
        &config,
        &HashMap::from([("cameras".to_owned(), vec![camera_cfg])]),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_camera_database(Arc::new(CameraDatabase::load_embedded().unwrap()));

    let previous = state.camera("192.0.2.82").unwrap();
    let identified = crate::cameras::identify::IdentifiedCamera {
        device: crate::cameras::DeviceInfo {
            manufacturer: Some("ANNKE".to_owned()),
            model: Some("I91BM".to_owned()),
            firmware_version: Some("V5.7.1".to_owned()),
            serial_number: Some("SN91BM".to_owned()),
            hardware_id: None,
            p2p_uid: None,
        },
        hostname: Some("Backyard".to_owned()),
        mac_address: Some("44:19:B6:AA:BB:CC".to_owned()),
        ports: crate::cameras::CameraPorts {
            http: Some(80),
            https: None,
            rtsp: None,
            onvif: None,
            media: None,
        },
        profiles: Vec::new(),
        ptz: None,
        event_service: None,
        clues: Vec::new(),
        onvif_answered: false,
    };

    state.apply_identified_camera(&previous, &identified);
    let updated = state.camera("192.0.2.82").unwrap();
    let info = state.camera_info(&updated);
    assert_eq!(info.manufacturer.as_deref(), Some("Annke"));
    assert_eq!(info.model.as_deref(), Some("C800 I91BM"));
    assert_eq!(info.firmware_version.as_deref(), Some("V5.7.1"));
    assert_eq!(info.serial_number.as_deref(), Some("SN91BM"));
    assert!(info.hardware_id.is_some());
    assert_eq!(info.hostname.as_deref(), Some("Backyard"));
    assert_eq!(info.mac_address.as_deref(), Some("44:19:B6:AA:BB:CC"));
    assert_eq!(info.ports.onvif, Some(80));
    assert_eq!(info.ports.rtsp, Some(554));
    assert_eq!(info.profiles[0].resolution.as_deref(), Some("3840x2160"));
    assert!(!info.capabilities.ptz);
    assert!(!info.capabilities.two_way_audio);
}

#[test]
fn identified_camera_propagates_onvif_ptz_to_entry_and_runtime_capabilities() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera_cfg = test_camera_config("192.0.2.83", Some("Tapo C225"), CameraBackend::Retina);
    let configured = HashMap::from([("cameras".to_owned(), vec![camera_cfg])]);
    let cameras = crate::cameras::configured_cameras(&configured);
    let state = ServerState::new(
        &config,
        &configured,
        &cameras,
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    let previous = state.camera("192.0.2.83").unwrap();
    assert!(!camera_control::ptz_capability(&previous).supported);

    let identified = crate::cameras::identify::IdentifiedCamera {
        ptz: Some(crate::cameras::PtzInfo {
            continuous_move: true,
            onvif: Some(crate::cameras::OnvifPtzInfo {
                service_url: "http://192.0.2.83:2020/onvif/ptz_service".to_owned(),
                profile_token: "profile_1".to_owned(),
                node_token: Some("node_1".to_owned()),
            }),
            ..crate::cameras::PtzInfo::default()
        }),
        onvif_answered: true,
        ..crate::cameras::identify::IdentifiedCamera::default()
    };
    state.apply_identified_camera(&previous, &identified);
    let updated = state.camera("192.0.2.83").unwrap();
    assert!(updated.info.capabilities.ptz);
    assert!(
        updated
            .runtime_camera
            .as_ref()
            .and_then(|runtime| runtime.ptz.as_ref())
            .and_then(|ptz| ptz.onvif.as_ref())
            .is_some()
    );
    let ptz_cap = camera_control::ptz_capability(&updated);
    assert!(ptz_cap.supported);
    assert!(ptz_cap.continuous);
}

#[test]
fn apply_identified_camera_preserves_onvif_ptz_without_initial_runtime_camera() {
    for (ip, manufacturer, model, expected_zoom) in [
        ("192.0.2.84", "TP-Link", "Tapo C200", false),
        ("192.0.2.85", "Generic", "Dome PTZ", true),
    ] {
        let camera_cfg = test_camera_config(ip, Some(model), CameraBackend::Retina);
        let state = ServerState::empty();
        state.upsert_camera(camera_entry(&camera_cfg, None));
        let previous = state.camera(ip).unwrap();
        assert!(previous.runtime_camera.is_none());
        assert!(!camera_control::ptz_capability(&previous).supported);

        let identified = crate::cameras::identify::IdentifiedCamera {
            device: crate::cameras::DeviceInfo {
                manufacturer: Some(manufacturer.to_owned()),
                model: Some(model.to_owned()),
                ..crate::cameras::DeviceInfo::default()
            },
            ptz: Some(crate::cameras::PtzInfo {
                continuous_move: true,
                onvif: Some(crate::cameras::OnvifPtzInfo {
                    service_url: format!("http://{ip}:2020/onvif/ptz_service"),
                    profile_token: "profile_1".to_owned(),
                    node_token: Some("node_1".to_owned()),
                }),
                ..crate::cameras::PtzInfo::default()
            }),
            onvif_answered: true,
            ..crate::cameras::identify::IdentifiedCamera::default()
        };
        state.apply_identified_camera(&previous, &identified);
        let updated = state.camera(ip).unwrap();
        assert!(updated.info.capabilities.ptz);
        assert!(
            updated
                .runtime_camera
                .as_ref()
                .and_then(|runtime| runtime.ptz.as_ref())
                .and_then(|ptz| ptz.onvif.as_ref())
                .is_some()
        );
        assert_eq!(camera_control::ptz_transport_label(&updated), "onvif");
        let ptz_cap = camera_control::ptz_capability(&updated);
        assert!(ptz_cap.supported);
        assert!(ptz_cap.continuous);
        assert!(ptz_cap.presets);
        assert_eq!(ptz_cap.zoom, expected_zoom);
    }
}

fn test_camera_config(
    ip: &str,
    display_name: Option<&str>,
    backend: CameraBackend,
) -> CameraConfig {
    CameraConfig {
        events: Default::default(),
        ip: ip.parse().unwrap(),
        name: None,
        display_name: display_name.map(ToOwned::to_owned),
        manufacturer: None,
        username: "admin".to_owned(),
        password: "secret".to_owned(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    }
}

#[test]
fn configured_profiles_reflect_observed_live_h265_codec_over_stale_onvif_h264() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera = test_camera_config("192.0.2.121", None, CameraBackend::ReoProto);
    let state = ServerState::new(
        &config,
        &HashMap::from([("cameras".to_owned(), vec![camera])]),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    let entry = state.camera("192.0.2.121").unwrap();
    let stale_onvif = crate::cameras::ProbedOnvifCamera {
        onvif_port: 8000,
        hostname: None,
        mac_address: None,
        ports: crate::cameras::CameraPorts::default(),
        scopes: Vec::new(),
        event_service: None,
        device: crate::cameras::DeviceInfo::default(),
        profiles: vec![crate::cameras::MediaProfile {
            token: "Profile000".to_owned(),
            name: "Profile000_MainStream".to_owned(),
            stream_uri: None,
            snapshot_uri: None,
            video: Some(crate::cameras::VideoConfig {
                encoding: crate::cameras::VideoEncoding::H264,
                width: 3840,
                height: 2160,
                framerate: 25.0,
                bitrate_kbps: Some(8192),
                quality: None,
                gov_length: Some(25),
                h264_profile: Some("Main".to_owned()),
            }),
            audio: None,
        }],
        ptz: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
    };
    state.apply_camera_metadata(&entry, &stale_onvif);
    let refreshed = state.camera("192.0.2.121").unwrap();
    assert_eq!(refreshed.info.profiles[0].encoding.as_deref(), Some("h264"));

    let stream = crate::stats::StreamHealthReport {
        report: crate::stats::StreamReport {
            kind: "video_main".to_owned(),
            session_duration_ms: 1_000,
            codec: Some("h265".to_owned()),
            resolution: Some("3840x2160".to_owned()),
            fps: 25.0,
            expected_fps: 25.0,
            kf_fps: 1.0,
            kbps: 8_000.0,
            max_frame_kb: 200.0,
            gap_min_ms: 39.0,
            gap_avg_ms: 40.0,
            gap_max_ms: 45.0,
            jitter_samples: 10,
            jitter_p50_ms: 40.0,
            jitter_p99_ms: 44.0,
            frames: Some(25),
            bytes: Some(1_000_000),
            keyframes: Some(1),
            reconnects: Some(0),
            drops: Some(0),
            errors: Some(0),
        },
        updated_at_ms: 1_000,
        report_age_ms: 10,
        frame_updated_at_ms: Some(1_000),
        frame_age_ms: Some(10),
        keyframe_updated_at_ms: Some(1_000),
        keyframe_age_ms: Some(10),
        recent_reconnects: 0,
        recent_drops: 0,
        recent_errors: 0,
    };
    let context = CameraProjectionContext {
        router_status: None,
        recording_health: &HashMap::new(),
        battery_wake: None,
        storage_config: &storage,
        uptime_seconds: 10,
        session_grace: false,
    };
    let info = state.camera_info(&refreshed);
    let health = project_camera_snapshot(&refreshed, info, vec![stream], &context);
    assert_eq!(
        health.configured_profiles[0].encoding.as_deref(),
        Some("h265")
    );
    assert_eq!(health.configured_profiles[0].h264_profile, None);

    state.apply_reolink_profiles(
        &refreshed,
        &[crate::cameras::MediaProfile {
            token: "0_main".to_owned(),
            name: "mainStream".to_owned(),
            stream_uri: None,
            snapshot_uri: None,
            video: Some(crate::cameras::VideoConfig {
                encoding: crate::cameras::VideoEncoding::H265,
                width: 3840,
                height: 2160,
                framerate: 25.0,
                bitrate_kbps: Some(8192),
                quality: None,
                gov_length: Some(1),
                h264_profile: Some("High".to_owned()),
            }),
            audio: None,
        }],
    );
    let updated = state.camera("192.0.2.121").unwrap();
    assert_eq!(updated.info.profiles[0].encoding.as_deref(), Some("h265"));
    assert_eq!(updated.info.profiles[0].h264_profile, None);
}

#[test]
fn free_text_event_search_matches_configured_camera_display_names() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-camera-name-search-{}",
        rand::random::<u64>()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
    let handle = catalog.handle();
    for (id, camera_id, start_time_ms) in [
        ("ev-front", "192.0.2.10", 1_000_000_i64),
        ("ev-back", "192.0.2.20", 1_000_500_i64),
    ] {
        handle
            .insert_event(TimelineEvent {
                id: id.to_owned(),
                revision: 1,
                camera_id: camera_id.to_owned(),
                stream: Some("main".to_owned()),
                source: EventSource::KeepPeek,
                kind: "person".to_owned(),
                start_time_ms,
                end_time_ms: Some(start_time_ms + 100),
                confidence: Some(0.95),
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "person".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
    }
    let thumbnail_root = directory.join("event-thumbnails");
    std::fs::create_dir_all(&thumbnail_root).unwrap();
    let event_store = EventStore::new(handle.clone(), &thumbnail_root, 0).unwrap();

    let front = test_camera_config("192.0.2.10", Some("Front Gate"), CameraBackend::Auto);
    let back = test_camera_config("192.0.2.20", Some("Backyard"), CameraBackend::Auto);

    let config = Config::default();
    let storage = StorageConfig::default();
    let mut state = ServerState::new(
        &config,
        &HashMap::from([("cameras".to_owned(), vec![front, back])]),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    state.catalog = Some(handle);
    state.events = Some(event_store);

    let access = crate::access::CameraAccess::unrestricted();
    let run_query = |query_id: &str, search: proto::query_events::Search| -> Vec<String> {
        let (_, messages) = query_events(
            &state,
            proto::QueryEvents {
                query_id: query_id.to_owned(),
                search: Some(search),
                stream_id: "main".to_owned(),
                start_time: Some(millis_timestamp(999_000)),
                end_time: Some(millis_timestamp(1_002_000)),
                page_size: 10,
                channel: proto::DataChannelKind::ReliableData as i32,
                ..Default::default()
            },
            &access,
            None,
            event_search::EventSearchQueryPrincipal {
                is_admin: true,
                policy_revision: 0,
                workflow_actor: None,
            },
            None,
        )
        .unwrap();
        messages
            .into_iter()
            .filter_map(|message| {
                let Some(proto::message::Message::EventSearch(search_message)) =
                    message.message.message
                else {
                    return None;
                };
                let Some(proto::event_search_message::Message::Result(result)) =
                    search_message.message
                else {
                    return None;
                };
                result.hit.map(|hit| hit.event_id)
            })
            .collect()
    };

    assert_eq!(
        run_query(
            "meta-front-gate",
            proto::query_events::Search::Metadata(proto::EventMetadataSearch {
                source_ids: vec!["192.0.2.10".to_owned(), "192.0.2.20".to_owned()],
                text: Some("Front Gate".to_owned()),
                ..Default::default()
            }),
        ),
        vec!["ev-front".to_owned()]
    );
    assert!(
        run_query(
            "meta-back-only",
            proto::query_events::Search::Metadata(proto::EventMetadataSearch {
                source_ids: vec!["192.0.2.20".to_owned()],
                text: Some("Front Gate".to_owned()),
                ..Default::default()
            }),
        )
        .is_empty()
    );
    assert_eq!(
        run_query(
            "text-front-gate",
            proto::query_events::Search::Text(proto::EventTextSearch {
                query: "front gate".to_owned(),
                field: None,
            }),
        ),
        vec!["ev-front".to_owned()]
    );
    assert_eq!(
        run_query(
            "adv-front-gate",
            proto::query_events::Search::Advanced(proto::EventAdvancedSearch {
                expression_version: 1,
                expression: Some(proto::EventSearchExpression {
                    node: Some(proto::event_search_expression::Node::Predicate(
                        proto::EventSearchPredicate {
                            kind: Some(proto::event_search_predicate::Kind::Text(
                                proto::EventTextPredicate {
                                    prefix: "Front Gate".to_owned(),
                                    field: None,
                                },
                            )),
                        },
                    )),
                }),
                semantic: None,
                include_preview_keyframes: false,
            }),
        ),
        vec!["ev-front".to_owned()]
    );
    // Short/substring/IP fragments ("1", "192", "at") must never hijack cross-camera text search.
    for non_camera_query in ["1", "192", "at", "or"] {
        assert!(
            matching_camera_source_ids(
                &state,
                &["192.0.2.10".to_owned(), "192.0.2.20".to_owned()],
                &normalize_camera_query_text(non_camera_query),
            )
            .is_empty(),
            "expected query '{non_camera_query}' not to hijack camera matching"
        );
        assert!(
            run_query(
                &format!("meta-no-hijack-{non_camera_query}"),
                proto::query_events::Search::Metadata(proto::EventMetadataSearch {
                    source_ids: vec!["192.0.2.10".to_owned(), "192.0.2.20".to_owned()],
                    text: Some(non_camera_query.to_owned()),
                    ..Default::default()
                }),
            )
            .is_empty(),
            "metadata text search '{non_camera_query}' should not match untagged events"
        );
        assert!(
            run_query(
                &format!("text-no-hijack-{non_camera_query}"),
                proto::query_events::Search::Text(proto::EventTextSearch {
                    query: non_camera_query.to_owned(),
                    field: None,
                }),
            )
            .is_empty(),
            "free-text search '{non_camera_query}' should not match untagged events"
        );
    }

    // Single-word camera tokens ("argus" -> "Argus Solar") match camera names without
    // letting generic event kinds ("person") hijack cross-camera event queries.
    let argus = test_camera_config("192.0.2.30", Some("Argus Solar"), CameraBackend::Auto);
    let person_named = test_camera_config("192.0.2.31", Some("Person Porch"), CameraBackend::Auto);
    let name_state = ServerState::new(
        &config,
        &HashMap::from([("cameras".to_owned(), vec![argus, person_named])]),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    assert_eq!(
        matching_camera_source_ids(
            &name_state,
            &["192.0.2.30".to_owned(), "192.0.2.31".to_owned()],
            &normalize_camera_query_text("Argus"),
        ),
        vec!["192.0.2.30".to_owned()]
    );
    assert!(
        matching_camera_source_ids(
            &name_state,
            &["192.0.2.30".to_owned(), "192.0.2.31".to_owned()],
            &normalize_camera_query_text("person"),
        )
        .is_empty()
    );

    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn recording_capacity_estimate_includes_video_and_audio_bitrates() {
    let profiles = [
        ProfileSummary {
            name: "mainStream".to_owned(),
            stream: "main".to_owned(),
            encoding: None,
            resolution: None,
            framerate: None,
            bitrate_kbps: Some(8_000),
            gop: None,
            h264_profile: None,
            audio: Some(AudioProfileSummary {
                encoding: "aac".to_owned(),
                sample_rate: Some(48_000),
                bitrate_kbps: Some(64),
            }),
        },
        ProfileSummary {
            name: "subStream".to_owned(),
            stream: "sub".to_owned(),
            encoding: None,
            resolution: None,
            framerate: None,
            bitrate_kbps: Some(512),
            gop: None,
            h264_profile: None,
            audio: None,
        },
        ProfileSummary {
            name: "unknown".to_owned(),
            stream: "sub".to_owned(),
            encoding: None,
            resolution: None,
            framerate: None,
            bitrate_kbps: None,
            gop: None,
            h264_profile: None,
            audio: None,
        },
    ];

    let estimate = recording_capacity_estimate(profiles.iter(), 185_241_600_000);

    assert_eq!(estimate.estimated_bitrate_bps, 8_576_000);
    assert_eq!(estimate.bytes_per_day, 92_620_800_000);
    assert_eq!(estimate.known_streams, 2);
    assert_eq!(estimate.unknown_streams, 1);
    assert_eq!(estimate.estimated_retention_days, Some(2.0));
    assert!(recording_mode_includes_stream(
        CameraRecordingMode::EventBoost,
        "sub"
    ));
    assert!(!recording_mode_includes_stream(
        CameraRecordingMode::EventBoost,
        "main"
    ));
    assert!(recording_mode_includes_stream(
        CameraRecordingMode::Both,
        "main"
    ));
    assert!(!recording_mode_includes_stream(
        CameraRecordingMode::Off,
        "sub"
    ));
    assert!(!recording_mode_includes_stream(
        CameraRecordingMode::Off,
        "main"
    ));
}

#[test]
fn camera_snapshots_include_configured_transport_profiles_and_motion() {
    let config = Config::default();
    let storage = StorageConfig::default();
    let camera = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.41".parse().unwrap(),
        name: Some("fake-retina".to_owned()),
        display_name: Some("Fake Retina".to_owned()),
        manufacturer: None,
        username: "operator".to_owned(),
        password: "secret".to_owned(),
        onvif_port: Some(8000),
        http_port: Some(8080),
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Udp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let camera_configs = HashMap::from([("cameras".to_owned(), vec![camera])]);
    let state = ServerState::new(
        &config,
        &camera_configs,
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    );
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let handler = ServerControlHandler::new(state, router_tx);
    let capabilities = handler
        .initial_capabilities(SessionId::from_u64(0))
        .expect("server handler must provide initial capabilities");
    let camera = capabilities
        .cameras
        .iter()
        .find(|camera| camera.source_id == "192.0.2.41")
        .expect("configured camera must be advertised");
    assert_eq!(camera.web_url.as_deref(), Some("http://192.0.2.41:8080"));
    let stored = capabilities
        .stored_media_sources
        .iter()
        .find(|source| source.source_id == "192.0.2.41")
        .expect("configured camera streams must be advertised");
    assert_eq!(stored.streams.len(), 2);

    let router_thread = spawn_router_query_worker(router);
    let health = handler
        .handle(proto::Request {
            request_id: 103,
            command: Some(control_request::Command::HealthCommand(
                proto::HealthCommand {
                    action: Some(health_command::Action::Get(proto::GetHealth {})),
                },
            )),
        })
        .response;
    assert_eq!(router_thread.join().unwrap(), 1);
    let Some(control_response::Result::Ok(ok)) = health.result else {
        panic!("camera health read must succeed");
    };
    let Some(control_ok::Result::HealthResult(health)) = ok.result else {
        panic!("camera health read must return typed health");
    };
    let camera = health
        .cameras
        .iter()
        .find(|camera| camera.id == "192.0.2.41")
        .expect("configured camera health must be present");
    assert_eq!(camera.backend, "retina");
    assert_eq!(camera.transport, "udp");
    assert_eq!(camera.configured_profiles.len(), 2);

    let motion = handler
        .handle(proto::Request {
            request_id: 105,
            command: Some(control_request::Command::CameraControlCommand(
                proto::CameraControlCommand {
                    action: Some(camera_control_command::Action::GetMotionDetection(
                        proto::GetMotionDetection {
                            source_id: "192.0.2.41".to_owned(),
                        },
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = motion.result else {
        panic!("camera motion read must succeed");
    };
    let Some(control_ok::Result::MotionDetectionResult(motion)) = ok.result else {
        panic!("camera motion read must return motion evidence");
    };
    assert!(!motion.controllable);
}

#[test]
fn manufacturer_override_updates_live_info_and_persists_to_config() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-server-manufacturer-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("cameras.toml");
    crate::config::write_private_file(
        &config_path,
        br#"
            [cameras.back_yard]
            ip = "192.0.2.55"
            username = "operator"
            password = "secret"
        "#,
    )
    .unwrap();

    let mut state = ServerState::empty().with_camera_config_path(config_path.clone());
    state.cameras = Arc::new(RwLock::new(vec![CameraEntry {
        info: CameraInfo {
            id: "192.0.2.55".to_owned(),
            ip: "192.0.2.55".to_owned(),
            name: Some("Back Yard".to_owned()),
            manufacturer: Some("ONVIF".to_owned()),
            model: None,
            firmware_version: None,
            serial_number: None,
            hardware_id: None,
            hostname: None,
            mac_address: None,
            is_reolink: false,
            backend: "retina".to_owned(),
            transport: "tcp".to_owned(),
            web_url: "http://192.0.2.55".to_owned(),
            ports: CameraPorts::default(),
            capabilities: Default::default(),
            profiles: Vec::new(),
        },
        reported_manufacturer: Some("ONVIF".to_owned()),
        configuration: CameraConfig {
            events: Default::default(),
            ip: "192.0.2.55".parse().unwrap(),
            name: Some("back_yard".to_owned()),
            display_name: Some("Back Yard".to_owned()),
            manufacturer: None,
            username: "operator".to_owned(),
            password: "secret".to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Retina,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: Default::default(),
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        },
        groups: vec!["cameras".to_owned()],
        battery_uid: None,
        sleep_when_idle: false,
        recording_label: "back-yard".to_owned(),
        control: None,
        control_revision: Arc::new(()),
        talkback_probed: false,
        reolink_talk_probed: false,
        reolink_speaker_probed: false,
        reolink_profile_verified: false,
        reolink_talk_permitted: false,
        reolink_talk_duplex: crate::cameras::TalkbackDuplexMode::Unknown,
        reolink_talk_sample_rate_hz: None,
        tapo_talkback: None,
        hikvision: None,
        dahua: None,
        runtime_camera: None,
    }]));
    let updated =
        set_camera_manufacturer(&state, "192.0.2.55", Some("Hikvision".to_owned())).unwrap();
    assert_eq!(updated.manufacturer.as_deref(), Some("Hikvision"));
    let saved: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        saved["cameras"]["back_yard"]["manufacturer"].as_str(),
        Some("Hikvision")
    );

    let restored = set_camera_manufacturer(&state, "192.0.2.55", None).unwrap();
    assert_eq!(restored.manufacturer.as_deref(), Some("ONVIF"));
    let saved: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(
        saved["cameras"]["back_yard"]
            .as_table()
            .is_some_and(|camera| !camera.contains_key("manufacturer"))
    );

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn camera_entries_preserve_configuration_groups() {
    let front = CameraConfig {
        events: Default::default(),
        ip: "192.0.2.10".parse().unwrap(),
        name: Some("front".to_owned()),
        display_name: Some("Front Door".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: CameraRecordingMode::Main,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let camera_configs = HashMap::from([
        ("Exterior".to_owned(), vec![front.clone()]),
        ("Entrances".to_owned(), vec![front]),
    ]);
    let state = ServerState::new(
        &Config::default(),
        &camera_configs,
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    );

    assert_eq!(
        state.camera_entries()[0].groups,
        vec!["Entrances".to_owned(), "Exterior".to_owned()]
    );
}

#[test]
fn settings_camera_update_persists_manual_camera_without_returning_credentials() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-settings-camera-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(&config_path, b"[cameras]\n").unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);

    let saved_response = save_camera_settings(
        CameraSettingsUpdate {
            display_name: Some(Some("Manual Gate".to_owned())),
            manufacturer: Some(Some("Reolink".to_owned())),
            username: Some("operator".to_owned()),
            password: Some("not-in-the-response".to_owned()),
            onvif_port: Some(Some(8080)),
            main_rtsp_url: Some(Some("rtsp://192.0.2.77:8554/live/main".to_owned())),
            sub_rtsp_url: Some(Some("rtsp://192.0.2.77:8554/live/sub".to_owned())),
            backend: Some(CameraBackend::ReoProto),
            transport: Some(CameraTransport::Udp),
            record_generic_motion_events: Some(true),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    )
    .unwrap();
    assert_eq!(saved_response.camera.ip, "192.0.2.77");
    assert!(saved_response.camera.password_configured);
    assert!(saved_response.camera.record_generic_motion_events);
    assert!(saved_response.restart_required);
    assert_eq!(router_thread.join().unwrap(), 1);

    let cameras = crate::config::load_cameras(&config_path).unwrap();
    let config = &cameras["cameras"][0];
    assert_eq!(config.ip, "192.0.2.77".parse::<IpAddr>().unwrap());
    assert_eq!(config.password, "not-in-the-response");
    assert_eq!(config.display_name.as_deref(), Some("Manual Gate"));
    assert_eq!(config.backend, CameraBackend::ReoProto);
    assert_eq!(config.transport, CameraTransport::Udp);
    assert!(config.record_generic_motion_events);
    assert_eq!(
        config.main_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77:8554/live/main")
    );
    assert_eq!(
        config.sub_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77:8554/live/sub")
    );

    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let response = ServerControlHandler::new(state.clone(), router_tx)
        .handle(proto::Request {
            request_id: 91,
            command: Some(control_request::Command::CameraConfigurationCommand(
                proto::CameraConfigurationCommand {
                    action: Some(camera_configuration_command::Action::Get(
                        proto::GetCameraConfigurations {},
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("persisted camera settings read must succeed");
    };
    let Some(control_ok::Result::CameraConfigurationResult(result)) = ok.result else {
        panic!("persisted camera settings read must return configuration");
    };
    assert_eq!(result.cameras.len(), 1);
    assert_eq!(result.cameras[0].ip, "192.0.2.77");
    assert!(result.cameras[0].password_configured);
    assert!(result.cameras[0].record_generic_motion_events);
    assert_eq!(
        result.cameras[0].main_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77:8554/live/main")
    );
    assert_eq!(
        result.cameras[0].sub_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77:8554/live/sub")
    );
    assert_eq!(router_thread.join().unwrap(), 1);

    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    save_camera_settings(
        CameraSettingsUpdate {
            display_name: Some(Some("Updated Manual Gate".to_owned())),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    )
    .unwrap();
    assert_eq!(router_thread.join().unwrap(), 1);
    let cameras = crate::config::load_cameras(&config_path).unwrap();
    let config = &cameras["cameras"][0];
    assert_eq!(config.display_name.as_deref(), Some("Updated Manual Gate"));
    assert_eq!(config.password, "not-in-the-response");
    assert!(config.record_generic_motion_events);
    assert_eq!(
        config.main_rtsp_url.as_deref(),
        Some("rtsp://192.0.2.77:8554/live/main")
    );

    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    save_camera_settings(
        CameraSettingsUpdate {
            main_rtsp_url: Some(None),
            sub_rtsp_url: Some(None),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    )
    .unwrap();
    assert_eq!(router_thread.join().unwrap(), 1);
    let cameras = crate::config::load_cameras(&config_path).unwrap();
    let config = &cameras["cameras"][0];
    assert_eq!(config.main_rtsp_url, None);
    assert_eq!(config.sub_rtsp_url, None);

    delete_camera_settings(&state, "192.0.2.77", "").unwrap();
    assert!(
        crate::config::load_cameras(&config_path)
            .unwrap()
            .get("cameras")
            .is_none_or(Vec::is_empty)
    );

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn camera_settings_reject_stale_revision_without_overwriting_current_configuration() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-settings-camera-conflict-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        br#"
            [camera_defaults]
            username = "operator"
            password = "password"

            [cameras.front]
            ip = "192.0.2.77"
            display_name = "Front"
        "#,
    )
    .unwrap();
    let edit_start = configuration_revision(&crate::config::load_config(&config_path).unwrap());
    let mut current = crate::config::load_configuration_table(&config_path).unwrap();
    current.insert(
        "future_server_setting".to_owned(),
        toml::Value::String("keep-current".to_owned()),
    );
    crate::config::write_configuration_table(&config_path, &current).unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let Err(error) = save_camera_settings(
        CameraSettingsUpdate {
            expected_configuration_revision: edit_start.clone(),
            display_name: Some(Some("Stale name".to_owned())),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    ) else {
        panic!("a stale camera update must fail");
    };

    assert_eq!(error.code, proto::ErrorCode::Rejected);
    let detail = proto::ConfigurationError::decode(error.details[0].value.as_slice()).unwrap();
    assert_eq!(detail.code, proto::ConfigurationErrorCode::Conflict as i32);
    assert_ne!(detail.current_configuration_revision, edit_start);
    let saved = crate::config::load_configuration_table(&config_path).unwrap();
    assert_eq!(
        saved["future_server_setting"].as_str(),
        Some("keep-current")
    );
    assert_eq!(
        saved["cameras"]["front"]["display_name"].as_str(),
        Some("Front")
    );

    let Err(remove_error) = delete_camera_settings(&state, "192.0.2.77", &edit_start) else {
        panic!("a stale camera removal must fail");
    };
    let remove_detail =
        proto::ConfigurationError::decode(remove_error.details[0].value.as_slice()).unwrap();
    assert_eq!(
        remove_detail.code,
        proto::ConfigurationErrorCode::Conflict as i32
    );
    assert!(
        crate::config::load_configuration_table(&config_path).unwrap()["cameras"]["front"]
            .is_table()
    );

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn camera_edit_uses_persisted_defaults_when_live_configuration_is_stale() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-settings-camera-stale-runtime-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        br#"
            [camera_defaults]
            username = "operator"
            password = "password"

            [cameras.front]
            ip = "192.0.2.77"
        "#,
    )
    .unwrap();
    let config = crate::config::load_config(&config_path).unwrap();
    let configured = crate::config::load_cameras(&config_path).unwrap();
    let state = ServerState::new(
        &config,
        &configured,
        &HashMap::new(),
        &StorageConfig::default(),
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    )
    .with_camera_config_path(config_path.clone());
    let mut current = crate::config::load_configuration_table(&config_path).unwrap();
    current
        .get_mut("camera_defaults")
        .and_then(toml::Value::as_table_mut)
        .unwrap()
        .insert(
            "backend".to_owned(),
            toml::Value::String("reo-proto".to_owned()),
        );
    crate::config::write_configuration_table(&config_path, &current).unwrap();
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);

    let saved = save_camera_settings(
        CameraSettingsUpdate {
            display_name: Some(Some("Front entrance".to_owned())),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    )
    .unwrap();

    assert_eq!(saved.camera.backend, "reo-proto");
    let raw = crate::config::load_configuration_table(&config_path).unwrap();
    assert!(
        !raw["cameras"]["front"]
            .as_table()
            .unwrap()
            .contains_key("backend")
    );
    assert_eq!(router_thread.join().unwrap(), 1);

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn new_camera_omissions_inherit_pre_recording_defaults_without_overrides() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-new-camera-preroll-{}",
        rand::random::<u64>()
    ));
    let path = directory.join("config.toml");
    crate::config::write_private_file(&path, b"[camera_defaults]\nusername='operator'\npassword='password'\nevent_pre_recording_duration_secs=12\nevent_recording_stream='sub'\n[cameras]\n").unwrap();
    let state = ServerState::empty().with_camera_config_path(path.clone());
    let (router, router_tx) = crate::runtime::Router::new().unwrap();
    let router_thread = spawn_router_query_worker(router);
    let saved = save_camera_settings(
        CameraSettingsUpdate {
            recording_mode: Some(CameraRecordingMode::EventOnly),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.77",
    )
    .unwrap();
    assert_eq!(saved.camera.event_pre_recording_duration_secs, 12);
    assert_eq!(
        saved.camera.event_recording_stream,
        crate::cameras::EventRecordingStream::Sub
    );
    let loaded = crate::config::load_cameras(&path).unwrap();
    assert_eq!(loaded["cameras"][0].event_pre_recording_duration_secs, 12);
    assert_eq!(
        loaded["cameras"][0].event_recording_stream,
        crate::cameras::EventRecordingStream::Sub
    );
    let table = crate::config::load_configuration_table(&path).unwrap();
    let camera = table["cameras"]
        .as_table()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .as_table()
        .unwrap();
    assert!(!camera.contains_key("event_pre_recording_duration_secs"));
    assert!(!camera.contains_key("event_recording_stream"));
    assert_eq!(router_thread.join().unwrap(), 1);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn runtime_camera_starts_and_restarts_without_process_restart() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-runtime-camera-{}", rand::random::<u64>()));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(&config_path, b"[cameras]\n").unwrap();

    let shutdown = Shutdown::new();
    let loop_ = crate::keeppeek::KeepPeekLoop::new(shutdown.clone(), None);
    let runtime = loop_.control();
    let runtime_thread = std::thread::spawn(move || loop_.run());
    let state = ServerState::empty()
        .with_camera_config_path(config_path)
        .with_camera_runtime(runtime);
    let (mut router, router_tx) = crate::runtime::Router::new().unwrap();

    let saved = save_camera_settings(
        CameraSettingsUpdate {
            display_name: Some(Some("Front Gate".to_owned())),
            username: Some("operator".to_owned()),
            password: Some("camera-password".to_owned()),
            backend: Some(CameraBackend::ReoProto),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.79",
    )
    .unwrap();

    assert!(!saved.restart_required);
    assert_eq!(saved.camera.health.as_deref(), Some("starting"));
    let camera = state.camera("192.0.2.79").unwrap();
    assert_eq!(camera.recording_label, "front_gate");
    assert_eq!(camera.configuration.name.as_deref(), Some("front_gate"));
    assert_eq!(camera.groups, ["cameras"]);
    assert_eq!(router.wait_and_drain(Some(Duration::ZERO)).unwrap(), 1);

    let updated = save_camera_settings(
        CameraSettingsUpdate {
            display_name: Some(Some("Front Gate Updated".to_owned())),
            recording_mode: Some(CameraRecordingMode::Main),
            event_recording_duration_secs: Some(90),
            ..CameraSettingsUpdate::default()
        },
        &router_tx,
        &state,
        "192.0.2.79",
    )
    .unwrap();

    assert!(!updated.restart_required);
    assert_eq!(
        updated.camera.display_name.as_deref(),
        Some("Front Gate Updated")
    );
    assert_eq!(updated.camera.recording_mode, "main");
    assert_eq!(router.wait_and_drain(Some(Duration::ZERO)).unwrap(), 1);
    assert_runtime_camera_group_access(&state, "192.0.2.79");

    shutdown.cancel();
    runtime_thread.join().unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

fn assert_runtime_camera_group_access(state: &ServerState, camera_id: &str) {
    let issued = state
        .access_manager
        .create_credential("Group viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    state
        .access_manager
        .set_camera_access(
            issued.metadata.id,
            issued.metadata.revision,
            crate::access::CameraAccess {
                all_cameras: false,
                group_ids: vec!["cameras".to_owned()],
                camera_ids: Vec::new(),
            },
        )
        .unwrap();
    let session_id = SessionId::from_u64(719);
    bind_credential_test_session(state, session_id, issued.access_key);
    assert!(
        camera_access::for_session(state, session_id)
            .unwrap()
            .allows(camera_id)
    );
}

#[test]
fn rtsp_url_settings_require_credential_free_rtsp_endpoints() {
    assert_eq!(
        normalize_rtsp_url(Some(" rtsp://192.0.2.77:8554/live ".to_owned())).unwrap(),
        Some("rtsp://192.0.2.77:8554/live".to_owned())
    );
    assert_eq!(normalize_rtsp_url(Some(String::new())).unwrap(), None);
    assert!(normalize_rtsp_url(Some("https://192.0.2.77/live".to_owned())).is_err());
    assert!(normalize_rtsp_url(Some("rtsp://user:pass@192.0.2.77/live".to_owned())).is_err());
}

#[test]
fn server_bind_address_brackets_raw_ipv6_hosts() {
    assert_eq!(server_bind_address("::", 3000), "[::]:3000");
    assert_eq!(server_bind_address("::1", 3200), "[::1]:3200");
    assert_eq!(server_bind_address("[::1]", 3200), "[::1]:3200");
}

#[test]
fn server_listener_can_bind_before_serving_starts() {
    let listener = bind_server_listener("127.0.0.1", 0).unwrap();

    assert_eq!(listener.local_addr().unwrap().ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(listener.local_addr().unwrap().port(), 0);
}

#[test]
fn runtime_settings_update_persists_and_reflects_pending_configuration() {
    let directory =
        std::env::temp_dir().join(format!("keeppeek-runtime-{}", rand::random::<u64>()));
    let config_path = directory.join("config.toml");
    let current_storage = directory.join("current-storage");
    let medium_term_path = directory.join("new-medium");
    let long_term_path = directory.join("new-archive");
    let recording_catalog_path = directory.join("metadata/new-recordings.db");
    let event_thumbnail_path = directory.join("metadata/new-thumbnails");
    crate::config::write_private_file(
        &config_path,
        format!(
            r#"
            host = "0.0.0.0"
            port = 3000

            [storage]
            medium_term_path = {current_storage:?}
            long_term_path = {current_storage:?}

            [cameras.front]
            ip = "192.0.2.44"
            username = "operator"
            password = "not-in-the-response"
        "#
        )
        .as_bytes(),
    )
    .unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let saved = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "127.0.0.1".to_owned(),
            port: 3200,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: medium_term_path.to_string_lossy().into_owned(),
                long_term_path: long_term_path.to_string_lossy().into_owned(),
                recording_catalog_path: recording_catalog_path.to_string_lossy().into_owned(),
                event_thumbnail_path: event_thumbnail_path.to_string_lossy().into_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                // Keep non-zero headroom thresholds small so CI runners with limited free space pass.
                minimum_free_gb: 1,
                maximum_used_percent: Some(99),
                warning_free_gb: 2,
                critical_free_gb: 1,
                cleanup_hysteresis_gb: 1,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: false,
        },
        &state,
    )
    .unwrap();

    assert_eq!(saved.config.host, "127.0.0.1");
    assert_eq!(saved.config.port, 3200);
    assert_eq!(
        saved.config.storage.medium_term_path,
        medium_term_path.to_string_lossy()
    );
    assert_eq!(
        saved.config.storage.long_term_path,
        long_term_path.to_string_lossy()
    );
    assert_eq!(
        saved.config.storage.recording_catalog_path,
        recording_catalog_path.to_string_lossy()
    );
    assert_eq!(
        saved.config.storage.event_thumbnail_path,
        event_thumbnail_path.to_string_lossy()
    );
    assert_eq!(saved.config.storage.event_thumbnail_max_mb, 512);
    assert_eq!(saved.config.storage.medium_term_secs, 120);
    assert!(saved.restart_required);

    let response = ServerControlHandler::new(state.clone(), router_tx)
        .handle(proto::Request {
            request_id: 93,
            command: Some(control_request::Command::RuntimeConfigurationCommand(
                proto::RuntimeConfigurationCommand {
                    action: Some(runtime_configuration_command::Action::Get(
                        proto::GetRuntimeConfiguration {},
                    )),
                },
            )),
        })
        .response;
    let Some(control_response::Result::Ok(ok)) = response.result else {
        panic!("persisted runtime configuration read must succeed");
    };
    let Some(control_ok::Result::RuntimeConfigurationResult(result)) = ok.result else {
        panic!("persisted runtime configuration read must return configuration");
    };
    let persisted = result
        .config
        .expect("persisted runtime configuration must be present");
    let storage = persisted
        .storage
        .expect("persisted runtime storage must be present");
    assert_eq!(persisted.host, "127.0.0.1");
    assert_eq!(persisted.port, 3200);
    assert_eq!(storage.medium_term_path, medium_term_path.to_string_lossy());
    assert_eq!(storage.long_term_path, long_term_path.to_string_lossy());
    assert_eq!(
        storage.recording_catalog_path,
        recording_catalog_path.to_string_lossy()
    );
    assert_eq!(
        storage.event_thumbnail_path,
        event_thumbnail_path.to_string_lossy()
    );
    assert_eq!(storage.event_thumbnail_max_mb, 512);
    assert_eq!(storage.minimum_free_gb, Some(1));
    assert_eq!(storage.maximum_used_percent, Some(99));
    assert_eq!(persisted.camera_count, 1);

    let Err(error) = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "127.0.0.1".to_owned(),
            port: 0,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: "/media/invalid".to_owned(),
                long_term_path: "/archive/invalid".to_owned(),
                recording_catalog_path: "/metadata/invalid-recordings.db".to_owned(),
                event_thumbnail_path: "/metadata/invalid-thumbnails".to_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                minimum_free_gb: 8,
                maximum_used_percent: Some(85),
                warning_free_gb: 12,
                critical_free_gb: 8,
                cleanup_hysteresis_gb: 2,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: false,
        },
        &state,
    ) else {
        panic!("zero runtime port must be rejected");
    };
    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    let persisted: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(persisted["port"].as_integer(), Some(3200));
    assert_eq!(
        persisted["cameras"]["front"]["password"].as_str(),
        Some("not-in-the-response")
    );
    assert!(!persisted.contains_key("storage_migration"));

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn runtime_storage_validation_failures_leave_configuration_unchanged() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-runtime-storage-validation-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        b"host = \"0.0.0.0\"\nport = 3000\n[storage]\nlong_term_max_gb = 24\n",
    )
    .unwrap();
    let original = std::fs::read(&config_path).unwrap();
    let state = ServerState::empty().with_camera_config_path(config_path.clone());
    let writable = directory.join("writable").to_string_lossy().into_owned();

    let Err(invalid_thresholds) = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "127.0.0.1".to_owned(),
            port: 3200,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: writable.clone(),
                long_term_path: writable.clone(),
                recording_catalog_path: directory
                    .join("recordings.db")
                    .to_string_lossy()
                    .into_owned(),
                event_thumbnail_path: directory.join("thumbnails").to_string_lossy().into_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                minimum_free_gb: 8,
                maximum_used_percent: Some(85),
                warning_free_gb: 7,
                critical_free_gb: 8,
                cleanup_hysteresis_gb: 2,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: false,
        },
        &state,
    ) else {
        panic!("contradictory storage thresholds must be rejected");
    };
    assert_eq!(invalid_thresholds.code, proto::ErrorCode::InvalidRequest);
    assert!(invalid_thresholds.message.contains("warning free space"));
    assert_eq!(std::fs::read(&config_path).unwrap(), original);

    let inaccessible_path = if cfg!(windows) {
        "Z:\\keeppeek-unavailable\\recordings"
    } else {
        "/dev/null/recordings"
    };
    let Err(invalid_path) = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "127.0.0.1".to_owned(),
            port: 3200,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: inaccessible_path.to_owned(),
                long_term_path: inaccessible_path.to_owned(),
                recording_catalog_path: directory
                    .join("recordings.db")
                    .to_string_lossy()
                    .into_owned(),
                event_thumbnail_path: directory.join("thumbnails").to_string_lossy().into_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                minimum_free_gb: 0,
                maximum_used_percent: None,
                warning_free_gb: 0,
                critical_free_gb: 0,
                cleanup_hysteresis_gb: 0,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: false,
        },
        &state,
    ) else {
        panic!("inaccessible storage paths must be rejected");
    };
    assert_eq!(invalid_path.code, proto::ErrorCode::InvalidRequest);
    assert!(invalid_path.message.contains("not writable"));
    assert_eq!(std::fs::read(&config_path).unwrap(), original);

    let stale_revision = current_config(&state).configuration_revision;
    let mut externally_changed = original;
    externally_changed.extend_from_slice(b"unrelated_setting = true\n");
    crate::config::write_private_file(&config_path, &externally_changed).unwrap();
    let Err(conflict) = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "127.0.0.1".to_owned(),
            port: 3200,
            expected_configuration_revision: stale_revision,
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: writable.clone(),
                long_term_path: writable,
                recording_catalog_path: directory
                    .join("recordings.db")
                    .to_string_lossy()
                    .into_owned(),
                event_thumbnail_path: directory.join("thumbnails").to_string_lossy().into_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 30,
                medium_term_secs: 120,
                flush_interval_secs: 15,
                write_buffer_bytes: 16_384,
                long_term_max_gb: 24,
                minimum_free_gb: 0,
                maximum_used_percent: None,
                warning_free_gb: 0,
                critical_free_gb: 0,
                cleanup_hysteresis_gb: 0,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: false,
        },
        &state,
    ) else {
        panic!("a stale runtime editor must be rejected");
    };
    assert_eq!(conflict.code, proto::ErrorCode::Rejected);
    assert!(
        conflict
            .message
            .contains("changed after this editor was opened")
    );
    assert_eq!(std::fs::read(&config_path).unwrap(), externally_changed);

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn runtime_settings_can_schedule_a_storage_migration() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-runtime-storage-migration-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    let current = directory.join("current-recordings");
    let next = directory.join("next-recordings");
    let config = Config {
        host: "0.0.0.0".to_owned(),
        port: 3000,
        storage: StorageToml {
            medium_term_path: Some(current.to_string_lossy().into_owned()),
            long_term_path: Some(current.to_string_lossy().into_owned()),
            ..StorageToml::default()
        },
        ..Config::default()
    };
    crate::config::write_private_file(
        &config_path,
        toml::to_string_pretty(&config).unwrap().as_bytes(),
    )
    .unwrap();
    let storage = StorageConfig::from_toml(&config.storage);
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_camera_config_path(config_path.clone());
    let response = save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "0.0.0.0".to_owned(),
            port: 3000,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: next.to_string_lossy().into_owned(),
                long_term_path: next.to_string_lossy().into_owned(),
                recording_catalog_path: current
                    .join("recordings.db")
                    .to_string_lossy()
                    .into_owned(),
                event_thumbnail_path: current
                    .join(".event-thumbnails")
                    .to_string_lossy()
                    .into_owned(),
                event_thumbnail_max_mb: 1024,
                short_term_secs: 120,
                medium_term_secs: 1800,
                flush_interval_secs: 60,
                write_buffer_bytes: 8192,
                long_term_max_gb: 0,
                minimum_free_gb: 0,
                maximum_used_percent: None,
                warning_free_gb: 0,
                critical_free_gb: 0,
                cleanup_hysteresis_gb: 0,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: true,
        },
        &state,
    )
    .unwrap();
    let expected_catalog_path = next.join("recordings.db").to_string_lossy().into_owned();
    let expected_thumbnail_path = next
        .join(".event-thumbnails")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        response.config.storage.recording_catalog_path,
        expected_catalog_path
    );
    assert_eq!(
        response.config.storage.event_thumbnail_path,
        expected_thumbnail_path
    );
    let saved: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(
        saved["storage"]
            .as_table()
            .is_some_and(|storage| !storage.contains_key("recording_catalog_path"))
    );
    assert!(
        saved["storage"]
            .as_table()
            .is_some_and(|storage| !storage.contains_key("event_thumbnail_path"))
    );
    assert_eq!(
        saved["storage_migration"]["medium_term"]["from"].as_str(),
        current.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["medium_term"]["to"].as_str(),
        next.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["long_term"]["from"].as_str(),
        current.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["long_term"]["to"].as_str(),
        next.to_str()
    );

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn runtime_settings_can_schedule_custom_metadata_migrations() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-runtime-custom-storage-migration-{}",
        rand::random::<u64>()
    ));
    let config_path = directory.join("config.toml");
    let current_recordings = directory.join("current-recordings");
    let next_recordings = directory.join("next-recordings");
    let current_catalog = directory.join("current-metadata/recordings.db");
    let next_catalog = directory.join("next-metadata/recordings.db");
    let current_thumbnails = directory.join("current-thumbnails");
    let next_thumbnails = directory.join("next-thumbnails");
    let config = Config {
        host: "0.0.0.0".to_owned(),
        port: 3000,
        storage: StorageToml {
            medium_term_path: Some(current_recordings.to_string_lossy().into_owned()),
            long_term_path: Some(current_recordings.to_string_lossy().into_owned()),
            recording_catalog_path: Some(current_catalog.to_string_lossy().into_owned()),
            event_thumbnail_path: Some(current_thumbnails.to_string_lossy().into_owned()),
            ..StorageToml::default()
        },
        ..Config::default()
    };
    crate::config::write_private_file(
        &config_path,
        toml::to_string_pretty(&config).unwrap().as_bytes(),
    )
    .unwrap();
    let storage = StorageConfig::from_toml(&config.storage);
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(Duration::ZERO),
        WebRtc::new(),
    )
    .with_camera_config_path(config_path.clone());
    save_runtime_settings(
        RuntimeSettingsUpdate {
            host: "0.0.0.0".to_owned(),
            port: 3000,
            expected_configuration_revision: String::new(),
            storage: RuntimeStorageSettingsUpdate {
                archive: None,
                retention: None,
                named_volumes: None,
                medium_term_path: next_recordings.to_string_lossy().into_owned(),
                long_term_path: next_recordings.to_string_lossy().into_owned(),
                recording_catalog_path: next_catalog.to_string_lossy().into_owned(),
                event_thumbnail_path: next_thumbnails.to_string_lossy().into_owned(),
                event_thumbnail_max_mb: 512,
                short_term_secs: 120,
                medium_term_secs: 1800,
                flush_interval_secs: 60,
                write_buffer_bytes: 8192,
                long_term_max_gb: 0,
                minimum_free_gb: 0,
                maximum_used_percent: None,
                warning_free_gb: 0,
                critical_free_gb: 0,
                cleanup_hysteresis_gb: 0,
                pre_recording_stream_max_bytes:
                    crate::config::default_pre_recording_stream_max_bytes(),
                pre_recording_global_max_bytes:
                    crate::config::default_pre_recording_global_max_bytes(),
            },
            move_existing_recordings: true,
        },
        &state,
    )
    .unwrap();
    let saved: toml::Table =
        toml::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        saved["storage_migration"]["recording_catalog"]["from"].as_str(),
        current_catalog.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["recording_catalog"]["to"].as_str(),
        next_catalog.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["event_thumbnails"]["from"].as_str(),
        current_thumbnails.to_str()
    );
    assert_eq!(
        saved["storage_migration"]["event_thumbnails"]["to"].as_str(),
        next_thumbnails.to_str()
    );

    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn settings_discovery_rejects_excessive_subnets_before_network_probing() {
    let subnets = (0_u32..33).collect::<Vec<_>>();
    let state = ServerState::empty();
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let session_id = SessionId::from_u64(96);

    let Err(error) = camera_discovery::discover(
        &state,
        &router_tx,
        session_id,
        proto::DiscoverCameras {
            discovery_id: "excessive-subnets".to_owned(),
            subnets,
            ..Default::default()
        },
    ) else {
        panic!("excessive discovery subnets must be rejected");
    };

    assert_eq!(error.code, proto::ErrorCode::InvalidRequest);
    assert!(
        state
            .camera_discovery_tasks
            .snapshot(session_id, "excessive-subnets")
            .is_err()
    );
}

#[test]
fn server_health_and_proto_snapshot_project_configured_site_timezone() {
    let config = Config {
        server: crate::config::ServerConfig {
            site_timezone: Some("Asia/Kolkata".to_owned()),
        },
        ..Config::default()
    };
    let storage = StorageConfig {
        long_term_path: std::env::temp_dir().join(format!(
            "keeppeek-server-tz-health-{}",
            rand::random::<u64>()
        )),
        ..StorageConfig::default()
    };
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    );
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let health = server_health(&router_tx, &state);
    assert_eq!(health.system.timezone_name.as_deref(), Some("Asia/Kolkata"));
    assert_eq!(health.system.timezone_offset_seconds, Some(19_800));

    let snapshot = health_snapshot::proto_health_snapshot(&state, health);
    let system = snapshot.system.expect("system snapshot must be present");
    assert_eq!(system.timezone_name.as_deref(), Some("Asia/Kolkata"));
    assert_eq!(system.timezone_offset_seconds, Some(19_800));

    let (live_health, _) = collect_server_health(
        &router_tx,
        &state,
        HealthRegistry::local_stream_snapshot,
        HealthHistoryMode::LiveOnly,
    );
    assert_eq!(live_health.system.timezone_name, None);
    assert_eq!(live_health.system.timezone_offset_seconds, None);

    let _ = std::fs::remove_dir_all(&storage.long_term_path);
}

#[test]
fn timelapse_camera_site_timezone_prefers_privacy_schedule_then_server_override_then_utc() {
    let mut config = Config {
        server: crate::config::ServerConfig {
            site_timezone: Some("Asia/Kolkata".to_owned()),
        },
        ..Config::default()
    };
    config.privacy.cameras.insert(
        "cam-privacy".to_owned(),
        crate::privacy::PrivacySchedule {
            enabled: true,
            timezone: "Europe/Berlin".to_owned(),
            windows: Vec::new(),
            temporary_override: None,
            keep_camera_connected: true,
        },
    );
    let storage = StorageConfig {
        long_term_path: std::env::temp_dir().join(format!(
            "keeppeek-server-tz-timelapse-{}",
            rand::random::<u64>()
        )),
        ..StorageConfig::default()
    };
    let state = ServerState::new(
        &config,
        &HashMap::new(),
        &HashMap::new(),
        &storage,
        RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
        WebRtc::new(),
    );

    assert_eq!(
        timelapse::camera_site_timezone(&state, "cam-privacy"),
        "Europe/Berlin"
    );
    assert_eq!(
        timelapse::camera_site_timezone(&state, "cam-default"),
        "Asia/Kolkata"
    );
    assert_eq!(
        timelapse::camera_site_timezone(&ServerState::empty(), "cam-default"),
        "UTC"
    );

    let _ = std::fs::remove_dir_all(&storage.long_term_path);
}

#[test]
fn direct_card_allowed_origins_hot_reloads_and_preserves_last_good_on_error() {
    let directory = std::env::temp_dir().join(format!(
        "keeppeek-direct-card-hot-reload-{}",
        uuid::Uuid::new_v4()
    ));
    let config_path = directory.join("config.toml");
    config::write_private_file(
        &config_path,
        br#"host = "127.0.0.1"

[direct_card]
allowed_origins = ["https://ha-initial.example"]
"#,
    )
    .unwrap();

    let mut state = ServerState::empty().with_camera_config_path(config_path.clone());
    state.allowed_origins = Arc::new(HashSet::from(["https://ha-initial.example".to_owned()]));
    assert!(state.is_allowed_origin("https://ha-initial.example"));
    assert!(!state.is_allowed_origin("https://ha-added.example"));

    config::write_private_file(
        &config_path,
        br#"host = "127.0.0.1"

[direct_card]
allowed_origins = ["https://ha-added.example"]
"#,
    )
    .unwrap();
    state.reload_direct_card_origins_now();
    assert!(!state.is_allowed_origin("https://ha-initial.example"));
    assert!(state.is_allowed_origin("https://ha-added.example"));

    config::write_private_file(
        &config_path,
        br#"host = "127.0.0.1"

[direct_card]
allowed_origins = ["*"]
"#,
    )
    .unwrap();
    state.reload_direct_card_origins_now();
    assert!(state.is_allowed_origin("https://ha-added.example"));
    assert!(!state.is_allowed_origin("*"));

    config::write_private_file(&config_path, b"host = [broken toml").unwrap();
    state.reload_direct_card_origins_now();
    assert!(state.is_allowed_origin("https://ha-added.example"));

    config::write_private_file(&config_path, b"host = \"127.0.0.1\"\n").unwrap();
    state.reload_direct_card_origins_now();
    assert!(!state.is_allowed_origin("https://ha-added.example"));

    let no_path = secured_test_state();
    assert!(no_path.is_allowed_origin("https://home.example.net"));
    assert!(!no_path.is_allowed_origin("https://ha-added.example"));

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn direct_card_protocol_version_validation_and_preflight_headers() {
    let state = secured_test_state();

    // Preflight on /create allows card version headers
    let preflight_req = Request::fake_https_from(
        "127.0.0.1:50000".parse().unwrap(),
        "OPTIONS",
        "/create",
        vec![
            ("Host".into(), "keeppeek.example.net".into()),
            ("Origin".into(), "https://home.example.net".into()),
        ],
        Vec::new(),
    );
    let preflight_res = api_preflight(&preflight_req, &state);
    assert_eq!(preflight_res.status_code, 204);
    let allow_headers = preflight_res
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Access-Control-Allow-Headers"))
        .map(|(_, v)| v.as_ref())
        .unwrap_or("");
    assert!(allow_headers.contains(CARD_PROTOCOL_HEADER));
    assert!(allow_headers.contains(CARD_VERSION_HEADER));

    // Absent header is accepted for backwards compatibility
    let no_header_req = Request::fake_http("POST", "/create", vec![], Vec::new());
    assert!(validate_card_protocol_version(&no_header_req).is_ok());

    // Matching protocol version is accepted
    let valid_req = Request::fake_http(
        "POST",
        "/create",
        vec![
            (
                CARD_PROTOCOL_HEADER.into(),
                CARD_PROTOCOL_VERSION.to_string(),
            ),
            (CARD_VERSION_HEADER.into(), "0.1.0".into()),
        ],
        Vec::new(),
    );
    assert!(validate_card_protocol_version(&valid_req).is_ok());

    // Unsupported protocol version returns 426 Upgrade Required with exposed version headers
    let unsupported_req = Request::fake_http(
        "POST",
        "/create",
        vec![(
            CARD_PROTOCOL_HEADER.into(),
            (CARD_PROTOCOL_VERSION + 1).to_string(),
        )],
        Vec::new(),
    );
    let err_res = validate_card_protocol_version(&unsupported_req).unwrap_err();
    assert_eq!(err_res.status_code, 426);
    let expose = err_res
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Access-Control-Expose-Headers"))
        .map(|(_, v)| v.as_ref())
        .unwrap_or("");
    assert!(expose.contains(SERVER_VERSION_HEADER));
    assert!(expose.contains(CARD_PROTOCOL_HEADER));
    assert!(expose.contains(CARD_MIN_PROTOCOL_HEADER));

    // Non-numeric protocol version also returns 426
    let bad_req = Request::fake_http(
        "POST",
        "/create",
        vec![(CARD_PROTOCOL_HEADER.into(), "v-next".into())],
        Vec::new(),
    );
    assert_eq!(
        validate_card_protocol_version(&bad_req)
            .unwrap_err()
            .status_code,
        426
    );
}
