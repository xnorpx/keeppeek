mod archive_discovery;

use super::*;
use crate::storage::{
    RecordingCatalog,
    catalog::locations::{Kind, Object, Reply, Request},
    volumes::runtime::{Manager, tests::fixture},
};
use crate::storage::{
    catalog::locations::export_cleanup::Action,
    volumes::{PlacementRequest, VolumeRole},
};

fn persist_history(state: &mut ServerState, root: &Path) {
    let path = root.join("history.json");
    persist_export_jobs(&path, &state.export_jobs.lock().unwrap()).unwrap();
    state.export_history_path = Some(Arc::new(path));
}

fn recover_without_volumes(state: &ServerState, catalog: RecordingCatalogHandle) -> ServerState {
    let mut recovered = super::tests::media_test_state();
    recovered.storage_config.long_term_path = state.storage_config.long_term_path.clone();
    recovered.export_history_path = state.export_history_path.clone();
    assert!(recovered.storage_config.volume_runtime.is_none());
    recovered.with_recording_catalog(catalog)
}

#[test]
fn ready_named_export_survives_recovery_without_its_volume() {
    let (root, catalog, manager, mut state, request) = setup(16 * 1024 * 1024);
    create_export_job(&state, "owner", request).unwrap();
    assert_eq!(
        completed(&state).status,
        proto::ExportJobStatus::Ready as i32
    );
    persist_history(&mut state, &root);
    let recovered = recover_without_volumes(&state, catalog.handle());
    assert!(recovered.export_history_error.is_none());
    cleanup_expired_exports(&recovered);
    assert_eq!(
        export_job(&recovered, "owner", "named-export")
            .unwrap()
            .status,
        proto::ExportJobStatus::Ready as i32
    );
    let error = download_export(
        &recovered,
        "owner",
        proto::DownloadExport {
            job_id: "named-export".to_owned(),
            channel: proto::DataChannelKind::ReliableData as i32,
            artifact: 0,
        },
    )
    .unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Unavailable);
    assert!(matches!(
        catalog
            .handle()
            .volume_location(Request::Lookup(object(&state)))
            .unwrap(),
        Reply::Location(Some(_))
    ));
    drop(recovered);
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn interrupted_named_export_retirement_survives_history_pruning() {
    let (root, catalog, manager, mut state, mut request) = setup(16 * 1024 * 1024);
    request.burn_in_timestamp = true;
    create_export_job(&state, "owner", request).unwrap();
    let object = object(&state);
    let reservation = manager
        .reserve(VolumeRole::Export, "127.0.0.1", &[], object.clone(), 64)
        .unwrap()
        .unwrap();
    let path = reservation.path().to_path_buf();
    let mut writer = reservation.open().unwrap();
    writer.write_all(b"interrupted mp4").unwrap();
    drop(writer);
    {
        let mut jobs = state.export_jobs.lock().unwrap();
        let record = jobs.get_mut("named-export").unwrap();
        record.job.status = proto::ExportJobStatus::Running as i32;
        record.job.burn_in_timestamp = false;
        record.completed_at_ms = None;
    }
    persist_history(&mut state, &root);
    let recovered = recover_without_volumes(&state, catalog.handle());
    assert!(recovered.export_history_error.is_none());
    let load = || {
        catalog
            .handle()
            .volume_location(Request::ExportCleanup(Action::Load(object.id.clone())))
            .unwrap()
    };
    let Reply::ExportCleanup(Some(before)) = load() else {
        panic!("recovery must journal retirement before forgetting an interrupted attempt");
    };
    assert!(before.allocation.is_some());
    assert_eq!(
        export_job(&recovered, "owner", "named-export")
            .unwrap()
            .status,
        proto::ExportJobStatus::Failed as i32
    );
    recovered
        .export_jobs
        .lock()
        .unwrap()
        .get_mut("named-export")
        .unwrap()
        .updated_at_ms = 0;
    cleanup_expired_exports(&recovered);
    assert!(export_job(&recovered, "owner", "named-export").is_err());
    let Reply::ExportCleanup(Some(after)) = load() else {
        panic!("history pruning must preserve retirement");
    };
    assert_eq!(before, after);
    assert_eq!(std::fs::read(path).unwrap(), b"interrupted mp4");
    drop(recovered);
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn malformed_export_history_is_preserved_and_disables_creation() {
    let (root, catalog, manager, mut state, request) = setup(16 * 1024 * 1024);
    let path = root.join("history.json");
    let original = b"{\"version\":1,\"jobs\":[broken history";
    std::fs::write(&path, original).unwrap();
    state.export_history_path = Some(Arc::new(path.clone()));
    let recovered = recover_without_volumes(&state, catalog.handle());
    assert!(recovered.export_history_error.is_some());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let error = create_export_job(&recovered, "owner", request).unwrap_err();
    assert_eq!(error.code, proto::ErrorCode::Unavailable);
    cleanup_expired_exports(&recovered);
    assert_eq!(std::fs::read(path).unwrap(), original);
    drop(recovered);
    drop(state);
    drop(manager);
    catalog.shutdown();
}

fn write_source(
    root: &Path,
    catalog: RecordingCatalogHandle,
    codec: crate::storage::VideoCodec,
    frames: u32,
    spacing_ms: u64,
) -> (i64, i64) {
    // All retained fixture samples must already exist when an export is requested.
    let started = Instant::now() - Duration::from_millis(u64::from(frames) * spacing_ms);
    let mut writer = crate::storage::medium_term::MediumTermWriter::create_with_catalog(
        root,
        "front-door/sub",
        started,
        8 * 1024,
        catalog.clone(),
    )
    .unwrap();
    let (source, variant) = match codec {
        crate::storage::VideoCodec::H264 => ("cc-4k-640x360-h264.mp4", mp4::MediaType::H264),
        crate::storage::VideoCodec::H265 => ("cc-4k-640x360-h265.mp4", mp4::MediaType::H265),
    };
    let payload = super::tests::fixture_video_keyframe(source, variant);
    for frame in 0..frames {
        let elapsed = Duration::from_millis(u64::from(frame) * spacing_ms);
        writer
            .append_one(crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: started + elapsed,
                timestamp: Some(elapsed),
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec,
                    is_keyframe: true,
                    width: 640,
                    height: 368,
                    data: payload.clone(),
                }),
            })
            .unwrap();
    }
    writer.finalize().unwrap();
    let fragments = catalog
        .media_fragments_in_range("front-door/sub", 0, i64::MAX)
        .unwrap();
    let last = fragments.last().unwrap();
    (
        fragments[0].start_ms,
        last.start_ms + i64::try_from(last.duration_ms).unwrap(),
    )
}

pub(super) type ExportFixture = (
    PathBuf,
    RecordingCatalog,
    Manager,
    ServerState,
    proto::CreateExportJob,
);

pub(super) fn setup(limit: u64) -> ExportFixture {
    setup_for_codec(limit, crate::storage::VideoCodec::H264)
}

pub(super) fn setup_for_codec(limit: u64, codec: crate::storage::VideoCodec) -> ExportFixture {
    setup_for_source(limit, codec, 2, 1000)
}

pub(super) fn setup_with_frames(limit: u64, frames: u32, spacing_ms: u64) -> ExportFixture {
    setup_for_source(limit, crate::storage::VideoCodec::H264, frames, spacing_ms)
}

fn setup_for_source(
    limit: u64,
    codec: crate::storage::VideoCodec,
    frames: u32,
    spacing_ms: u64,
) -> ExportFixture {
    let (root, catalog, manager) = fixture(limit).unwrap();
    let (start, end) = write_source(
        &root.join("recordings"),
        catalog.handle(),
        codec,
        frames,
        spacing_ms,
    );
    let mut state = super::tests::media_test_state();
    state.catalog = Some(catalog.handle());
    state.storage_config.long_term_path = root.join("legacy");
    state.storage_config.volume_runtime = Some(Arc::new(manager.clone()));
    let request = proto::CreateExportJob {
        job_id: "named-export".to_owned(),
        source_id: "127.0.0.1".to_owned(),
        stream_id: "main".to_owned(),
        start_time: Some(millis_timestamp(start)),
        end_time: Some(millis_timestamp(end)),
        allow_partial: false,
        burn_in_timestamp: false,
        guest_range_preparation: None,
        event_seed: None,
        timelapse: None,
    };
    (root, catalog, manager, state, request)
}

pub(super) fn pin_metadata(state: &mut ServerState, manager: &Manager) {
    let primary = &manager.configuration().volumes[0];
    let root = crate::storage::volumes::root::Root::open(&primary.root).unwrap();
    let identity = root.identity().clone();
    let handoff = Uuid::new_v4();
    let binding = crate::config::MetadataBinding {
        volume_id: primary.id.clone(),
        catalog_file: format!("catalog-{handoff}.db"),
        history_file: format!("exports-{handoff}.json"),
        catalog_id: Uuid::new_v4().to_string(),
        generation: 1,
        filesystem: identity.filesystem,
        root_identity: identity.directory,
    };
    root.initialize_history(&binding.history_file).unwrap();
    state.storage_config.recording_catalog_path = primary.root.join(&binding.catalog_file);
    state.storage_config.metadata = Some(binding);
}

pub(super) fn completed(state: &ServerState) -> proto::ExportJob {
    completed_for(state, "owner")
}

fn completed_for(state: &ServerState, requester: &str) -> proto::ExportJob {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let job = export_job(state, requester, "named-export").unwrap();
        if job.status != proto::ExportJobStatus::Running as i32 {
            return job;
        }
        assert!(Instant::now() < deadline, "export did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn object(state: &ServerState) -> Object {
    Object {
        kind: Kind::Export,
        id: state
            .export_jobs
            .lock()
            .unwrap()
            .get("named-export")
            .unwrap()
            .artifact_id
            .clone(),
    }
}

#[test]
fn named_export_is_published_and_downloads_verified_mp4() {
    let (root, catalog, manager, state, request) = setup(16 * 1024 * 1024);
    create_export_job(&state, "owner", request).unwrap();
    let ready = completed(&state);
    assert_eq!(ready.status, proto::ExportJobStatus::Ready as i32);
    let Reply::Location(Some(location)) = catalog
        .handle()
        .volume_location(Request::Lookup(object(&state)))
        .unwrap()
    else {
        panic!("ready export must have a named catalog location");
    };
    assert_eq!(location.volume, "primary");
    let path = manager.owned_path(&location).unwrap();
    assert!(path.starts_with(root.join("primary").canonicalize().unwrap()));
    let (_, messages) = download_export(
        &state,
        "owner",
        proto::DownloadExport {
            job_id: "named-export".to_owned(),
            channel: proto::DataChannelKind::ReliableData as i32,
            artifact: 0,
        },
    )
    .unwrap();
    let mut bytes = Vec::new();
    for message in messages {
        let Some(proto::message::Message::Export(export)) = message.message.message else {
            panic!("download must contain export messages");
        };
        let Some(proto::export_message::Message::FileChunk(chunk)) = export.message else {
            panic!("download must contain file chunks");
        };
        bytes.extend_from_slice(&chunk.payload);
    }
    assert_eq!(bytes, std::fs::read(path).unwrap());
    assert_eq!(
        encode_lower_hex(Sha256::digest(&bytes)),
        ready.sha256.unwrap()
    );
    let length = u64::try_from(bytes.len()).unwrap();
    assert!(mp4::Mp4Reader::read_header(std::io::Cursor::new(bytes), length).is_ok());
    assert!(
        !state
            .storage_config
            .long_term_path
            .join(".exports")
            .exists()
    );
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn full_matched_export_volume_never_falls_back_to_legacy() {
    let (_root, catalog, manager, state, request) = setup(1);
    create_export_job(&state, "owner", request).unwrap();
    let failed = completed(&state);
    assert_eq!(failed.status, proto::ExportJobStatus::Failed as i32);
    assert!(matches!(
        catalog
            .handle()
            .volume_location(Request::Lookup(object(&state)))
            .unwrap(),
        Reply::Location(None)
    ));
    assert!(
        !state
            .storage_config
            .long_term_path
            .join(".exports")
            .exists()
    );
    assert!(
        download_export(
            &state,
            "owner",
            proto::DownloadExport {
                job_id: "named-export".to_owned(),
                channel: proto::DataChannelKind::ReliableData as i32,
                artifact: 0,
            }
        )
        .is_err()
    );
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn obsolete_download_checksum_failure_does_not_retire_retried_export() {
    let (_root, catalog, manager, state, request) = setup(16 * 1024 * 1024);
    create_export_job(&state, "owner", request).unwrap();
    assert_eq!(
        completed(&state).status,
        proto::ExportJobStatus::Ready as i32
    );
    let obsolete = state
        .export_jobs
        .lock()
        .unwrap()
        .get("named-export")
        .unwrap()
        .clone();
    export_storage::download::checksum_failure(&state, &obsolete);
    retry_export_job(&state, "owner", "named-export").unwrap();
    assert_eq!(
        completed(&state).status,
        proto::ExportJobStatus::Ready as i32
    );
    let current = object(&state);
    assert_ne!(current.id, obsolete.artifact_id);
    export_storage::download::checksum_failure(&state, &obsolete);
    assert_eq!(
        export_job(&state, "owner", "named-export").unwrap().status,
        proto::ExportJobStatus::Ready as i32
    );
    assert!(matches!(
        catalog
            .handle()
            .volume_location(Request::ExportCleanup(Action::Load(current.id.clone())))
            .unwrap(),
        Reply::ExportCleanup(None)
    ));
    let Reply::Location(Some(location)) = catalog
        .handle()
        .volume_location(Request::Lookup(current))
        .unwrap()
    else {
        panic!("the current export must remain published");
    };
    assert!(manager.owned_path(&location).unwrap().is_file());
    assert!(
        download_export(
            &state,
            "owner",
            proto::DownloadExport {
                job_id: "named-export".to_owned(),
                channel: proto::DataChannelKind::ReliableData as i32,
                artifact: 0,
            }
        )
        .is_ok()
    );
    drop(state);
    drop(manager);
    catalog.shutdown();
}

pub(super) fn move_manager(root: &Path, catalog: RecordingCatalogHandle) -> Manager {
    use crate::storage::volumes::{
        PlacementRule, PlacementStrategy, Volume, VolumeConfiguration, VolumeId, VolumeState,
    };
    // ponytail: Reuse the protected-root fixture instead of a second ACL setup helper.
    let (secondary, unused_catalog, unused_manager) = fixture(16 * 1024 * 1024).unwrap();
    drop(unused_manager);
    unused_catalog.shutdown();
    let volumes = [
        ("primary", root.join("primary")),
        ("secondary", secondary.join("primary")),
    ]
    .into_iter()
    .map(|(id, root)| Volume {
        id: VolumeId::parse(id).unwrap(),
        root,
        roles: vec![VolumeRole::Active, VolumeRole::Export],
        state: VolumeState::Enabled,
        priority: 0,
        capacity_bytes: Some(16 * 1024 * 1024),
        minimum_free_bytes: 0,
        warning_free_bytes: 0,
        critical_free_bytes: 0,
        sources: vec![],
        groups: vec![],
    })
    .collect();
    Manager::new(
        VolumeConfiguration {
            volumes,
            placement: vec![PlacementRule {
                role: VolumeRole::Export,
                source: None,
                group: None,
                candidates: vec![VolumeId::parse("secondary").unwrap()],
                strategy: PlacementStrategy::Priority,
                allow_fallback: false,
            }],
        },
        catalog,
    )
    .unwrap()
}

#[test]
fn named_export_download_resolves_moved_location_despite_stale_job_path() {
    let (root, catalog, initial, mut state, request) = setup(16 * 1024 * 1024);
    create_export_job(&state, "owner", request).unwrap();
    let ready = completed(&state);
    assert_eq!(ready.status, proto::ExportJobStatus::Ready as i32);
    let stale = state
        .export_jobs
        .lock()
        .unwrap()
        .get("named-export")
        .unwrap()
        .path
        .clone()
        .unwrap();
    let original = std::fs::read(&stale).unwrap();
    let manager = move_manager(&root, catalog.handle());
    state.storage_config.volume_runtime = Some(Arc::new(manager.clone()));
    let move_id = uuid::Uuid::new_v4().to_string();
    assert!(
        manager
            .move_object(
                &move_id,
                object(&state),
                &PlacementRequest {
                    role: VolumeRole::Export,
                    source: "127.0.0.1",
                    group: "",
                    required_bytes: ready.bytes_written,
                },
                &[],
                || false
            )
            .unwrap()
    );
    assert!(manager.retire_move(&move_id).unwrap());
    assert!(!stale.exists());
    let Reply::Location(Some(location)) = catalog
        .handle()
        .volume_location(Request::Lookup(object(&state)))
        .unwrap()
    else {
        panic!("moved export must remain published");
    };
    assert_eq!(location.volume, "secondary");
    let (_, messages) = download_export(
        &state,
        "owner",
        proto::DownloadExport {
            job_id: "named-export".to_owned(),
            channel: proto::DataChannelKind::ReliableData as i32,
            artifact: 0,
        },
    )
    .unwrap();
    assert_eq!(downloaded_bytes(messages), original);
    assert_eq!(
        state
            .export_jobs
            .lock()
            .unwrap()
            .get("named-export")
            .unwrap()
            .path
            .as_ref(),
        Some(&stale)
    );
    drop(state);
    drop(initial);
    drop(manager);
    catalog.shutdown();
}

fn downloaded_bytes(messages: Vec<OutboundDataMessage>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for message in messages {
        let Some(proto::message::Message::Export(export)) = message.message.message else {
            panic!("download must contain export messages");
        };
        let Some(proto::export_message::Message::FileChunk(chunk)) = export.message else {
            panic!("download must contain file chunks");
        };
        bytes.extend_from_slice(&chunk.payload);
    }
    bytes
}

fn completed_named_export() -> (PathBuf, RecordingCatalog, Manager, ServerState) {
    let (root, catalog, manager, state, request) = setup(16 * 1024 * 1024);
    create_export_job(&state, "owner", request).unwrap();
    assert_eq!(
        completed(&state).status,
        proto::ExportJobStatus::Ready as i32
    );
    (root, catalog, manager, state)
}

fn archive_completed_export(
    root: &Path,
    catalog: &RecordingCatalog,
    state: &ServerState,
) -> (crate::storage::archive::Worker, String) {
    use crate::storage::{
        archive::{Worker, settings::Settings},
        volumes::root::Root,
    };
    let archive_root = Root::open(root).unwrap();
    drop(archive_root.create_private_child("archive").unwrap());
    let settings = Settings {
        target_id: "export-archive".into(),
        root: root.join("archive"),
        enabled: true,
        automatic: false,
        source_ids: vec![],
        minimum_age_secs: 0,
        evict_after_archive: false,
        retention_days: None,
        maximum_object_bytes: 4 * 1024 * 1024 * 1024,
        maximum_pending_count: 256,
        maximum_pending_bytes: 64 * 1024 * 1024 * 1024,
        operation_timeout_secs: 30,
        maximum_attempts: 3,
    };
    let worker = Worker::start(settings, catalog.handle()).unwrap();
    worker.handle().request_probe().unwrap();
    let bind_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let health = worker.handle().health();
        if !health.probe_pending {
            assert!(health.available, "archive destination probe failed");
            break;
        }
        assert!(
            Instant::now() < bind_deadline,
            "archive destination probe did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let request = proto::CopyArchiveObject {
        job_id: id.clone(),
        object_id: export_record(state).artifact_id,
        kind: proto::StorageObjectKind::Export as i32,
    };
    let job = super::storage_archive::copy(state, &worker.handle(), request).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = worker.handle().get(&job.job_id).unwrap();
        if current.state == "ready" {
            break;
        }
        assert!(
            current.state != "failed" && Instant::now() < deadline,
            "archive export did not become ready: {:?}",
            current.error
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    (worker, id)
}

fn assert_archived_export_replay(
    state: &ServerState,
    handle: &crate::storage::archive::Handle,
    archive_job_id: &str,
    artifact_id: &str,
) {
    let replay = super::storage_archive::copy(
        state,
        handle,
        proto::CopyArchiveObject {
            job_id: archive_job_id.into(),
            object_id: artifact_id.into(),
            kind: proto::StorageObjectKind::Export as i32,
        },
    )
    .unwrap();
    assert_eq!(replay.job_id, archive_job_id);
    assert_eq!(replay.state, "ready");
    for (kind, object_id) in [
        (proto::StorageObjectKind::Recording, artifact_id),
        (proto::StorageObjectKind::Export, "different-export"),
    ] {
        assert!(
            super::storage_archive::copy(
                state,
                handle,
                proto::CopyArchiveObject {
                    job_id: archive_job_id.into(),
                    object_id: object_id.into(),
                    kind: kind as i32,
                }
            )
            .is_err()
        );
    }
}

#[test]
fn archived_export_download_survives_expiry_history_prune_and_source_retirement() {
    archived_export_after_primary_retirement();
}

fn archived_export_after_primary_retirement() -> (Vec<u8>, String) {
    let (root, catalog, manager, state) = completed_named_export();
    let record = export_record(&state);
    let original = std::fs::read(record.path.as_ref().unwrap()).unwrap();
    let (worker, archive_job_id) = archive_completed_export(&root, &catalog, &state);
    let request = proto::DownloadExport {
        job_id: "named-export".into(),
        channel: proto::DataChannelKind::ReliableData as i32,
        artifact: 0,
    };
    {
        let mut jobs = state.export_jobs.lock().unwrap();
        jobs.get_mut("named-export").unwrap().job.expires_at = Some(millis_timestamp(0));
    }
    export_storage::history::expire(&state);
    assert_eq!(
        export_record(&state).job.status,
        proto::ExportJobStatus::Expired as i32
    );
    state
        .export_jobs
        .lock()
        .unwrap()
        .get_mut("named-export")
        .unwrap()
        .updated_at_ms = 0;
    export_storage::history::expire(&state);
    assert!(state.export_jobs.lock().unwrap().is_empty());
    assert_archived_export_replay(
        &state,
        &worker.handle(),
        &archive_job_id,
        &record.artifact_id,
    );
    assert!(
        manager
            .finish_export_retirement(&record.artifact_id)
            .unwrap()
    );
    assert!(!record.path.as_ref().unwrap().exists());
    {
        use crate::storage::catalog::archive::deletion::{Request, Selection};
        let handle = worker.handle();
        let preview = handle
            .deletion(Request::Preview {
                actor: "admin".into(),
                policy: handle.deletion_policy().unwrap(),
                selection: Selection::Explicit(archive_job_id),
            })
            .unwrap();
        assert_eq!(preview.items[0].state, "primary_unavailable");
        assert!(preview.id.is_empty());
        assert!(preview.revision.is_empty());
        assert!(preview.nonce.is_none());
        assert_eq!(preview.expires_ms, 0);
    }
    let (result, messages) = download_export(&state, "owner", request.clone()).unwrap();
    let job = result.job.unwrap();
    assert_eq!(job.job_id, "named-export");
    let bytes = downloaded_bytes(messages);
    assert_eq!(bytes, original);
    let expected_sha256 = job.sha256.unwrap();
    assert_eq!(
        download_export(&state, "other", request.clone())
            .unwrap_err()
            .code,
        proto::ErrorCode::NotFound
    );
    state
        .privacy
        .replace_profile_overrides(std::collections::BTreeMap::from([(
            "127.0.0.1".into(),
            true,
        )]))
        .unwrap();
    assert_eq!(
        download_export(&state, "owner", request).unwrap_err().code,
        proto::ErrorCode::Rejected
    );
    assert_eq!(
        create_export_job(&state, "owner", record.request)
            .unwrap_err()
            .code,
        proto::ErrorCode::Rejected
    );
    worker.shutdown().unwrap();
    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
    (bytes, expected_sha256)
}

#[test]
#[ignore = "requires FFmpeg on PATH and KEEPPEEK_ARCHIVE_REHEARSAL_ROOT on the destination volume"]
fn archived_export_owner_download_decodes_on_a_clean_destination_volume() -> anyhow::Result<()> {
    use anyhow::{Context as _, ensure};
    use sha2::{Digest as _, Sha256};
    use std::io::Write as _;

    let destination = std::env::var_os("KEEPPEEK_ARCHIVE_REHEARSAL_ROOT").context(
        "set KEEPPEEK_ARCHIVE_REHEARSAL_ROOT to an existing directory on the destination volume",
    )?;
    let directory =
        PathBuf::from(destination).join(format!("keeppeek-archive-export-{}", Uuid::new_v4()));
    let (bytes, expected_sha256) = archived_export_after_primary_retirement();
    std::fs::create_dir(&directory)?;
    let path = directory.join("recovered.mp4");
    let mut file = std::fs::File::create_new(&path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    let recovered = std::fs::read(&path)?;
    let sha256 = encode_lower_hex(Sha256::digest(&recovered));
    ensure!(
        sha256 == expected_sha256 && recovered == bytes,
        "restored export bytes changed"
    );
    let decoded = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-v", "error", "-xerror", "-i"])
        .arg(&path)
        .args([
            "-map",
            "0:v:0",
            "-f",
            "framehash",
            "-hash",
            "SHA256",
            "pipe:1",
        ])
        .output()
        .context("run FFmpeg for the recovered export")?;
    ensure!(
        decoded.status.success(),
        "FFmpeg rejected recovered export: {}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let frames = std::str::from_utf8(&decoded.stdout)?
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count();
    ensure!(frames > 0, "recovered export yielded no decoded pictures");
    println!(
        "recovered export bytes={} sha256={sha256} decoded_frames={frames}",
        recovered.len()
    );
    std::fs::remove_file(path)?;
    std::fs::remove_dir(directory)?;
    Ok(())
}

#[test]
fn archive_deletion_removes_redundant_export_and_preserves_primary_download() {
    use crate::storage::catalog::archive::deletion::{Request, Selection};
    let (root, catalog, manager, state) = completed_named_export();
    let record = export_record(&state);
    let original = std::fs::read(record.path.as_ref().unwrap()).unwrap();
    let (worker, id) = archive_completed_export(&root, &catalog, &state);
    let handle = worker.handle();
    let plan = handle
        .deletion(Request::Preview {
            actor: "admin".into(),
            policy: handle.deletion_policy().unwrap(),
            selection: Selection::Explicit(id.clone()),
        })
        .unwrap();
    assert_eq!(plan.items[0].state, "eligible");
    handle
        .deletion(Request::Confirm {
            actor: "admin".into(),
            policy: handle.deletion_policy().unwrap(),
            plan: plan.id,
            revision: plan.revision,
            nonce: plan.nonce.unwrap(),
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let current = handle.get(&id).unwrap();
        if cfg!(windows) && current.state == "deleted" {
            break;
        }
        if cfg!(unix)
            && current.error.as_deref() == Some("archive_primary_write_protection_required")
        {
            assert_eq!(current.state, "ready");
            assert_eq!(current.deletion.unwrap().phase, "blocked");
            assert_eq!(
                std::fs::read(
                    current
                        .binding
                        .root
                        .join(format!("{}.mp4", current.object_id))
                )
                .unwrap(),
                original
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "redundant export deletion did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let request = proto::DownloadExport {
        job_id: "named-export".into(),
        channel: proto::DataChannelKind::ReliableData as i32,
        artifact: 0,
    };
    let (_, messages) = download_export(&state, "owner", request).unwrap();
    assert_eq!(downloaded_bytes(messages), original);
    assert_eq!(std::fs::read(record.path.unwrap()).unwrap(), original);
    drop(handle);
    worker.shutdown().unwrap();
    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn queued_archive_export_fences_expiry_until_cancelled() {
    use crate::storage::{
        archive::target::ObjectId,
        catalog::archive::{Admission, Binding, Request as ArchiveRequest},
        volumes::root::Root,
    };
    let (root, catalog, manager, state) = completed_named_export();
    let archive_root = Root::open(&root).unwrap();
    drop(archive_root.create_private_child("archive").unwrap());
    let archive_root = Root::open(&root.join("archive")).unwrap();
    let metadata =
        export_storage::archive::metadata_for_copy(&state, &export_record(&state).artifact_id)
            .unwrap();
    let artifact_id = export_record(&state).artifact_id;
    let handle = catalog.handle();
    handle
        .archive(ArchiveRequest::Bind(Binding {
            id: "export-archive".into(),
            root: root.join("archive"),
            identity: archive_root.identity().clone(),
        }))
        .unwrap();
    let id = ObjectId::random().to_string();
    handle
        .archive(ArchiveRequest::Enqueue(Admission {
            job_id: id.clone(),
            recording_id: artifact_id.clone(),
            kind: "export".into(),
            target: "export-archive".into(),
            object_limit: 4 * 1024 * 1024 * 1024,
            count_limit: 256,
            bytes_limit: 64 * 1024 * 1024 * 1024,
            export_job_id: Some(metadata.original_job_id),
            export_metadata: Some(metadata.json),
        }))
        .unwrap();
    assert!(
        handle
            .volume_location(Request::RetireExport(artifact_id.clone()))
            .is_err()
    );
    handle.archive(ArchiveRequest::Cancel(id)).unwrap();
    assert!(
        handle
            .volume_location(Request::RetireExport(artifact_id))
            .is_ok()
    );
    drop(state);
    drop(manager);
    catalog.shutdown();
}

fn export_record(state: &ServerState) -> ExportJobRecord {
    state
        .export_jobs
        .lock()
        .unwrap()
        .get("named-export")
        .unwrap()
        .clone()
}

fn managed_history_fixture() -> (PathBuf, RecordingCatalog, Manager, ServerState) {
    let (directory, catalog, manager) = fixture(16 * 1024 * 1024).unwrap();
    let primary = &manager.configuration().volumes[0].root;
    let identity = crate::storage::volumes::root::Root::open(primary)
        .unwrap()
        .identity()
        .clone();
    let handoff = uuid::Uuid::new_v4();
    let binding = crate::config::MetadataBinding {
        volume_id: manager.configuration().volumes[0].id.clone(),
        catalog_file: format!("catalog-{handoff}.db"),
        history_file: format!("exports-{handoff}.json"),
        catalog_id: uuid::Uuid::new_v4().to_string(),
        generation: 1,
        filesystem: identity.filesystem,
        root_identity: identity.directory,
    };
    let history = primary.join(&binding.history_file);
    std::fs::write(&history, b"{\"version\":1,\"jobs\":[]}\n").unwrap();
    let mut state = super::tests::media_test_state();
    state.catalog = None;
    state.storage_config.long_term_path = directory.join("legacy");
    state.storage_config.recording_catalog_path = primary.join(&binding.catalog_file);
    state.storage_config.metadata_history_path = Some(history.clone());
    state.storage_config.metadata = Some(binding);
    state.export_history_path = Some(Arc::new(history));
    let legacy = state
        .storage_config
        .long_term_path
        .join(".exports/history.json");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(legacy, b"unrelated legacy history").unwrap();
    (directory, catalog, manager, state)
}

#[test]
fn managed_export_history_restores_and_persists_only_at_its_bound_path() {
    let (_directory, catalog, manager, mut state) = managed_history_fixture();
    let history = state.storage_config.metadata_history_path.clone().unwrap();
    let legacy = state
        .storage_config
        .long_term_path
        .join(".exports/history.json");
    export_storage::history::restore(&mut state);
    assert!(state.export_history_error.is_none());
    assert!(state.export_jobs.lock().unwrap().is_empty());
    export_storage::history::persist(&state, &state.export_jobs.lock().unwrap()).unwrap();
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&history).unwrap()).unwrap();
    assert_eq!(persisted["version"], 1);
    assert_eq!(persisted["jobs"], serde_json::json!([]));
    assert_eq!(std::fs::read(legacy).unwrap(), b"unrelated legacy history");
    assert_eq!(state.export_history_path.as_deref(), Some(&history));
    assert!(!state.storage_config.recording_catalog_path.exists());
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn missing_managed_export_history_disables_recovery_without_recreating_it() {
    let (_directory, catalog, manager, mut state) = managed_history_fixture();
    let history = state.storage_config.metadata_history_path.clone().unwrap();
    std::fs::remove_file(&history).unwrap();
    export_storage::history::restore(&mut state);
    assert!(state.export_history_error.is_some());
    assert!(!history.exists());
    assert!(export_storage::history::persist(&state, &state.export_jobs.lock().unwrap()).is_err());
    assert!(!history.exists());
    let legacy = state
        .storage_config
        .long_term_path
        .join(".exports/history.json");
    assert_eq!(std::fs::read(legacy).unwrap(), b"unrelated legacy history");
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn replaced_managed_history_root_rejects_restore_and_persist_without_overwriting_either_file() {
    let (directory, catalog, manager, mut state) = managed_history_fixture();
    export_storage::history::restore(&mut state);
    assert!(state.export_history_error.is_none());
    let history = state.storage_config.metadata_history_path.clone().unwrap();
    let original = std::fs::read(&history).unwrap();
    let primary = history.parent().unwrap();
    let retained = directory.join("retained-primary");
    drop(manager);
    std::fs::rename(primary, &retained).unwrap();
    std::fs::create_dir(primary).unwrap();
    let unrelated = b"{ \"jobs\": [], \"version\": 1 }\n";
    std::fs::write(&history, unrelated).unwrap();
    let replacement = crate::storage::volumes::root::Root::open(primary).unwrap();
    assert_ne!(
        *replacement.identity(),
        state
            .storage_config
            .metadata
            .as_ref()
            .unwrap()
            .root_identity()
    );
    drop(replacement);
    export_storage::history::restore(&mut state);
    assert!(state.export_history_error.is_some());
    assert!(export_storage::history::persist(&state, &state.export_jobs.lock().unwrap()).is_err());
    assert_eq!(std::fs::read(&history).unwrap(), unrelated);
    assert_eq!(
        std::fs::read(retained.join(history.file_name().unwrap())).unwrap(),
        original
    );
    let legacy = state
        .storage_config
        .long_term_path
        .join(".exports/history.json");
    assert_eq!(std::fs::read(legacy).unwrap(), b"unrelated legacy history");
    drop(state);
    catalog.shutdown();
}

fn history_with_records(records: &[&ExportJobRecord]) -> Vec<u8> {
    serde_json::to_vec(&PersistedExportHistory {
        version: EXPORT_HISTORY_VERSION,
        jobs: records
            .iter()
            .map(|record| PersistedExportJobRecord::from_record(record))
            .collect(),
    })
    .unwrap()
}

#[test]
fn history_snapshot_rejects_duplicate_job_and_artifact_ids_but_accepts_distinct_records() {
    let (_root, catalog, manager, state) = completed_named_export();
    let first = export_record(&state);
    let mut second = first.clone();
    second.request.job_id = "other-export".to_owned();
    second.job.job_id = "other-export".to_owned();
    second.artifact_id = uuid::Uuid::new_v4().to_string();
    validate_export_history_snapshot(&history_with_records(&[&first, &second])).unwrap();
    let mut duplicate_job = second.clone();
    duplicate_job.request.job_id = first.request.job_id.clone();
    duplicate_job.job.job_id = first.job.job_id.clone();
    assert!(
        validate_export_history_snapshot(&history_with_records(&[&first, &duplicate_job])).is_err()
    );
    let mut duplicate_artifact = second;
    duplicate_artifact.artifact_id = first.artifact_id.clone();
    assert!(
        validate_export_history_snapshot(&history_with_records(&[&first, &duplicate_artifact]))
            .is_err()
    );
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn duplicate_export_history_is_rejected_before_reconciliation_can_remove_an_artifact() {
    let (root, catalog, manager, mut state) = completed_named_export();
    let original = export_record(&state);
    let Reply::Location(Some(location)) = catalog
        .handle()
        .volume_location(Request::Lookup(object(&state)))
        .unwrap()
    else {
        panic!("completed export must have a named location");
    };
    let volume = manager
        .configuration()
        .volumes
        .iter()
        .find(|volume| volume.id.as_str() == location.volume)
        .unwrap();
    let artifact = volume.root.join(&location.relative_key);
    let retained = std::fs::read(&artifact).unwrap();
    let mut failed = original.clone();
    failed.job.status = proto::ExportJobStatus::Failed as i32;
    let mut duplicate = original;
    duplicate.artifact_id = uuid::Uuid::new_v4().to_string();
    let bytes = history_with_records(&[&failed, &duplicate]);
    let history = root.join("duplicate-history.json");
    std::fs::write(&history, &bytes).unwrap();
    state.export_history_path = Some(Arc::new(history.clone()));
    let recovered = recover_without_volumes(&state, catalog.handle());
    assert!(recovered.export_history_error.is_some());
    assert_eq!(std::fs::read(&artifact).unwrap(), retained);
    assert_eq!(std::fs::read(&history).unwrap(), bytes);
    assert!(recovered.export_jobs.lock().unwrap().is_empty());
    drop(recovered);
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn named_export_cleanup_and_recovery_preserve_unowned_fallback_directory() {
    let (root, catalog, manager, state) = completed_named_export();
    let mut record = export_record(&state);
    let fallback = state.storage_config.long_term_path.join(".exports");
    let unrelated = fallback.join(&record.job.job_id).join(&record.artifact_id);
    std::fs::create_dir_all(&unrelated).unwrap();
    let marker = unrelated.join("unrelated-owner.txt");
    std::fs::write(&marker, b"not managed by this export").unwrap();
    record.job.status = proto::ExportJobStatus::Failed as i32;
    for _ in 0..2 {
        export_storage::history::recover(&mut record, &fallback, Some(&catalog.handle()), 1)
            .unwrap();
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"not managed by this export"
        );
        cleanup_export_attempt_artifacts(&state, &record.job.job_id, &record.artifact_id).unwrap();
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"not managed by this export"
        );
    }
    assert!(matches!(
        catalog
            .handle()
            .volume_location(Request::ExportCleanup(Action::Load(
                record.artifact_id.clone()
            ),))
            .unwrap(),
        Reply::ExportCleanup(Some(_))
    ));
    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn download_persists_managed_history_and_cannot_recreate_missing_history() {
    let (root, catalog, manager, mut state) = completed_named_export();
    let (metadata_dir, metadata_catalog, metadata_manager, metadata_state) =
        managed_history_fixture();
    state.storage_config.metadata = metadata_state.storage_config.metadata.clone();
    state.storage_config.metadata_history_path =
        metadata_state.storage_config.metadata_history_path.clone();
    state.storage_config.recording_catalog_path =
        metadata_state.storage_config.recording_catalog_path.clone();
    let history = state.storage_config.metadata_history_path.clone().unwrap();
    let decoy = root.join("unrelated-history.json");
    std::fs::write(&decoy, b"unrelated history").unwrap();
    state.export_history_path = Some(Arc::new(decoy.clone()));
    let original = std::fs::read(export_record(&state).path.unwrap()).unwrap();
    let request = proto::DownloadExport {
        job_id: "named-export".into(),
        channel: proto::DataChannelKind::ReliableData as i32,
        artifact: 0,
    };
    let (_, messages) = download_export(&state, "owner", request.clone()).unwrap();
    assert_eq!(downloaded_bytes(messages), original);
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&history).unwrap()).unwrap();
    assert_eq!(persisted["jobs"].as_array().unwrap().len(), 1);
    assert!(export_record(&state).downloaded_at_ms.is_some());
    assert_eq!(std::fs::read(&decoy).unwrap(), b"unrelated history");
    std::fs::remove_file(&history).unwrap();
    for _ in 0..2 {
        assert!(download_export(&state, "owner", request.clone()).is_err());
        assert!(!history.exists());
        assert_eq!(std::fs::read(&decoy).unwrap(), b"unrelated history");
    }
    drop(state);
    drop(manager);
    catalog.shutdown();
    drop(metadata_state);
    drop(metadata_manager);
    metadata_catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(metadata_dir).unwrap();
}

fn archive_deletion_response(
    state: &ServerState,
    principal: &ApiPrincipal,
    action: proto::archive_command::Action,
) -> Result<proto::ArchiveDeletionPreview, ControlCommandError> {
    let command = proto::ArchiveCommand {
        action: Some(action),
    };
    let proto::ok::Result::ArchiveResult(result) =
        super::storage_archive::dispatch(state, principal, command)?
    else {
        panic!("expected archive result")
    };
    let Some(proto::archive_result::Result::DeletionPreview(preview)) = result.result else {
        panic!("expected archive deletion preview")
    };
    Ok(preview)
}

#[test]
fn confirmed_archive_receipt_replays_without_the_worker_but_new_confirmation_is_refused() {
    use proto::archive_command::Action;
    let (root, catalog, manager, mut state) = completed_named_export();
    let (worker, job) = archive_completed_export(&root, &catalog, &state);
    state.storage_config.archive_runtime = Some(worker.handle());
    let administrator = ApiPrincipal::local("127.0.0.1".parse().unwrap());
    let preview = Action::PreviewDeletion(proto::PreviewArchiveDeletion {
        selection: Some(proto::preview_archive_deletion::Selection::JobId(
            job.clone(),
        )),
    });
    let confirm = |plan: &proto::ArchiveDeletionPreview| {
        assert!(!plan.confirmation_nonce.is_empty());
        Action::ConfirmDeletion(proto::ConfirmArchiveDeletion {
            plan_id: plan.plan_id.clone(),
            expected_revision: plan.revision.clone(),
            confirmation_nonce: plan.confirmation_nonce.clone(),
        })
    };
    let first = archive_deletion_response(&state, &administrator, preview.clone()).unwrap();
    let second = archive_deletion_response(&state, &administrator, preview).unwrap();
    let receipt = archive_deletion_response(&state, &administrator, confirm(&first)).unwrap();
    assert!(receipt.confirmed);
    state.storage_config.archive_runtime = None;
    worker.shutdown().unwrap();
    let restored = archive_deletion_response(&state, &administrator, confirm(&first)).unwrap();
    assert!(restored.confirmed && restored.confirmation_nonce.is_empty());
    assert_eq!(restored.plan_id, receipt.plan_id);
    assert_eq!(restored.revision, receipt.revision);
    assert_eq!(restored.items[0].job_id, job);
    let refused = archive_deletion_response(&state, &administrator, confirm(&second)).unwrap_err();
    assert_eq!(refused.code, proto::ErrorCode::Rejected);
    assert_eq!(refused._http_status, 503);
    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

fn offline_archive_jobs(
    state: &ServerState,
    admin: &ApiPrincipal,
    after: &str,
) -> proto::ArchiveJobList {
    let command = proto::ArchiveCommand {
        action: Some(proto::archive_command::Action::List(
            proto::ListArchiveJobs {
                after_job_id: after.into(),
                limit: 1,
            },
        )),
    };
    let proto::ok::Result::ArchiveResult(result) =
        super::storage_archive::dispatch(state, admin, command).unwrap()
    else {
        panic!("expected archive response")
    };
    let Some(proto::archive_result::Result::Jobs(page)) = result.result else {
        panic!("expected archive job page")
    };
    assert!(!page.status.as_ref().unwrap().runtime_available);
    page
}

fn discover_offline_archive_job(state: &ServerState, admin: &ApiPrincipal) -> String {
    let page = offline_archive_jobs(state, admin, "");
    let [job] = page.jobs.as_slice() else {
        panic!("expected only the pending deletion")
    };
    assert_eq!(job.action, "delete");
    assert_eq!(job.target_id, "unavailable-target");
    assert_eq!(page.next_after_job_id, job.job_id);
    assert!(
        offline_archive_jobs(state, admin, &page.next_after_job_id)
            .jobs
            .is_empty()
    );
    let command = proto::ArchiveCommand {
        action: Some(proto::archive_command::Action::Get(proto::GetArchiveJob {
            job_id: job.job_id.clone(),
        })),
    };
    let proto::ok::Result::ArchiveResult(result) =
        super::storage_archive::dispatch(state, admin, command).unwrap()
    else {
        panic!("expected archive response")
    };
    let Some(proto::archive_result::Result::Job(found)) = result.result else {
        panic!("expected archive job")
    };
    assert_eq!(&found, job);
    found.job_id
}

#[test]
fn administrator_can_withdraw_an_offline_queued_archive_deletion_before_changing_target() {
    use crate::storage::catalog::{archive, maintenance::jobs::Nonce};
    use proto::archive_command::Action;
    let (root, catalog, manager, mut state) = completed_named_export();
    let (worker, job) = archive_completed_export(&root, &catalog, &state);
    let policy = worker.handle().deletion_policy().unwrap();
    state.storage_config.archive_runtime = Some(worker.handle());
    let administrator = ApiPrincipal::local("127.0.0.1".parse().unwrap());
    let preview = archive_deletion_response(
        &state,
        &administrator,
        Action::PreviewDeletion(proto::PreviewArchiveDeletion {
            selection: Some(proto::preview_archive_deletion::Selection::JobId(
                job.clone(),
            )),
        }),
    )
    .unwrap();
    state.storage_config.archive_runtime = None;
    worker.shutdown().unwrap();
    assert!(
        offline_archive_jobs(&state, &administrator, "")
            .jobs
            .is_empty()
    );
    let ordinary_cancel = proto::ArchiveCommand {
        action: Some(Action::Cancel(proto::CancelArchiveJob {
            job_id: job.clone(),
        })),
    };
    assert_eq!(
        super::storage_archive::dispatch(&state, &administrator, ordinary_cancel)
            .unwrap_err()
            ._http_status,
        503
    );
    // Persist the confirmation without waking a worker, as at a restart before its first claim.
    catalog
        .handle()
        .archive(archive::Request::Deletion(
            archive::deletion::Request::Confirm {
                actor: administrator.id(),
                policy,
                plan: preview.plan_id.clone(),
                revision: preview.revision.clone(),
                nonce: Nonce::parse(&preview.confirmation_nonce).unwrap(),
            },
        ))
        .unwrap();
    assert_eq!(
        super::storage_archive::validate_claim_recovery(&state, None)
            .unwrap_err()
            ._http_status,
        409
    );
    // An unrelated configuration update leaves the already-saved binding untouched.
    super::storage_archive::validate_saved_binding_change(&state, None, None).unwrap();
    let command = proto::ArchiveCommand {
        action: Some(Action::Cancel(proto::CancelArchiveJob {
            job_id: discover_offline_archive_job(&state, &administrator),
        })),
    };
    let proto::ok::Result::ArchiveResult(result) =
        super::storage_archive::dispatch(&state, &administrator, command).unwrap()
    else {
        panic!("expected archived job");
    };
    let Some(proto::archive_result::Result::Job(retained)) = result.result else {
        panic!("expected retained replica");
    };
    assert_eq!(retained.job_id, job);
    assert!(
        offline_archive_jobs(&state, &administrator, "")
            .jobs
            .is_empty()
    );
    assert_eq!(retained.state, "ready");
    assert!(retained.action.is_empty() && retained.error_code.is_empty());
    let receipt = archive_deletion_response(
        &state,
        &administrator,
        Action::ConfirmDeletion(proto::ConfirmArchiveDeletion {
            plan_id: preview.plan_id,
            expected_revision: preview.revision,
            confirmation_nonce: preview.confirmation_nonce,
        }),
    )
    .unwrap();
    assert_eq!(receipt.items[0].state, "blocked");
    super::storage_archive::validate_claim_recovery(&state, None).unwrap();
    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn save_runtime_settings_blocks_disabling_archive_while_deletion_recovery_is_pending_and_preserves_none()
 {
    use crate::storage::{
        archive::settings::Settings as ArchiveSettings,
        catalog::{archive, maintenance::jobs::Nonce},
    };
    use proto::archive_command::Action;

    let (root, catalog, manager, mut state) = completed_named_export();
    let (worker, job) = archive_completed_export(&root, &catalog, &state);
    let policy = worker.handle().deletion_policy().unwrap();
    state.storage_config.archive_runtime = Some(worker.handle());
    let administrator = ApiPrincipal::local("127.0.0.1".parse().unwrap());
    let preview = archive_deletion_response(
        &state,
        &administrator,
        Action::PreviewDeletion(proto::PreviewArchiveDeletion {
            selection: Some(proto::preview_archive_deletion::Selection::JobId(job)),
        }),
    )
    .unwrap();
    state.storage_config.archive_runtime = None;
    worker.shutdown().unwrap();
    catalog
        .handle()
        .archive(archive::Request::Deletion(
            archive::deletion::Request::Confirm {
                actor: administrator.id(),
                policy,
                plan: preview.plan_id,
                revision: preview.revision,
                nonce: Nonce::parse(&preview.confirmation_nonce).unwrap(),
            },
        ))
        .unwrap();

    let medium_term_path = root.join("medium");
    let long_term_path = root.join("legacy");
    let recording_catalog_path = long_term_path.join("recordings.db");
    let event_thumbnail_path = long_term_path.join(".event-thumbnails");
    let archive_root = root.join("archive");
    std::fs::create_dir_all(&medium_term_path).unwrap();
    std::fs::create_dir_all(&event_thumbnail_path).unwrap();
    state.storage_config.medium_term_path = medium_term_path.clone();
    state.storage_config.long_term_path = long_term_path.clone();
    state.storage_config.recording_catalog_path = recording_catalog_path.clone();
    state.storage_config.event_thumbnail_path = event_thumbnail_path.clone();

    let config_path = root.join("config.toml");
    crate::config::write_private_file(
        &config_path,
        format!(
            r#"
            host = "127.0.0.1"
            port = 3000

            [storage]
            medium_term_path = {medium_term_path:?}
            long_term_path = {long_term_path:?}

            [storage.archive]
            target_id = "export-archive"
            root = {archive_root:?}
            enabled = true
            "#
        )
        .as_bytes(),
    )
    .unwrap();
    state.camera_config_path = Some(config_path.clone());

    let build_update = |archive, port| super::RuntimeSettingsUpdate {
        host: "127.0.0.1".to_owned(),
        port,
        expected_configuration_revision: String::new(),
        storage: super::RuntimeStorageSettingsUpdate {
            archive,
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
            minimum_free_gb: 0,
            maximum_used_percent: None,
            warning_free_gb: 0,
            critical_free_gb: 0,
            cleanup_hysteresis_gb: 0,
            pre_recording_stream_max_bytes: crate::config::default_pre_recording_stream_max_bytes(),
            pre_recording_global_max_bytes: crate::config::default_pre_recording_global_max_bytes(),
        },
        move_existing_recordings: false,
    };
    let disabled_archive = || ArchiveSettings {
        target_id: "export-archive".into(),
        root: archive_root.clone(),
        enabled: false,
        automatic: false,
        source_ids: vec![],
        minimum_age_secs: 0,
        evict_after_archive: false,
        retention_days: None,
        maximum_object_bytes: 4 * 1024 * 1024 * 1024,
        maximum_pending_count: 256,
        maximum_pending_bytes: 64 * 1024 * 1024 * 1024,
        operation_timeout_secs: 30,
        maximum_attempts: 3,
    };

    let disable_error =
        super::save_runtime_settings(build_update(Some(disabled_archive()), 3200), &state)
            .err()
            .expect("disabling archive must fail");
    assert_eq!(disable_error._http_status, 409);

    // Older runtime settings commands omit archive (None) and must preserve [storage.archive].
    let preserved = super::save_runtime_settings(build_update(None, 3201), &state).unwrap();
    assert_eq!(preserved.config.port, 3201);
    assert!(
        crate::config::load_config(&config_path)
            .unwrap()
            .storage
            .archive
            .expect("archive configuration must remain preserved")
            .enabled
    );

    let cancel = proto::ArchiveCommand {
        action: Some(Action::Cancel(proto::CancelArchiveJob {
            job_id: discover_offline_archive_job(&state, &administrator),
        })),
    };
    super::storage_archive::dispatch(&state, &administrator, cancel).unwrap();
    super::save_runtime_settings(build_update(Some(disabled_archive()), 3202), &state).unwrap();
    assert!(
        !crate::config::load_config(&config_path)
            .unwrap()
            .storage
            .archive
            .expect("disabled archive configuration must remain present")
            .enabled
    );

    drop(state);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn archived_export_preserves_sharing_metadata_and_fences_typed_create_and_retry() {
    let (root, catalog, manager, mut state, request) = setup(16 * 1024 * 1024);
    let source_identity = Uuid::new_v4();
    super::export_provenance_tests::configured_source(&mut state, &root, source_identity);
    state.export_history_path = Some(Arc::new(root.join("export-history.json")));
    let principal = ApiPrincipal::local("127.0.0.1".parse().unwrap());
    export_storage::provenance::create_for_principal(&state, &principal, request.clone()).unwrap();
    assert_eq!(
        completed_for(&state, &principal.id()).status,
        proto::ExportJobStatus::Ready as i32
    );
    let original = export_record(&state);
    assert!(original.verified_media_bounds().is_some());
    let (worker, _) = archive_completed_export(&root, &catalog, &state);
    let (archived, _) = export_storage::archive::snapshot(&state, &principal.id(), &request.job_id)
        .unwrap()
        .unwrap();
    assert_eq!(archived.source_identity, Some(source_identity));
    assert_eq!(archived.owner_key, original.owner_key);
    let original_proof = original.media_proof.as_ref().unwrap();
    let archived_proof = archived.media_proof.as_ref().unwrap();
    assert_eq!(original_proof.version, SOURCE_BOUNDS_PROOF_VERSION);
    assert!(original_proof.source_bounds.is_some());
    assert_eq!(archived_proof.version, 1);
    assert!(archived_proof.source_bounds.is_none());
    assert_eq!(archived_proof.artifact_id, original_proof.artifact_id);
    assert_eq!(archived_proof.sha256, original_proof.sha256);
    assert_eq!(archived_proof.bytes, original_proof.bytes);
    assert_eq!(
        archived.verified_media_bounds(),
        original.verified_media_bounds()
    );
    assert!(archived.job.expires_at.is_none());
    assert!(archived.path.is_none());
    state.export_jobs.lock().unwrap().clear();
    for result in [
        export_storage::provenance::create_for_principal(&state, &principal, request.clone()),
        export_storage::provenance::retry_for_principal(&state, &principal, &request.job_id),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.code, proto::ErrorCode::Rejected);
        assert_eq!(error._http_status, 409);
        assert!(error.message.contains("durable archive copy"));
        assert!(state.export_jobs.lock().unwrap().is_empty());
    }
    worker.shutdown().unwrap();
    drop(state);
    drop(manager);
    catalog.shutdown();
}

#[test]
fn export_publication_replays_identical_evidence_after_an_unconfirmed_ack() -> anyhow::Result<()> {
    use crate::storage::catalog::locations::UnconfirmedOutcome;
    use std::io::Write as _;

    let (_, catalog, manager) = fixture(128)?;
    for committed in [false, true] {
        let object = Object {
            kind: Kind::Export,
            id: Uuid::new_v4().simple().to_string(),
        };
        let mut file = manager
            .reserve(VolumeRole::Export, "camera", &[], object.clone(), 8)?
            .unwrap()
            .open()?;
        file.write_all(b"export")?;
        let evidence = file.evidence()?;
        let mut calls = 0;
        super::export_storage::confirm_publication(
            || {
                calls += 1;
                if calls == 1 {
                    if committed {
                        file.publish(evidence.clone())?;
                    }
                    return Err(UnconfirmedOutcome.into());
                }
                file.publish(evidence.clone())
            },
            || false,
        )?;
        assert_eq!(calls, 2);
        let Reply::Location(Some(found)) =
            catalog.handle().volume_location(Request::Lookup(object))?
        else {
            panic!("expected one published export");
        };
        assert_eq!(found.bytes, 6);
        assert_eq!(found.digest, evidence.digest);
    }
    catalog.shutdown();
    Ok(())
}

#[test]
fn export_publication_skips_the_catalog_when_already_cancelled() {
    let mut calls = 0;
    let error = super::export_storage::confirm_publication(
        || {
            calls += 1;
            Ok(())
        },
        || true,
    )
    .unwrap_err();
    assert_eq!(calls, 0);
    assert_eq!(error.to_string(), "export cancelled");
}

#[test]
fn export_publication_stops_on_cancellation_hard_errors_or_a_second_lost_ack() {
    use crate::storage::catalog::locations::UnconfirmedOutcome;
    use std::cell::Cell;

    for (cancel_after_first, unconfirmed, expected_calls) in
        [(true, true, 1), (false, false, 1), (false, true, 2)]
    {
        let calls = Cell::new(0);
        let error = super::export_storage::confirm_publication(
            || {
                calls.set(calls.get() + 1);
                if unconfirmed {
                    Err(UnconfirmedOutcome.into())
                } else {
                    anyhow::bail!("publication refused")
                }
            },
            || cancel_after_first && calls.get() > 0,
        )
        .unwrap_err();
        assert_eq!(calls.get(), expected_calls);
        if cancel_after_first {
            assert_eq!(error.to_string(), "export cancelled");
        } else {
            assert_eq!(error.is::<UnconfirmedOutcome>(), unconfirmed);
        }
    }
}

#[test]
fn save_runtime_settings_syncs_default_named_volume_limits_without_clobbering_multi_volume() {
    use crate::storage::volumes::{Volume, VolumeConfiguration, VolumeId, VolumeRole, VolumeState};

    let make_volume = |id: &str, roles: Vec<VolumeRole>, cap: Option<u64>| Volume {
        id: VolumeId::parse(id).unwrap(),
        root: std::path::PathBuf::from(format!("/tmp/{id}")),
        roles,
        state: VolumeState::Enabled,
        priority: 0,
        capacity_bytes: cap,
        minimum_free_bytes: 10 * super::GIBIBYTE_BYTES,
        warning_free_bytes: 20 * super::GIBIBYTE_BYTES,
        critical_free_bytes: 5 * super::GIBIBYTE_BYTES,
        sources: vec![],
        groups: vec![],
    };

    let current = crate::storage::StorageConfig::from_toml(&crate::config::StorageToml {
        long_term_max_gb: 1_024,
        event_thumbnail_max_mb: 1_024,
        minimum_free_gb: 10,
        warning_free_gb: 20,
        critical_free_gb: 5,
        cleanup_hysteresis_gb: 5,
        ..crate::config::StorageToml::default()
    });
    let mut single_volumes = VolumeConfiguration {
        volumes: vec![
            make_volume(
                "media",
                vec![VolumeRole::Active, VolumeRole::Archive],
                Some(1_024 * super::GIBIBYTE_BYTES),
            ),
            make_volume(
                "images",
                vec![VolumeRole::Thumbnail],
                Some(1_024 * super::MEBIBYTE_BYTES),
            ),
        ],
        placement: vec![],
    };
    let next = crate::config::StorageToml {
        long_term_max_gb: 130,
        event_thumbnail_max_mb: 2_048,
        minimum_free_gb: 12,
        warning_free_gb: 24,
        critical_free_gb: 6,
        cleanup_hysteresis_gb: 5,
        ..crate::config::StorageToml::default()
    };
    super::sync_named_volumes_with_storage_limits(&current, &next, &mut single_volumes);
    assert_eq!(
        single_volumes.volumes[0].capacity_bytes,
        Some(130 * super::GIBIBYTE_BYTES)
    );
    assert_eq!(
        single_volumes.volumes[1].capacity_bytes,
        Some(2_048 * super::MEBIBYTE_BYTES)
    );
    assert_eq!(
        single_volumes.volumes[0].minimum_free_bytes,
        12 * super::GIBIBYTE_BYTES
    );
    assert_eq!(
        single_volumes.volumes[0].warning_free_bytes,
        24 * super::GIBIBYTE_BYTES
    );
    assert_eq!(
        single_volumes.volumes[0].critical_free_bytes,
        6 * super::GIBIBYTE_BYTES
    );

    let mut multi_volumes = VolumeConfiguration {
        volumes: vec![
            make_volume(
                "media-a",
                vec![VolumeRole::Active],
                Some(500 * super::GIBIBYTE_BYTES),
            ),
            make_volume(
                "media-b",
                vec![VolumeRole::Archive],
                Some(500 * super::GIBIBYTE_BYTES),
            ),
        ],
        placement: vec![],
    };
    super::sync_named_volumes_with_storage_limits(&current, &next, &mut multi_volumes);
    assert_eq!(
        multi_volumes.volumes[0].capacity_bytes,
        Some(500 * super::GIBIBYTE_BYTES)
    );
    assert_eq!(
        multi_volumes.volumes[1].capacity_bytes,
        Some(500 * super::GIBIBYTE_BYTES)
    );
}
