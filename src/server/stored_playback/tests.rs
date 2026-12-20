use super::*;

fn cursor(state: &ServerState) -> StoredMediaCursor {
    StoredMediaCursor {
        frames: Default::default(),
        requested_stream_id: "main".to_owned(),
        incarnation: Uuid::new_v4(),
        identifiers: StoredMediaIdentifiers::default(),
        recorded_audio: proto::RecordedAudioTiming::default(),
        archive: false,
        source_id: "camera".into(),
        stream_id: "main".into(),
        recording_stream_id: "camera/main".into(),
        active_recording_stream_id: "camera/main".into(),
        fallback_recording_stream_id: None,
        splice_fallback: false,
        requested_time_ms: 10_000,
        end_time_ms: None,
        mode: proto::StoredMediaMode::Playback,
        playing: true,
        playback_rate: 1.0,
        media_target: DataChannelTarget::Reliable,
        media_channel: proto::DataChannelKind::ReliableData,
        max_buffer_ms: 1_000,
        generation: 1,
        content_type: "video/mp4".into(),
        fragment_time_ms: 10_000,
        delivered_through_ms: 11_000,
        status: proto::StoredMediaStatus::Active,
        _demand: state.recording_demand.acquire("camera/main"),
        _fallback_demand: None,
    }
}

#[test]
fn close_and_reopen_with_the_same_public_id_rejects_an_old_inflight_delivery() {
    let state = ServerState::empty();
    let session = SessionId::from_u64(91);
    let key = (session, "cursor".to_owned());
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .insert(key.clone(), cursor(&state));
    let before = load(&state, session, "cursor").unwrap();
    let mut reopened = cursor(&state);
    reopened.recorded_audio.applied_offset_ms = 250;
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .insert(key, reopened);
    let error = commit(&state, session, "cursor", &before, before.clone(), None).unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Rejected);
    let current = load(&state, session, "cursor").unwrap();
    assert_ne!(current.incarnation, before.incarnation);
    assert_eq!(current.timing.applied_offset_ms, 250);
    assert_eq!(current.delivered_through_ms, before.delivered_through_ms);
}

#[test]
fn competing_delivery_cannot_reuse_or_roll_back_generation_scoped_identifiers() {
    let state = ServerState::empty();
    let session = SessionId::from_u64(92);
    let key = (session, "cursor".to_owned());
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .insert(key.clone(), cursor(&state));
    let before = load(&state, session, "cursor").unwrap();
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .get_mut(&key)
        .unwrap()
        .identifiers
        .sequence = 2;
    let error = commit(&state, session, "cursor", &before, before.clone(), None).unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Rejected);
    assert_eq!(
        load(&state, session, "cursor")
            .unwrap()
            .identifiers
            .sequence,
        2
    );
}

#[test]
fn open_acquires_demand_before_batch_and_retries_after_sync_flush_for_fresh_event() {
    let root = std::env::temp_dir().join(format!("fresh-open-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let config = crate::storage::StorageConfig {
        medium_term_path: root.clone(),
        long_term_path: root.clone(),
        recording_catalog_path: root.join("recordings.db"),
        event_thumbnail_path: root.join(".event-thumbnails"),
        short_term_duration: std::time::Duration::from_secs(120),
        flush_interval: std::time::Duration::from_secs(60),
        ..crate::storage::StorageConfig::default()
    };
    let catalog = crate::storage::RecordingCatalog::open(&config.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let engine =
        crate::storage::StorageEngine::start_with_catalog(config.clone(), catalog_handle.clone());
    let storage = engine.handle();

    let now_instant = std::time::Instant::now();
    let now_ms = i64::try_from(super::super::unix_time_ms()).unwrap();
    let frame_bytes = bytes::Bytes::from_static(&[
        0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce, 0x3c,
        0x80, 0, 0, 0, 1, 0x65,
    ]);
    for offset_secs in [3_u64, 2, 1] {
        storage.ingest_stream(
            crate::storage::RecordingStreamIdentity::new("127.0.0.1", "sub", "front-door"),
            crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: now_instant - std::time::Duration::from_secs(offset_secs),
                timestamp: None,
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec: crate::storage::VideoCodec::H264,
                    is_keyframe: true,
                    width: 320,
                    height: 240,
                    data: frame_bytes.clone(),
                }),
            },
        );
    }
    assert!(storage.flush_source_sync("other-sync", std::time::Duration::from_secs(2)));
    assert!(
        catalog_handle
            .media_fragments_in_range("front-door/sub", 0, i64::MAX)
            .unwrap()
            .is_empty()
    );

    let mut state = super::super::tests::media_test_state();
    state.catalog = Some(catalog_handle.clone());
    state.storage_config = config;
    state.recording_demand = engine.demand();
    state.storage_handle = Some(storage.clone());

    let open_time = prost_types::Timestamp {
        seconds: (now_ms - 2_500).div_euclid(1_000),
        nanos: i32::try_from((now_ms - 2_500).rem_euclid(1_000) * 1_000_000).unwrap(),
    };
    let (cursor, _state_pb, _messages) = super::open(
        &state,
        proto::OpenStoredMedia {
            recorded_audio_preview: None,
            stored_media_id: "fresh-open".to_owned(),
            source_id: "127.0.0.1".to_owned(),
            stream_id: "sub".to_owned(),
            timestamp: Some(open_time),
            end_time: None,
            mode: proto::StoredMediaMode::Playback as i32,
            playing: true,
            playback_rate: 1.0,
            media_channel: proto::DataChannelKind::ReliableData as i32,
            data_payload_routes: Vec::new(),
            max_buffer_duration: None,
        },
    )
    .expect("fresh buffered timestamp should flush and open cleanly on retry");

    assert!(engine.demand().is_active("front-door/sub"));
    assert!(!engine.demand().is_live_active("front-door/sub"));
    assert!(cursor.fragment_time_ms <= now_ms - 2_500);
    drop(cursor);
    drop(storage);
    drop(state);
    engine.shutdown();
    drop(catalog_handle);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn refill_allows_codec_change_for_unadjusted_playback_and_rejects_for_corrected_audio() {
    use crate::storage::{CatalogFragment, CatalogRecording, RecordingCatalog};

    fn fixture_hevc_config() -> mp4::MediaConfig {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4");
        let reader = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (_, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(mp4::MediaType::H265))
            .unwrap();
        track.media_config_for_description(1).unwrap()
    }

    fn write_segment(
        root: &Path,
        catalog: &crate::storage::RecordingCatalogHandle,
        id: &str,
        started_at_ms: i64,
        video_conf: mp4::MediaConfig,
        audio_start_ms: u64,
    ) {
        let path = root.join(format!("{id}.mp4"));
        let aac = mp4::MediaConfig::AacConfig(mp4::AacConfig {
            bitrate: 64_000,
            profile: mp4::AudioObjectType::AacLowComplexity,
            freq_index: mp4::SampleFreqIndex::Freq48000,
            chan_conf: mp4::ChannelConfig::Mono,
        });
        let tracks = [
            mp4::TrackConfig {
                track_type: mp4::TrackType::Video,
                timescale: 90_000,
                language: "und".into(),
                media_conf: video_conf,
            },
            mp4::TrackConfig {
                track_type: mp4::TrackType::Audio,
                timescale: 48_000,
                language: "und".into(),
                media_conf: aac,
            },
        ];
        let mut writer = mp4::FragmentedMp4Writer::write_start(
            File::create(&path).unwrap(),
            &mp4::Mp4Config {
                major_brand: "iso6".parse().unwrap(),
                minor_version: 1,
                compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
                timescale: 1_000,
            },
            &tracks,
        )
        .unwrap();
        let initialization = writer.initialization();
        writer
            .write_sample(
                1,
                mp4::Mp4Sample {
                    start_time: 0,
                    duration: 90_000,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65]),
                },
            )
            .unwrap();
        writer
            .write_sample(
                2,
                mp4::Mp4Sample {
                    start_time: audio_start_ms * 48,
                    duration: 960,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: bytes::Bytes::from_static(&[1, 0x55, 0xaa]),
                },
            )
            .unwrap();
        let fragment = writer.write_end().unwrap().unwrap();
        catalog
            .upsert_recording(CatalogRecording {
                id: id.into(),
                stream_id: "front-door/sub".into(),
                source_id: Some("127.0.0.1".into()),
                logical_stream_id: Some("sub".into()),
                started_at_ms,
                ended_at_ms: Some(started_at_ms + 1_000),
                path: path.to_string_lossy().into_owned(),
                init_offset: initialization.offset,
                init_len: initialization.size,
                finalized: true,
            })
            .unwrap();
        catalog
            .insert_fragment(CatalogFragment {
                recording_id: id.into(),
                sequence: u64::from(fragment.sequence_number),
                start_ms: started_at_ms,
                duration_ms: 1_000,
                byte_offset: fragment.range.offset,
                byte_len: fragment.range.size,
                random_access: true,
            })
            .unwrap();
    }

    let root = std::env::temp_dir().join(format!("refill-codec-{}", uuid::Uuid::new_v4()));
    let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
    let avc = mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
        width: 320,
        height: 240,
        seq_param_set: vec![0x67, 0x42, 0, 0x1e, 0xe9, 1, 0x40, 0x7b, 0x20],
        pic_param_set: vec![0x68, 0xce, 6, 0xe2],
    });
    write_segment(&root, &catalog.handle(), "rec-avc", 10_000, avc, 900);
    write_segment(
        &root,
        &catalog.handle(),
        "rec-hev1",
        11_000,
        fixture_hevc_config(),
        1_000,
    );

    let mut state = super::super::tests::media_test_state();
    state.catalog = Some(catalog.handle());

    for offset in [0_i32, 200] {
        state.cameras.write().unwrap()[0]
            .configuration
            .recorded_audio
            .sub_offset_ms = Some(offset);
        let cursor_id = format!("cursor-{offset}");
        let (cursor, opened, _) = open(
            &state,
            proto::OpenStoredMedia {
                stored_media_id: cursor_id.clone(),
                source_id: "127.0.0.1".into(),
                stream_id: "main".into(),
                timestamp: Some(millis_timestamp(10_000)),
                mode: proto::StoredMediaMode::Playback as i32,
                playing: true,
                playback_rate: 1.0,
                media_channel: proto::DataChannelKind::ReliableData as i32,
                max_buffer_duration: Some(millis_duration(1)),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(opened.delivery.unwrap().content_type.contains("avc1"));
        let session = SessionId::from_u64(900 + u64::try_from(offset).unwrap());
        state
            .stored_media_cursors
            .lock()
            .unwrap()
            .insert((session, cursor_id.clone()), cursor);

        let result = refill(
            &state,
            session,
            proto::RefillStoredMedia {
                stored_media_id: cursor_id,
                playback_time: Some(millis_timestamp(11_000)),
            },
        );
        if offset == 0 {
            let (refilled_state, messages) = result.unwrap();
            assert!(
                refilled_state
                    .delivery
                    .unwrap()
                    .content_type
                    .contains("avc1")
            );
            let has_hevc_init = messages.iter().any(|message| {
                matches!(
                    &message.message.message,
                    Some(proto::message::Message::StoredMedia(stored))
                        if matches!(
                            &stored.message,
                            Some(proto::stored_media_message::Message::Initialization(init))
                                if init.content_type.contains("hev1")
                        )
                )
            });
            assert!(has_hevc_init);
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code, proto::ErrorCode::Rejected);
            assert_eq!(error._http_status, 409);
            assert_eq!(error.message, "stored media codec changed during refill");
        }
    }

    catalog.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stored_media_channel_selection_allows_dedicated_channels_and_rejects_scrub_playback() {
    let (playback_target, playback_kind) = stored_media_data_channel_target(
        proto::DataChannelKind::StoredMedia as i32,
        proto::StoredMediaMode::Playback,
    )
    .unwrap();
    assert_eq!(playback_target, DataChannelTarget::StoredMedia);
    assert_eq!(playback_kind, proto::DataChannelKind::StoredMedia);

    let (scrub_target, scrub_kind) = stored_media_data_channel_target(
        proto::DataChannelKind::StoredMediaScrub as i32,
        proto::StoredMediaMode::Scrub,
    )
    .unwrap();
    assert_eq!(scrub_target, DataChannelTarget::StoredMediaScrub);
    assert_eq!(scrub_kind, proto::DataChannelKind::StoredMediaScrub);

    let err = stored_media_data_channel_target(
        proto::DataChannelKind::StoredMediaScrub as i32,
        proto::StoredMediaMode::Playback,
    )
    .unwrap_err();
    assert_eq!(err.code, proto::ErrorCode::InvalidRequest);
}

#[test]
fn merge_preferred_fragments_keeps_main_and_bridges_gaps_with_sub() {
    let make = |recording_id: &str, start_ms: i64, duration_ms: u64| CatalogMediaFragment {
        recording_id: recording_id.to_owned(),
        recording_started_at_ms: 0,
        path: format!("/{recording_id}.mp4"),
        init_offset: 0,
        init_len: 100,
        sequence: 1,
        start_ms,
        duration_ms,
        byte_offset: 100,
        byte_len: 100,
        archive: None,
    };
    let preferred = vec![make("main", 5_000, 2_000), make("main", 7_000, 2_000)];
    let fallback = vec![
        make("sub", 1_000, 2_000),
        make("sub", 3_000, 2_200),
        make("sub", 5_200, 2_000),
        make("sub", 7_200, 2_000),
        make("sub", 9_200, 2_000),
    ];

    let merged = merge_preferred_fragments(preferred, fallback, Some(1_500), 1_500);
    let summary: Vec<(&str, i64)> = merged
        .iter()
        .map(|fragment| (fragment.recording_id.as_str(), fragment.start_ms))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("sub", 1_000),
            ("sub", 3_000),
            ("main", 5_000),
            ("main", 7_000),
            ("sub", 9_200),
        ]
    );

    // Covers requested timestamp in fallback lead-in without duplicating main [5000, 7000).
    let lead_in = merge_preferred_fragments(
        vec![make("main", 5_000, 2_000), make("main", 7_000, 2_000)],
        vec![make("sub", 3_000, 4_000)],
        Some(4_000),
        4_000,
    );
    assert_eq!(
        lead_in
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("sub", 3_000), ("main", 7_000)]
    );

    // Bridges tail gap when fallback starts slightly before main ends (8900 < 9000, 1.9s uncovered).
    let tail_gap = merge_preferred_fragments(
        vec![make("main", 7_000, 2_000)],
        vec![make("sub", 8_900, 2_000)],
        Some(7_500),
        7_500,
    );
    assert_eq!(
        tail_gap
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("main", 7_000), ("sub", 8_900)]
    );

    // Suppresses normal simultaneous GOP phase jitter (<500ms offset).
    let phase_jitter = merge_preferred_fragments(
        vec![make("main", 5_000, 2_000), make("main", 7_000, 2_000)],
        vec![make("sub", 5_150, 2_000), make("sub", 7_150, 2_000)],
        Some(5_200),
        5_200,
    );
    assert_eq!(
        phase_jitter
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("main", 5_000), ("main", 7_000)]
    );

    // Pre-window uncovered time before requested_time_ms / delivered_through_ms must not
    // let a wider sub GOP displace main on open/seek or refill.
    let pre_window_open = merge_preferred_fragments(
        vec![make("main", 5_000, 2_000), make("main", 7_000, 2_000)],
        vec![make("sub", 3_000, 4_000)],
        Some(5_500),
        5_500,
    );
    assert_eq!(
        pre_window_open
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("main", 5_000), ("main", 7_000)]
    );
    let pre_window_refill = merge_preferred_fragments(
        vec![make("main", 5_500, 2_000)],
        vec![make("sub", 3_500, 4_000)],
        None,
        5_500,
    );
    assert_eq!(
        pre_window_refill
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("main", 5_500)]
    );
    // Same-start fallback fragment must not duplicate an already-emitted main span.
    let same_start = merge_preferred_fragments(
        vec![make("main", 5_000, 4_000)],
        vec![make("sub", 5_000, 4_800)],
        Some(5_200),
        5_200,
    );
    assert_eq!(
        same_start
            .iter()
            .map(|f| (f.recording_id.as_str(), f.start_ms))
            .collect::<Vec<_>>(),
        vec![("main", 5_000)]
    );
}

fn fixture_hevc_config() -> mp4::MediaConfig {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4");
    let reader = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
    let (_, track) = reader
        .tracks()
        .iter()
        .find(|(_, track)| track.media_type().ok() == Some(mp4::MediaType::H265))
        .unwrap();
    track.media_config_for_description(1).unwrap()
}

fn write_video_segment(
    root: &Path,
    catalog: &crate::storage::RecordingCatalogHandle,
    id: &str,
    stream_id: &str,
    logical_stream_id: &str,
    started_at_ms: i64,
    video_conf: mp4::MediaConfig,
) {
    use crate::storage::catalog::{CatalogFragment, CatalogRecording};

    let path = root.join(format!("{id}.mp4"));
    let tracks = [mp4::TrackConfig {
        track_type: mp4::TrackType::Video,
        timescale: 90_000,
        language: "und".into(),
        media_conf: video_conf,
    }];
    let mut writer = mp4::FragmentedMp4Writer::write_start(
        File::create(&path).unwrap(),
        &mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        },
        &tracks,
    )
    .unwrap();
    let initialization = writer.initialization();
    writer
        .write_sample(
            1,
            mp4::Mp4Sample {
                start_time: 0,
                duration: 90_000,
                rendering_offset: 0,
                is_sync: true,
                bytes: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65]),
            },
        )
        .unwrap();
    let fragment = writer.write_end().unwrap().unwrap();
    catalog
        .upsert_recording(CatalogRecording {
            id: id.into(),
            stream_id: stream_id.into(),
            source_id: Some("127.0.0.1".into()),
            logical_stream_id: Some(logical_stream_id.into()),
            started_at_ms,
            ended_at_ms: Some(started_at_ms + 1_000),
            path: path.to_string_lossy().into_owned(),
            init_offset: initialization.offset,
            init_len: initialization.size,
            finalized: true,
        })
        .unwrap();
    catalog
        .insert_fragment(CatalogFragment {
            recording_id: id.into(),
            sequence: u64::from(fragment.sequence_number),
            start_ms: started_at_ms,
            duration_ms: 1_000,
            byte_offset: fragment.range.offset,
            byte_len: fragment.range.size,
            random_access: true,
        })
        .unwrap();
}

#[test]
fn playback_to_scrub_to_playback_without_seek_rotates_generation_and_restarts_sequence() {
    use crate::storage::catalog::RecordingCatalog;

    let root = std::env::temp_dir().join(format!("scrub-resume-{}", uuid::Uuid::new_v4()));
    let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
    let avc = mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
        width: 320,
        height: 240,
        seq_param_set: vec![0x67, 0x42, 0, 0x1e, 0xe9, 1, 0x40, 0x7b, 0x20],
        pic_param_set: vec![0x68, 0xce, 6, 0xe2],
    });
    write_video_segment(
        &root,
        &catalog.handle(),
        "rec-1",
        "front-door/sub",
        "sub",
        10_000,
        avc,
    );

    let mut state = super::super::tests::media_test_state();
    state.catalog = Some(catalog.handle());
    let session = SessionId::from_u64(944);
    let cursor_id = "cursor-scrub-resume".to_owned();
    let (cursor, opened, _) = open(
        &state,
        proto::OpenStoredMedia {
            stored_media_id: cursor_id.clone(),
            source_id: "127.0.0.1".into(),
            stream_id: "auto".into(),
            timestamp: Some(millis_timestamp(10_000)),
            mode: proto::StoredMediaMode::Playback as i32,
            playing: true,
            playback_rate: 1.0,
            media_channel: proto::DataChannelKind::StoredMedia as i32,
            max_buffer_duration: Some(millis_duration(5)),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(opened.generation, 1);
    assert!(cursor.identifiers.sequence >= 1);
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .insert((session, cursor_id.clone()), cursor);

    // Enter SCRUB without seeking.
    let (scrub_state, scrub_messages) = update(
        &state,
        session,
        proto::SetStoredMediaPlayback {
            stored_media_id: cursor_id.clone(),
            playing: Some(false),
            playback_rate: None,
            mode: Some(proto::StoredMediaMode::Scrub as i32),
            recorded_audio_preview: None,
        },
    )
    .unwrap();
    assert_eq!(scrub_state.generation, 1);
    assert_eq!(
        scrub_state.delivery.unwrap().media_channel,
        proto::DataChannelKind::StoredMediaScrub as i32
    );
    assert!(scrub_messages.is_empty());

    // Resume PLAYBACK directly without an intervening seek: generation must rotate and
    // emitted fragments must start at sequence 1 on StoredMedia.
    let (resumed_state, resumed_messages) = update(
        &state,
        session,
        proto::SetStoredMediaPlayback {
            stored_media_id: cursor_id,
            playing: Some(true),
            playback_rate: None,
            mode: Some(proto::StoredMediaMode::Playback as i32),
            recorded_audio_preview: None,
        },
    )
    .unwrap();
    assert_eq!(resumed_state.generation, 2);
    assert_eq!(
        resumed_state.delivery.unwrap().media_channel,
        proto::DataChannelKind::StoredMedia as i32
    );
    let first_sequence = resumed_messages.iter().find_map(|msg| {
        if let Some(proto::message::Message::StoredMedia(stored)) = &msg.message.message
            && let Some(proto::stored_media_message::Message::Fragment(frag)) = &stored.message
        {
            Some((frag.generation, frag.sequence, msg.target))
        } else {
            None
        }
    });
    assert_eq!(first_sequence, Some((2, 1, DataChannelTarget::StoredMedia)));

    catalog.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn non_spliceable_auto_cursor_keeps_bound_stream_across_refill_until_seek() {
    use crate::storage::catalog::RecordingCatalog;

    let root = std::env::temp_dir().join(format!("non-splice-refill-{}", uuid::Uuid::new_v4()));
    let catalog = RecordingCatalog::open(&root.join("catalog.db")).unwrap();
    let avc = mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
        width: 320,
        height: 240,
        seq_param_set: vec![0x67, 0x42, 0, 0x1e, 0xe9, 1, 0x40, 0x7b, 0x20],
        pic_param_set: vec![0x68, 0xce, 6, 0xe2],
    });
    // Sub covers [10_000, 12_000) in AVC; Main only covers [11_000, 12_000) in HEVC.
    write_video_segment(
        &root,
        &catalog.handle(),
        "sub-1",
        "front-door/sub",
        "sub",
        10_000,
        avc.clone(),
    );
    write_video_segment(
        &root,
        &catalog.handle(),
        "sub-2",
        "front-door/sub",
        "sub",
        11_000,
        avc,
    );
    write_video_segment(
        &root,
        &catalog.handle(),
        "main-2",
        "front-door/main",
        "main",
        11_000,
        fixture_hevc_config(),
    );

    let mut state = super::super::tests::media_test_state();
    state.catalog = Some(catalog.handle());
    {
        let mut cameras = state.cameras.write().unwrap();
        cameras[0].configuration.recording_mode = CameraRecordingMode::Both;
        // Main has audio profile, Sub is video-only -> splice_fallback must be false.
        for profile in &mut cameras[0].info.profiles {
            if profile.stream == "main" {
                profile.audio = Some(crate::api::AudioProfileSummary {
                    encoding: "AAC".into(),
                    sample_rate: Some(48_000),
                    bitrate_kbps: None,
                });
            } else if profile.stream == "sub" {
                profile.audio = None;
            }
        }
    }

    let session = SessionId::from_u64(945);
    let cursor_id = "cursor-non-splice".to_owned();
    let (cursor, opened, _) = open(
        &state,
        proto::OpenStoredMedia {
            stored_media_id: cursor_id.clone(),
            source_id: "127.0.0.1".into(),
            stream_id: "auto".into(),
            timestamp: Some(millis_timestamp(10_000)),
            mode: proto::StoredMediaMode::Playback as i32,
            playing: true,
            playback_rate: 1.0,
            media_channel: proto::DataChannelKind::StoredMedia as i32,
            max_buffer_duration: Some(millis_duration(1)),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!cursor.splice_fallback);
    assert_eq!(cursor.active_recording_stream_id, "front-door/sub");
    assert!(opened.delivery.unwrap().content_type.contains("avc1"));
    state
        .stored_media_cursors
        .lock()
        .unwrap()
        .insert((session, cursor_id.clone()), cursor);

    // Refill at 11_000 where HEVC main exists: must stay on bound AVC sub inside this generation.
    let (_, refill_messages) = refill(
        &state,
        session,
        proto::RefillStoredMedia {
            stored_media_id: cursor_id.clone(),
            playback_time: Some(millis_timestamp(11_000)),
        },
    )
    .unwrap();
    assert!(!refill_messages.is_empty());
    let switched_to_hevc = refill_messages.iter().any(|msg| {
        matches!(
            &msg.message.message,
            Some(proto::message::Message::StoredMedia(stored))
                if matches!(
                    &stored.message,
                    Some(proto::stored_media_message::Message::Initialization(init))
                        if init.content_type.contains("hev1")
                )
        )
    });
    assert!(!switched_to_hevc);

    // Seek to 11_000 opens a new generation/SourceBuffer and upgrades cleanly to HEVC main.
    let (sought_state, _) = seek(
        &state,
        session,
        proto::SeekStoredMedia {
            stored_media_id: cursor_id,
            timestamp: Some(millis_timestamp(11_000)),
        },
    )
    .unwrap();
    assert_eq!(sought_state.generation, 2);
    assert!(sought_state.delivery.unwrap().content_type.contains("hev1"));

    catalog.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn auto_stream_resolution_handles_event_boost_sub_and_both_modes() {
    let state = super::super::tests::media_test_state();
    let make_camera = |mode: CameraRecordingMode| {
        let mut entry = state.camera("127.0.0.1").unwrap();
        entry.configuration.recording_mode = mode;
        entry
    };

    let boost = resolve_stream(&make_camera(CameraRecordingMode::EventBoost), "auto").unwrap();
    assert_eq!(boost.stream_id, "sub");
    assert_eq!(boost.fallback_recording_stream_id, None);

    let both = resolve_stream(&make_camera(CameraRecordingMode::Both), "recorded").unwrap();
    assert_eq!(both.stream_id, "main");
    assert!(both.recording_stream_id.ends_with("/main"));
    assert!(
        both.fallback_recording_stream_id
            .as_deref()
            .is_some_and(|id| id.ends_with("/sub"))
    );

    let sub = resolve_stream(&make_camera(CameraRecordingMode::Sub), "").unwrap();
    assert_eq!(sub.stream_id, "sub");
    assert!(
        sub.fallback_recording_stream_id
            .as_deref()
            .is_some_and(|id| id.ends_with("/main"))
    );
}
