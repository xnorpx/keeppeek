use super::*;
use crate::storage::{
    catalog::locations::{Kind, Object, Reply, Request},
    volumes::{
        PlacementRule, PlacementStrategy, Volume, VolumeConfiguration, VolumeId, VolumeRole,
        VolumeState, runtime,
    },
};

mod drain_performance;
mod failure_isolation;
mod performance;
mod verified_archive;

fn named_fixture() -> anyhow::Result<(PathBuf, RecordingCatalog, StorageConfig)> {
    let (root, catalog, manager) = runtime::tests::fixture(8 * MEBIBYTE_BYTES)?;
    let mut config = storage_config("named-worker-unused");
    config.medium_term_path = root.join("legacy-medium");
    config.long_term_path = root.join("legacy-archive");
    config.recording_catalog_path = root.join("catalog.db");
    config.short_term_duration = Duration::ZERO;
    config.flush_interval = Duration::ZERO;
    config.volume_runtime = Some(Arc::new(manager));
    Ok((root, catalog, config))
}

fn assert_published(handle: &RecordingCatalogHandle, id: &str, path: &Path) {
    let Reply::Location(Some(location)) = handle
        .volume_location(Request::Lookup(Object {
            kind: Kind::Recording,
            id: id.to_owned(),
        }))
        .unwrap()
    else {
        panic!("recording was not published");
    };
    assert_eq!(location.volume, "primary");
    assert_eq!(
        path.file_name().unwrap().to_str().unwrap(),
        location.relative_key
    );
    assert_eq!(std::fs::metadata(path).unwrap().len(), location.bytes);
}

fn samples(path: &Path) -> u32 {
    let reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
    reader
        .tracks()
        .values()
        .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
        .unwrap()
        .sample_count()
}

#[test]
fn named_worker_rotation_publishes_without_moving_to_legacy_archive() -> anyhow::Result<()> {
    let (root, catalog, config) = named_fixture()?;
    let mut worker = WriterWorker::new(
        config,
        RecordingDemand::new(Duration::ZERO),
        Some(catalog.handle()),
    );
    let identity = RecordingStreamIdentity::legacy("camera");
    let now = Instant::now();
    worker.ingest(identity.clone(), key_frame(now));
    worker.ingest(identity.clone(), key_frame(now + Duration::from_millis(40)));
    let first = worker.pipelines["camera"].medium_term.as_ref().unwrap();
    let first_id = first.recording_id().to_owned();
    let first_path = first.active_path().to_path_buf();
    assert!(first_path.starts_with(root.join("primary")));
    worker.config.medium_term_duration = Duration::ZERO;
    worker.ingest(identity.clone(), key_frame(now + Duration::from_millis(80)));
    worker.config.medium_term_duration = Duration::from_secs(1_800);
    worker.ingest(identity, key_frame(now + Duration::from_millis(120)));
    let second = worker.pipelines["camera"].medium_term.as_ref().unwrap();
    let second_id = second.recording_id().to_owned();
    let second_path = second.active_path().to_path_buf();
    assert_ne!(first_id, second_id);
    worker.drain_finalizations(true);
    assert_published(&catalog.handle(), &first_id, &first_path);
    assert_eq!(
        worker.move_to_long_term("camera", &first_path, &first_id)?,
        first_path
    );
    worker.finalize_all();
    assert_published(&catalog.handle(), &second_id, &second_path);
    assert_eq!(samples(&first_path), 2);
    assert_eq!(samples(&second_path), 2);
    assert!(!root.join("legacy-medium").exists());
    assert!(!root.join("legacy-archive").exists());
    catalog.shutdown();
    Ok(())
}

#[test]
fn all_disabled_volumes_reject_recording_without_binding_or_opening_roots() -> anyhow::Result<()> {
    let mut config = storage_config(&format!("disabled-named-worker-{}", uuid::Uuid::new_v4()));
    let root = config.long_term_path.clone();
    std::fs::create_dir_all(&root)?;
    config.medium_term_path = root.join("medium");
    config.long_term_path = root.join("archive");
    config.short_term_duration = Duration::ZERO;
    config.flush_interval = Duration::ZERO;
    let missing = root.join("disabled-missing");
    let id = VolumeId::parse("draft")?;
    config.named_volumes = Some(VolumeConfiguration {
        volumes: vec![Volume {
            id: id.clone(),
            root: missing.clone(),
            roles: vec![VolumeRole::Active],
            state: VolumeState::Disabled,
            priority: 0,
            capacity_bytes: Some(MEBIBYTE_BYTES),
            minimum_free_bytes: 0,
            warning_free_bytes: 0,
            critical_free_bytes: 0,
            sources: vec![],
            groups: vec![],
        }],
        placement: vec![PlacementRule {
            role: VolumeRole::Active,
            source: None,
            group: None,
            candidates: vec![id],
            strategy: PlacementStrategy::Priority,
            allow_fallback: false,
        }],
    });
    let catalog = RecordingCatalog::open(&config.recording_catalog_path)?;
    config.initialize_named_volumes(catalog.handle())?;
    assert!(config.volume_runtime.is_some());
    let archive = config.long_term_path.clone();
    let mut worker = WriterWorker::new(
        config,
        RecordingDemand::new(Duration::ZERO),
        Some(catalog.handle()),
    );
    let now = Instant::now();
    for offset in [0, 40] {
        worker.ingest(
            RecordingStreamIdentity::legacy("camera"),
            key_frame(now + Duration::from_millis(offset)),
        );
    }
    worker.finalize_all();
    let paths = LongTermStore::new(archive).finalized_segments("camera")?;
    assert!(paths.is_empty());
    assert_eq!(catalog.handle().stats()?.recording_files, 0);
    assert_eq!(
        catalog.handle().volume_location(Request::Usage)?,
        Reply::Usage(vec![])
    );
    assert!(!missing.exists());
    catalog.shutdown();
    Ok(())
}

fn active_privacy() -> crate::privacy::PrivacySchedule {
    crate::privacy::PrivacySchedule {
        enabled: true,
        timezone: "UTC".into(),
        temporary_override: None,
        keep_camera_connected: true,
        windows: [("00:00", "12:00"), ("12:00", "00:00")]
            .into_iter()
            .map(|(start, end)| crate::privacy::PrivacyWindow {
                weekdays: (1..=7).collect(),
                start: start.into(),
                end: end.into(),
            })
            .collect(),
    }
}

#[test]
fn named_worker_privacy_boundary_finalizes_and_excludes_private_frame() -> anyhow::Result<()> {
    let (root, catalog, config) = named_fixture()?;
    let privacy = Arc::new(PrivacyRegistry::default());
    let health = RecordingHealthRegistry::default();
    let admission = RecordingAdmission::new(health.clone());
    *admission.privacy.write().unwrap() = Some(privacy.clone());
    let mut worker = WriterWorker::new_with_health(
        config,
        RecordingDemand::new(Duration::ZERO),
        Some(catalog.handle()),
        health,
        admission,
    );
    let identity = RecordingStreamIdentity::legacy("camera");
    let now = Instant::now();
    for offset in [0, 40] {
        worker.handle_command(Command::Ingest {
            identity: identity.clone(),
            frame: key_frame(now + Duration::from_millis(offset)),
            discontinuity: false,
        });
    }
    privacy.replace_schedules(std::collections::BTreeMap::from([(
        "camera".into(),
        active_privacy(),
    )]))?;
    worker.handle_command(Command::Ingest {
        identity: identity.clone(),
        frame: key_frame(now + Duration::from_millis(80)),
        discontinuity: false,
    });
    assert!(worker.pipelines.is_empty());
    assert_eq!(catalog.handle().stats()?.recording_files, 1);
    privacy.replace_schedules(std::collections::BTreeMap::new())?;
    for offset in [120, 160] {
        worker.handle_command(Command::Ingest {
            identity: identity.clone(),
            frame: key_frame(now + Duration::from_millis(offset)),
            discontinuity: false,
        });
    }
    worker.finalize_all();
    let paths = std::fs::read_dir(root.join("primary"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(paths.len(), 2);
    assert_eq!(paths.iter().map(|path| samples(path)).sum::<u32>(), 4);
    for path in paths {
        assert_published(
            &catalog.handle(),
            path.file_stem().unwrap().to_str().unwrap(),
            &path,
        );
    }
    catalog.shutdown();
    Ok(())
}

#[test]
fn named_event_boost_records_sub_and_main_gops_in_one_owned_file() -> anyhow::Result<()> {
    let (root, catalog, config) = named_fixture()?;
    let engine = StorageEngine::start_with_catalog(config, catalog.handle());
    let storage = engine.handle();
    storage.configure_camera_recording(
        "camera",
        CameraRecordingMode::EventBoost,
        Duration::from_secs(60),
    );
    let now = Instant::now();
    for offset in [0, 40] {
        storage.ingest_stream(
            RecordingStreamIdentity::new("camera", "sub", "camera"),
            key_frame(now + Duration::from_millis(offset)),
        );
    }
    storage.note_camera_event("camera");
    for offset in [80, 120] {
        storage.ingest_stream(
            RecordingStreamIdentity::new("camera", "main", "camera"),
            key_frame(now + Duration::from_millis(offset)),
        );
    }
    engine.shutdown();
    let fragments =
        catalog
            .handle()
            .media_fragments_in_range("camera/sub", i64::MIN + 1, i64::MAX)?;
    assert!(!fragments.is_empty());
    let path = PathBuf::from(&fragments[0].path);
    assert!(path.starts_with(root.join("primary")));
    assert!(
        fragments
            .iter()
            .all(|fragment| fragment.path == fragments[0].path)
    );
    assert_eq!(samples(&path), 4);
    assert_published(&catalog.handle(), &fragments[0].recording_id, &path);
    assert!(
        catalog
            .handle()
            .media_fragments_in_range("camera/main", i64::MIN + 1, i64::MAX)?
            .is_empty()
    );
    catalog.shutdown();
    Ok(())
}

#[test]
fn fresh_default_volume_records_with_catalog_ownership() -> anyhow::Result<()> {
    let base = std::env::temp_dir().join(format!("fresh-default-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&base)?;
    #[cfg(unix)]
    let base = std::fs::canonicalize(base)?;
    let mut settings = StorageToml {
        short_term_secs: 0,
        flush_interval_secs: 0,
        minimum_free_gb: 0,
        critical_free_gb: 0,
        warning_free_gb: 0,
        ..StorageToml::default()
    };
    crate::storage::volumes::bootstrap::initialize(&mut settings, &base)?;
    let mut config = StorageConfig::from_toml(&settings);
    let binding = config.metadata.as_ref().unwrap();
    let catalog = RecordingCatalog::open_managed(
        &config.recording_catalog_path,
        &binding.authority(),
        &binding.root_identity(),
    )?;
    config.initialize_named_volumes(catalog.handle())?;
    let mut worker = WriterWorker::new(
        config,
        RecordingDemand::new(Duration::ZERO),
        Some(catalog.handle()),
    );
    let now = Instant::now();
    let identity = RecordingStreamIdentity::legacy("camera");
    worker.ingest(identity.clone(), key_frame(now));
    worker.ingest(identity, key_frame(now + Duration::from_millis(40)));
    let writer = worker.pipelines["camera"].medium_term.as_ref().unwrap();
    let id = writer.recording_id().to_owned();
    let path = writer.active_path().to_path_buf();
    worker.finalize_all();
    let Reply::Location(Some(location)) =
        catalog.handle().volume_location(Request::Lookup(Object {
            kind: Kind::Recording,
            id,
        }))?
    else {
        panic!("default recording has no owner");
    };
    assert_eq!(location.volume, "media");
    assert_eq!(path, base.join("storage/media").join(location.relative_key));
    assert_eq!(samples(&path), 2);
    drop(worker);
    catalog.shutdown();
    Ok(())
}

#[test]
fn broken_writer_is_discarded_and_recovers_on_next_keyframe() -> anyhow::Result<()> {
    let (root, catalog, config) = named_fixture()?;
    let handle = catalog.handle();
    let mut worker = WriterWorker::new(config, RecordingDemand::new(Duration::ZERO), Some(handle));
    let identity = RecordingStreamIdentity::legacy("camera");
    let now = Instant::now();
    worker.ingest(identity.clone(), key_frame(now));
    worker.ingest(identity.clone(), key_frame(now + Duration::from_millis(40)));
    let first_id = worker.pipelines["camera"]
        .medium_term
        .as_ref()
        .unwrap()
        .recording_id()
        .to_owned();

    worker.pipelines["camera"]
        .medium_term
        .as_ref()
        .unwrap()
        .mark_file_failed();
    assert!(
        worker
            .direct_write("camera", key_frame(now + Duration::from_millis(80)))
            .is_err()
    );
    assert!(worker.pipelines["camera"].medium_term.is_none());

    worker.ingest(identity, key_frame(now + Duration::from_millis(120)));
    let recovered = worker.pipelines["camera"].medium_term.as_ref().unwrap();
    let second_id = recovered.recording_id().to_owned();
    let second_path = recovered.active_path().to_path_buf();
    assert_ne!(second_id, first_id);
    assert!(!recovered.is_broken());

    worker.finalize_all();
    assert_published(&catalog.handle(), &second_id, &second_path);
    assert_eq!(samples(&second_path), 1);

    drop(worker);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
    Ok(())
}
