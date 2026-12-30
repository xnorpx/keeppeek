use super::*;
use crate::storage::catalog::locations::recordings::{Action, Job, Reason};
use crate::storage::volumes::VolumeId;
use crate::storage::{CatalogFragment, CatalogRecording, RecordingCatalog};

#[test]
fn configured_expiry_retires_named_recording_without_capacity_pressure() -> anyhow::Result<()> {
    let (_root, catalog, manager) = tests::fixture(1024)?;
    let (expired, expired_path) = recording(&manager, &catalog, 1000, true)?;
    let (protected, protected_path) = recording(&manager, &catalog, 2000, true)?;
    let handle = catalog.handle();
    handle.set_recording_protected(&protected.id, true)?;
    let settings = toml::from_str("[default]\ncontinuous_days=0.0")?;
    handle.request_retention_settings(Some(&settings))?;
    for _ in 0..32 {
        if !handle.reconcile_retention_runtime(4)?.pending {
            break;
        }
    }
    let volume = VolumeId::parse("primary")?;
    manager.queue_recording_expiry(&volume, &protected.id)?;
    manager.queue_recording_expiry(&volume, &expired.id)?;
    let worker = worker::Worker::start(manager.clone())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while expired_path.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!expired_path.exists());
    assert_eq!(std::fs::read(&protected_path)?, b"initdata");
    worker.shutdown()?;
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn committed_retention_deadlines_fence_named_capacity_and_disk_pressure() -> anyhow::Result<()> {
    use crate::storage::retention::{Policy, Predicate, Rule};
    for reason in [Reason::Capacity, Reason::DiskPressure] {
        let (_root, catalog, manager) = tests::fixture(1024)?;
        let (held, held_path) = recording(&manager, &catalog, 1000, true)?;
        let (eligible, eligible_path) = recording(&manager, &catalog, 2000, true)?;
        let policy = Policy::new(vec![Rule::new(
            "continuous",
            i64::MAX as u64 - 1100,
            Predicate::Continuous,
        )?])?;
        let before = catalog.handle().commit_retention(&held.id, 1, &policy)?;
        let Reply::RecordingRetirement(Some(job)) =
            catalog
                .handle()
                .volume_location(Request::RecordingRetention(Action::Begin {
                    volume: "primary".into(),
                    reason,
                }))?
        else {
            anyhow::bail!("eligible recording retirement missing");
        };
        assert_eq!(job.location.object.id, eligible.id);
        assert!(manager.finish_recording_retirement(&job.operation)?);
        assert!(!eligible_path.exists());
        assert_eq!(std::fs::read(&held_path)?, b"initdata");
        assert_eq!(catalog.handle().retention_decision(&held.id)?, Some(before));
        assert!(matches!(
            catalog
                .handle()
                .volume_location(Request::RecordingRetention(Action::Begin {
                    volume: "primary".into(),
                    reason
                },))?,
            Reply::RecordingRetirement(None)
        ));
        drop(manager);
        catalog.shutdown();
    }
    Ok(())
}

#[test]
fn admitted_named_retirement_rejects_a_new_retention_commitment() -> anyhow::Result<()> {
    use crate::storage::retention::{Policy, Predicate, Rule};
    let (_root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1000, true)?;
    let expired = Policy::new(vec![Rule::new("continuous", 1, Predicate::Continuous)?])?;
    let before = catalog.handle().commit_retention(&object.id, 1, &expired)?;
    let job = begin(&catalog, "primary")?;
    let policy = Policy::new(vec![Rule::new(
        "continuous",
        i64::MAX as u64 - 1100,
        Predicate::Continuous,
    )?])?;
    assert!(
        catalog
            .handle()
            .commit_retention(&object.id, 2, &policy)
            .is_err()
    );
    assert_eq!(
        catalog.handle().retention_decision(&object.id)?,
        Some(before)
    );
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert!(manager.finish_recording_retirement(&job.operation)?);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn restart_preserves_a_future_deadline_on_a_previously_admitted_retirement() -> anyhow::Result<()> {
    use crate::storage::retention::{Policy, Predicate, Rule};
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1000, true)?;
    let policy = Policy::new(vec![Rule::new(
        "continuous",
        i64::MAX as u64 - 1100,
        Predicate::Continuous,
    )?])?;
    let before = catalog.handle().commit_retention(&object.id, 1, &policy)?;
    let configuration = manager.configuration().clone();
    drop(manager);
    catalog.shutdown();
    let operation = {
        let mut authority =
            crate::storage::catalog::authority::Lease::acquire(&root.join("catalog.db"))?;
        let connection = authority.connect()?;
        authority.verify(&connection)?;
        // Simulate a retirement admitted by the version that ignored committed deadlines.
        pollster::block_on(connection.execute(
            "INSERT INTO storage_recording_retirements(operation,recording_id,volume_id,reason)
             SELECT operation,object_id,volume_id,'archive_limit' FROM storage_volume_allocations
             WHERE kind='recording' AND object_id=?1",
            [object.id.as_str()],
        ))?;
        let mut rows = pollster::block_on(connection.query(
            "SELECT operation FROM storage_recording_retirements WHERE recording_id=?1",
            [object.id.as_str()],
        ))?;
        pollster::block_on(rows.next())?.unwrap().get::<String>(0)?
    };
    let catalog = RecordingCatalog::open(&root.join("catalog.db"))?;
    let manager = Manager::new(configuration, catalog.handle())?;
    assert!(manager.finish_recording_retirement(&operation).is_err());
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert_eq!(
        catalog.handle().retention_decision(&object.id)?,
        Some(before)
    );
    drop(manager);
    catalog.shutdown();
    Ok(())
}

fn recording(
    manager: &Manager,
    catalog: &RecordingCatalog,
    started: i64,
    finalized: bool,
) -> anyhow::Result<(Object, PathBuf)> {
    recording_with_bytes(manager, catalog, started, finalized, 8)
}

pub(super) fn recording_with_bytes(
    manager: &Manager,
    catalog: &RecordingCatalog,
    started: i64,
    finalized: bool,
    bytes: u64,
) -> anyhow::Result<(Object, PathBuf)> {
    let object = Object {
        kind: Kind::Recording,
        id: uuid::Uuid::new_v4().to_string(),
    };
    let reservation = manager
        .reserve(VolumeRole::Active, "camera", &[], object.clone(), bytes)?
        .unwrap();
    let path = reservation.path().to_path_buf();
    let mut file = reservation.open()?;
    let mut payload = b"initdata".to_vec();
    payload.resize(usize::try_from(bytes)?, 0);
    file.write_all(&payload)?;
    catalog.handle().upsert_recording(CatalogRecording {
        id: object.id.clone(),
        stream_id: "camera/main".into(),
        source_id: Some("camera".into()),
        logical_stream_id: Some("main".into()),
        started_at_ms: started,
        ended_at_ms: Some(started + 100),
        path: path.to_string_lossy().into_owned(),
        init_offset: 0,
        init_len: 4,
        finalized: false,
    })?;
    catalog.handle().insert_fragment_with_keyframe(
        CatalogFragment {
            recording_id: object.id.clone(),
            sequence: 1,
            start_ms: started,
            duration_ms: 100,
            byte_offset: 4,
            byte_len: 4,
            random_access: true,
        },
        crate::storage::CatalogKeyframe {
            recording_id: object.id.clone(),
            fragment_sequence: 1,
            byte_offset: 4,
            byte_len: 4,
        },
    )?;
    if finalized {
        let evidence = file.evidence()?;
        file.finalize(evidence)?;
    }
    Ok((object, path))
}

fn begin(catalog: &RecordingCatalog, volume: &str) -> anyhow::Result<Box<Job>> {
    let Reply::RecordingRetirement(Some(job)) =
        catalog
            .handle()
            .volume_location(Request::RecordingRetention(Action::Begin {
                volume: volume.into(),
                reason: Reason::Capacity,
            }))?
    else {
        anyhow::bail!("eligible recording retirement missing");
    };
    Ok(job)
}

fn usage(catalog: &RecordingCatalog) -> anyhow::Result<u64> {
    let Reply::Usage(usage) = catalog
        .handle()
        .volume_location_read_only_retried(Request::Usage, None)?
    else {
        anyhow::bail!("usage reply missing");
    };
    Ok(usage.iter().map(|volume| volume.allocated_bytes).sum())
}

fn deletion_job(
    handle: &crate::storage::RecordingCatalogHandle,
    object: &Object,
) -> anyhow::Result<crate::storage::catalog::maintenance::jobs::Job> {
    use crate::storage::catalog::maintenance::{Scope, jobs};
    use anyhow::Context;
    let scope = Scope::Recording {
        source_id: "camera".into(),
        stream_id: "main".into(),
        recording_id: object.id.clone(),
    };
    let snapshot = handle.recording_maintenance_snapshot(scope.clone())?;
    assert!(snapshot.recordings[0].file_identity.is_some());
    let mut job = handle
        .recording_deletion_intent(
            "admin",
            jobs::Action::Prepare(jobs::Intent {
                scope,
                reason: jobs::Reason::Operator,
                expected_revision: snapshot.revision,
            }),
        )
        .context("prepare named deletion")?;
    handle
        .recording_deletion_intent(
            "admin",
            jobs::Action::Confirm {
                id: job.id.clone(),
                nonce: job.confirmation.take().unwrap(),
                expected_revision: job.revision,
            },
        )
        .context("confirm named deletion")?;
    Ok(job)
}

#[test]
fn operator_deletion_of_named_recording_releases_ownership() -> anyhow::Result<()> {
    use anyhow::Context;
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1_000, true)?;
    let handle = catalog.handle();
    let job = deletion_job(&handle, &object)?;
    let archive = crate::storage::long_term::inspection::Archive::open(path.parent().unwrap())?;
    assert!(
        handle
            .execute_recording_deletion("admin", &job.id, &archive)
            .is_err()
    );
    let report = handle
        .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))
        .context("execute named deletion")?;
    assert_eq!(report.deleted, 1);
    assert!(!path.exists());
    assert_eq!(usage(&catalog)?, 0);
    drop(archive);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn operator_deletion_waits_for_named_readers() -> anyhow::Result<()> {
    let (_root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1_000, true)?;
    let handle = catalog.handle();
    let job = deletion_job(&handle, &object)?;
    let (fragments, reader) =
        handle.leased_media_fragments_in_range("camera/main", 1_000, 1_100)?;
    assert_eq!(fragments.len(), 1);
    assert!(
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))
            .is_err()
    );
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert_eq!(usage(&catalog)?, 8);
    drop(reader);
    let completed =
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))?;
    assert_eq!(completed.deleted, 1);
    assert!(!path.exists());
    assert_eq!(usage(&catalog)?, 0);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn operator_deletion_resumes_staged_named_recording_after_restart() -> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1_000, true)?;
    let handle = catalog.handle();
    let job = deletion_job(&handle, &object)?;
    let configuration = manager.configuration().clone();
    let staged = std::cell::Cell::new(false);
    assert!(
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |unstaged| {
                anyhow::ensure!(!staged.get(), "simulated shutdown after staging");
                if unstaged {
                    staged.set(true);
                }
                Ok(())
            })
            .is_err()
    );
    assert!(!path.exists());
    assert_eq!(usage(&catalog)?, 8);
    drop(manager);
    drop(handle);
    catalog.shutdown();
    let catalog = RecordingCatalog::open(&root.join("catalog.db"))?;
    let manager = Manager::new(configuration, catalog.handle())?;
    let report = catalog
        .handle()
        .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))?;
    assert_eq!(report.deleted, 1);
    assert_eq!(usage(&catalog)?, 0);
    assert!(
        catalog
            .handle()
            .recording_deletion_claims("admin", &job.id)
            .is_err()
    );
    let repeated = catalog
        .handle()
        .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))?;
    assert_eq!(repeated.deleted, 1);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn operator_deletion_preserves_unavailable_named_owners() -> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1_000, true)?;
    let handle = catalog.handle();
    let job = deletion_job(&handle, &object)?;
    let configuration = manager.configuration().clone();
    let mut read_only = configuration.clone();
    read_only.volumes[0].state = VolumeState::ReadOnly;
    drop(manager);
    let unavailable = Manager::new(read_only, catalog.handle())?;
    assert!(
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &unavailable, |_| Ok(()))
            .is_err()
    );
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert_eq!(usage(&catalog)?, 8);
    drop(unavailable);
    std::fs::rename(root.join("primary"), root.join("offline"))?;
    let unavailable = Manager::new(configuration.clone(), catalog.handle())?;
    assert!(
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &unavailable, |_| Ok(()))
            .is_err()
    );
    assert_eq!(usage(&catalog)?, 8);
    drop(unavailable);
    tests::create_root(&root.join("primary"))?;
    let replacement = Manager::new(configuration.clone(), catalog.handle());
    if let Ok(replacement) = replacement {
        assert!(
            handle
                .execute_named_recording_deletion_authorized(
                    "admin",
                    &job.id,
                    &replacement,
                    |_| Ok(())
                )
                .is_err()
        );
        drop(replacement);
    }
    assert_eq!(
        std::fs::read(root.join("offline").join(path.file_name().unwrap()))?,
        b"initdata"
    );
    assert_eq!(usage(&catalog)?, 8);
    std::fs::remove_dir(root.join("primary"))?;
    std::fs::rename(root.join("offline"), root.join("primary"))?;
    let restored = Manager::new(configuration, catalog.handle())?;
    let report =
        handle
            .execute_named_recording_deletion_authorized("admin", &job.id, &restored, |_| Ok(()))?;
    assert_eq!(report.deleted, 1);
    assert_eq!(usage(&catalog)?, 0);
    drop(restored);
    catalog.shutdown();
    Ok(())
}

#[test]
fn operator_deletion_uses_moved_recordings_current_named_owner() -> anyhow::Result<()> {
    let (root, catalog, initial) = tests::fixture(1024)?;
    let (object, original) = recording(&initial, &catalog, 1_000, true)?;
    let secondary = root.join("secondary");
    tests::create_root(&secondary)?;
    let mut configuration = initial.configuration().clone();
    configuration
        .volumes
        .push(tests::volume("secondary", secondary, 1024));
    configuration.placement[0].candidates = vec![super::super::VolumeId::parse("secondary")?];
    let manager = Manager::new(configuration, catalog.handle())?;
    let move_id = uuid::Uuid::new_v4().to_string();
    assert!(manager.move_object(
        &move_id,
        object.clone(),
        &PlacementRequest {
            role: VolumeRole::Active,
            source: "camera",
            group: "",
            required_bytes: 8,
        },
        &[],
        || false
    )?);
    let job = deletion_job(&catalog.handle(), &object)?;
    assert!(
        catalog
            .handle()
            .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))
            .is_err()
    );
    assert!(manager.retire_move(&move_id)?);
    assert!(!original.exists());
    let Reply::Location(Some(location)) =
        catalog.handle().volume_location(Request::Lookup(object))?
    else {
        anyhow::bail!("moved recording missing");
    };
    let destination = manager.owned_path(&location)?;
    assert_eq!(std::fs::read(&destination)?, b"initdata");
    let report = catalog
        .handle()
        .execute_named_recording_deletion_authorized("admin", &job.id, &manager, |_| Ok(()))?;
    assert_eq!(report.deleted, 1);
    assert!(!destination.exists());
    assert_eq!(usage(&catalog)?, 0);
    drop(manager);
    drop(initial);
    catalog.shutdown();
    Ok(())
}

#[test]
fn moved_recording_retires_from_its_authoritative_destination() -> anyhow::Result<()> {
    let (root, catalog, initial) = tests::fixture(1024)?;
    let (object, original) = recording(&initial, &catalog, 1000, true)?;
    let secondary = root.join("secondary");
    tests::create_root(&secondary)?;
    let mut configuration = initial.inner.configuration.clone();
    configuration
        .volumes
        .push(tests::volume("secondary", secondary, 1024));
    configuration.placement[0].candidates = vec![super::super::VolumeId::parse("secondary")?];
    let manager = Manager::new(configuration, catalog.handle())?;
    let move_id = uuid::Uuid::new_v4().to_string();
    assert!(manager.move_object(
        &move_id,
        object.clone(),
        &PlacementRequest {
            role: VolumeRole::Active,
            source: "camera",
            group: "",
            required_bytes: 8,
        },
        &[],
        || false
    )?);
    assert!(manager.retire_move(&move_id)?);
    assert!(!original.exists());
    let job = begin(&catalog, "secondary")?;
    assert_eq!(job.location.object, object);
    assert_eq!(job.location.volume, "secondary");
    let destination = manager.owned_path(&job.location)?;
    assert_eq!(std::fs::read(&destination)?, b"initdata");
    assert!(manager.finish_recording_retirement(&job.operation)?);
    assert!(!destination.exists());
    assert_eq!(usage(&catalog)?, 0);
    assert_eq!(
        catalog.handle().volume_location(Request::Lookup(object))?,
        Reply::Location(None)
    );
    assert!(
        catalog
            .handle()
            .media_fragments_in_range("camera/main", 1000, 1100)?
            .is_empty()
    );
    assert!(manager.finish_recording_retirement(&job.operation)?);
    drop(manager);
    drop(initial);
    catalog.shutdown();
    Ok(())
}

#[test]
fn recording_retention_claim_is_volume_scoped_and_excludes_active_and_protected()
-> anyhow::Result<()> {
    let (root, catalog, primary) = tests::fixture(1024)?;
    let secondary_root = root.join("secondary");
    tests::create_root(&secondary_root)?;
    let mut configuration = primary.inner.configuration.clone();
    configuration
        .volumes
        .push(tests::volume("secondary", secondary_root, 1024));
    configuration.placement[0].candidates = vec![super::super::VolumeId::parse("secondary")?];
    let secondary = Manager::new(configuration, catalog.handle())?;
    let (other, other_path) = recording(&secondary, &catalog, 1, true)?;
    let (protected, protected_path) = recording(&primary, &catalog, 2, true)?;
    catalog
        .handle()
        .set_recording_protected(&protected.id, true)?;
    let (active, active_path) = recording(&primary, &catalog, 3, false)?;
    let (eligible, eligible_path) = recording(&primary, &catalog, 4, true)?;
    let job = begin(&catalog, "primary")?;
    assert_eq!(job.location.object, eligible);
    assert_eq!(job.location.volume, "primary");
    assert!(primary.finish_recording_retirement(&job.operation)?);
    assert!(!eligible_path.exists());
    assert!(other_path.exists() && protected_path.exists() && active_path.exists());
    assert!(matches!(
        catalog.handle().volume_location(Request::Lookup(other))?,
        Reply::Location(Some(_))
    ));
    assert!(matches!(
        catalog.handle().volume_location(Request::Lookup(active))?,
        Reply::Location(None)
    ));
    drop(primary);
    drop(secondary);
    catalog.shutdown();
    Ok(())
}

#[test]
fn admitted_recording_retirement_fences_new_readers_and_protection_but_waits_existing_reader()
-> anyhow::Result<()> {
    let (_root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1000, true)?;
    assert_eq!(catalog.handle().legacy_recording_bytes()?, 0);
    assert!(catalog.handle().claim_cleanup_candidate()?.is_none());
    let (fragments, reader) =
        catalog
            .handle()
            .leased_media_fragments_in_range("camera/main", 1000, 1100)?;
    assert_eq!(fragments.len(), 1);
    let job = begin(&catalog, "primary")?;
    assert!(catalog.handle().lease_media_fragments(&fragments).is_err());
    assert!(
        catalog
            .handle()
            .set_recording_protected(&object.id, true)
            .is_err()
    );
    assert!(manager.finish_recording_retirement(&job.operation)?);
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert_eq!(usage(&catalog)?, 8);
    drop(reader);
    assert!(manager.finish_recording_retirement(&job.operation)?);
    assert!(!path.exists());
    assert_eq!(usage(&catalog)?, 0);
    let coverage = catalog.handle().coverage(1000..1100)?;
    let deleted = &coverage.streams[0].deletions[0];
    assert_eq!((deleted.start_ms, deleted.end_ms), (1000, 1100));
    assert_eq!(
        deleted.reason,
        crate::storage::catalog::CatalogDeletionReason::ArchiveLimit
    );
    assert!(
        catalog
            .handle()
            .media_fragments_in_range("camera/main", 1000, 1100)?
            .is_empty()
    );
    assert_eq!(
        catalog.handle().volume_location(Request::Lookup(object))?,
        Reply::Location(None)
    );
    assert!(manager.finish_recording_retirement(&job.operation)?);
    let Reply::RecordingRetirement(Some(done)) =
        catalog
            .handle()
            .volume_location(Request::RecordingRetention(Action::Load(
                job.operation.clone(),
            )))?
    else {
        anyhow::bail!("completed receipt journal missing");
    };
    assert!(done.complete && done.acknowledged);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn recording_retirement_restart_on_read_only_volume_preserves_ownership_until_writable()
-> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1000, true)?;
    let job = begin(&catalog, "primary")?;
    let configuration = manager.inner.configuration.clone();
    drop(manager);
    catalog.shutdown();
    let catalog = RecordingCatalog::open(&root.join("catalog.db"))?;
    let mut read_only = configuration.clone();
    read_only.volumes[0].state = VolumeState::ReadOnly;
    let unavailable = Manager::new(read_only, catalog.handle())?;
    assert!(
        unavailable
            .finish_recording_retirement(&job.operation)
            .is_err()
    );
    assert_eq!(std::fs::read(&path)?, b"initdata");
    assert_eq!(usage(&catalog)?, 8);
    assert_eq!(
        catalog
            .handle()
            .volume_location(Request::Lookup(object.clone()))?,
        Reply::Location(Some(job.location.clone()))
    );
    drop(unavailable);
    let restored = Manager::new(configuration, catalog.handle())?;
    assert!(restored.finish_recording_retirement(&job.operation)?);
    assert!(!path.exists());
    assert_eq!(usage(&catalog)?, 0);
    assert_eq!(
        catalog.handle().volume_location(Request::Lookup(object))?,
        Reply::Location(None)
    );
    assert!(restored.finish_recording_retirement(&job.operation)?);
    drop(restored);
    catalog.shutdown();
    Ok(())
}

#[test]
fn refused_allocation_wakes_retention_then_can_use_reclaimed_capacity() -> anyhow::Result<()> {
    let (_root, catalog, manager) = tests::fixture(32)?;
    let (_recording, path) = recording(&manager, &catalog, 1000, true)?;
    let worker = worker::Worker::start(manager.clone())?;
    let object = Object {
        kind: Kind::Export,
        id: uuid::Uuid::new_v4().to_string(),
    };
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object.clone(), 32)
            .is_err()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if !path.exists() && usage(&catalog)? == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!path.exists());
    let reservation = manager.reserve(VolumeRole::Export, "camera", &[], object, 32)?;
    assert!(reservation.is_some());
    worker.shutdown()?;
    drop(reservation);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn missing_root_retains_recording_journal_until_the_same_root_returns() -> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(1024)?;
    let (object, path) = recording(&manager, &catalog, 1000, true)?;
    let job = begin(&catalog, "primary")?;
    let configuration = manager.configuration().clone();
    drop(manager);
    std::fs::rename(root.join("primary"), root.join("offline"))?;
    let offline = Manager::new(configuration.clone(), catalog.handle())?;
    assert!(offline.finish_recording_retirement(&job.operation).is_err());
    assert_eq!(usage(&catalog)?, 8);
    assert_eq!(
        catalog
            .handle()
            .volume_location(Request::Lookup(object.clone()))?,
        Reply::Location(Some(job.location.clone()))
    );
    drop(offline);
    std::fs::rename(root.join("offline"), root.join("primary"))?;
    let restored = Manager::new(configuration, catalog.handle())?;
    assert!(restored.finish_recording_retirement(&job.operation)?);
    assert!(!path.exists());
    assert_eq!(
        catalog.handle().volume_location(Request::Lookup(object))?,
        Reply::Location(None)
    );
    drop(restored);
    catalog.shutdown();
    Ok(())
}

fn seed_bulk_published_recordings(
    root: &Path,
    first_protected: &str,
    oldest_eligible: &str,
) -> anyhow::Result<Vec<String>> {
    let mut ids = Vec::with_capacity(250);
    let mut authority =
        crate::storage::catalog::authority::Lease::acquire(&root.join("catalog.db"))?;
    let connection = authority.connect()?;
    authority.verify(&connection)?;
    let mut files_sql = String::from(
        "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,finalized_at_ms,path,init_offset,init_len,finalized,protected,cleanup_pending,retention_pending,file_bytes,file_identity) VALUES ",
    );
    let mut frags_sql = String::from(
        "INSERT INTO recording_fragments(recording_id,sequence,start_ms,duration_ms,byte_offset,byte_len,random_access) VALUES ",
    );
    let mut keys_sql = String::from(
        "INSERT INTO recording_keyframes(recording_id,fragment_sequence,byte_offset,byte_len) VALUES ",
    );
    let mut allocs_sql = String::from(
        "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,materialized_bytes,location_revision,file_identity,digest,state) VALUES ",
    );
    let primary_dir = root.join("primary").to_string_lossy().replace('\\', "/");
    let mut first_row = true;
    for index in 0..250_i64 {
        if index == 0 {
            ids.push(first_protected.to_owned());
            continue;
        }
        if index == 5 {
            ids.push(oldest_eligible.to_owned());
            continue;
        }
        let id = format!("seeded-rec-{index:04}");
        let op = format!("seeded-op-{index:04}");
        let started = 10_000 + index;
        let protected = i64::from(index < 5);
        if !first_row {
            files_sql.push(',');
            frags_sql.push(',');
            keys_sql.push(',');
            allocs_sql.push(',');
        }
        first_row = false;
        use std::fmt::Write as _;
        write!(
            files_sql,
            "('{id}','camera/main','camera','main',{started},{},{},'{primary_dir}/{id}.mp4',0,4,1,{protected},0,0,8,'1:{index}')",
            started + 100,
            started + 100,
        )?;
        write!(frags_sql, "('{id}',1,{started},100,4,4,1)")?;
        write!(keys_sql, "('{id}',1,4,4)")?;
        write!(
            allocs_sql,
            "('{op}','recording','{id}','primary',1,'{id}.mp4','{primary_dir}/{id}.mp4',8,8,8,1,'1:{index}',zeroblob(32),'published')"
        )?;
        ids.push(id);
    }
    pollster::block_on(async {
        connection
            .execute_batch("PRAGMA synchronous = NORMAL; BEGIN IMMEDIATE;")
            .await?;
        connection.execute_batch(&files_sql).await?;
        connection.execute_batch(&frags_sql).await?;
        connection.execute_batch(&keys_sql).await?;
        connection.execute_batch(&allocs_sql).await?;
        connection
            .execute_batch(
                "UPDATE storage_volume_bindings
                 SET allocated_bytes = (SELECT COALESCE(SUM(bytes), 0) FROM storage_volume_allocations WHERE volume_id='primary' AND state!='cancelled')
                 WHERE id='primary';
                 COMMIT;",
            )
            .await?;
        anyhow::Ok(())
    })?;
    Ok(ids)
}

#[test]
fn named_retirement_selects_oldest_eligible_across_many_recordings_within_deadline()
-> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(16_384)?;
    let (first_protected, _) = recording(&manager, &catalog, 10_000, true)?;
    catalog
        .handle()
        .set_recording_protected(&first_protected.id, true)?;
    let (oldest_eligible, _) = recording(&manager, &catalog, 10_005, true)?;
    let configuration = manager.configuration().clone();
    drop(manager);
    catalog.shutdown();
    let ids = seed_bulk_published_recordings(&root, &first_protected.id, &oldest_eligible.id)?;
    let catalog = RecordingCatalog::open(&root.join("catalog.db"))?;
    let manager = Manager::new(configuration, catalog.handle())?;
    let stats = catalog.handle().stats()?;
    assert_eq!(stats.finalized_files, 250);
    assert_eq!(stats.protected_files, 5);
    let started = std::time::Instant::now();
    let job = begin(&catalog, "primary")?;
    assert_eq!(job.location.object.id, ids[5]);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "retirement admission took too long: {:?}",
        started.elapsed()
    );
    drop(manager);
    catalog.shutdown();
    Ok(())
}

#[test]
fn refused_allocation_chains_multiple_retirements_until_demand_fits() -> anyhow::Result<()> {
    let (_root, catalog, manager) = tests::fixture(64)?;
    let (_, first_path) = recording_with_bytes(&manager, &catalog, 1_000, true, 32)?;
    let (_, second_path) = recording_with_bytes(&manager, &catalog, 2_000, true, 32)?;
    let worker = worker::Worker::start(manager.clone())?;
    let object = Object {
        kind: Kind::Export,
        id: uuid::Uuid::new_v4().to_string(),
    };
    assert!(
        manager
            .reserve(VolumeRole::Export, "camera", &[], object.clone(), 48)
            .is_err()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if !first_path.exists() && !second_path.exists() && usage(&catalog)? == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!first_path.exists());
    assert!(!second_path.exists());
    assert_eq!(usage(&catalog)?, 0);
    let reservation = manager.reserve(VolumeRole::Export, "camera", &[], object, 48)?;
    assert!(reservation.is_some());
    worker.shutdown()?;
    drop(reservation);
    drop(manager);
    catalog.shutdown();
    Ok(())
}

fn seed_proactive_thumbnail(
    manager: &Manager,
    catalog: &RecordingCatalog,
) -> anyhow::Result<Object> {
    use crate::storage::{
        catalog::locations::images,
        metadata::{EventAttachment, EventSource, TimelineEvent},
    };
    let object_id = uuid::Uuid::new_v4().to_string();
    let object = Object {
        kind: Kind::Thumbnail,
        id: object_id.clone(),
    };
    let jpeg = b"fake-jpeg-bytes";
    let mut writer = manager
        .reserve(
            VolumeRole::Thumbnail,
            "camera",
            &[],
            object.clone(),
            jpeg.len() as u64,
        )?
        .unwrap()
        .open()?;
    writer.write_all(jpeg)?;
    let evidence = writer.seal_image()?;
    let event = TimelineEvent {
        id: "proactive-thumb-event".to_owned(),
        revision: 1,
        camera_id: "camera".to_owned(),
        stream: Some("sub".to_owned()),
        source: EventSource::KeepPeek,
        kind: "person".to_owned(),
        start_time_ms: 1_000,
        end_time_ms: None,
        confidence: None,
        bbox: None,
        bbox_attachment_id: Some("snapshot".to_owned()),
        zone: None,
        text: None,
        payload: None,
        attachments: vec![EventAttachment {
            id: "snapshot".to_owned(),
            attachment_type: "snapshot".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: Some(jpeg.len() as u64),
            ordinal: 0,
            timestamp_ms: Some(1_000),
            text: None,
        }],
        canonical_attachment_id: Some("snapshot".to_owned()),
        icon_key: "person".to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: Some(format!("{object_id}.jpg")),
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    catalog
        .handle()
        .volume_location(Request::CommitImages(Box::new(images::Commit {
            event,
            publication: None,
            images: vec![images::Image {
                attachment_id: "snapshot".into(),
                object_id,
                evidence,
            }],
        })))?;
    Ok(object)
}

// Reserve a 64 MiB margin inside a 128 MiB warning band.
const PROACTIVE_TEST_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;
// Simulate 192 MiB of free space so tests start at the midpoint between the 128 MiB floor and 256 MiB warning threshold.
const PROACTIVE_TEST_AVAILABLE_BYTES: u64 = 192 * 1024 * 1024;

fn shared_proactive_fixture() -> anyhow::Result<(PathBuf, RecordingCatalog, Manager)> {
    use crate::storage::volumes::{PlacementRule, PlacementStrategy};
    let base = std::env::temp_dir();
    #[cfg(unix)]
    let base = std::fs::canonicalize(base)?;
    let path = base.join(format!("keeppeek-proactive-thumb-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&path)?;
    let media_root = path.join("media");
    let images_root = path.join("images");
    tests::create_root(&media_root)?;
    tests::create_root(&images_root)?;
    let floor = PROACTIVE_TEST_AVAILABLE_BYTES - PROACTIVE_TEST_HEADROOM_BYTES;
    let warning = floor + PROACTIVE_TEST_HEADROOM_BYTES * 2;
    let make_volume = |id: &str, root: PathBuf, roles: Vec<VolumeRole>| Volume {
        id: VolumeId::parse(id).unwrap(),
        root,
        roles,
        state: VolumeState::Enabled,
        priority: 0,
        capacity_bytes: Some(1_000_000_000_000),
        minimum_free_bytes: floor,
        warning_free_bytes: warning,
        critical_free_bytes: floor,
        sources: vec![],
        groups: vec![],
    };
    let catalog = RecordingCatalog::open(&path.join("catalog.db"))?;
    let configuration = VolumeConfiguration {
        volumes: vec![
            make_volume(
                "media",
                media_root,
                vec![VolumeRole::Active, VolumeRole::Archive],
            ),
            make_volume("images", images_root, vec![VolumeRole::Thumbnail]),
        ],
        placement: vec![
            PlacementRule {
                role: VolumeRole::Active,
                source: None,
                group: None,
                candidates: vec![VolumeId::parse("media").unwrap()],
                strategy: PlacementStrategy::Priority,
                allow_fallback: false,
            },
            PlacementRule {
                role: VolumeRole::Thumbnail,
                source: None,
                group: None,
                candidates: vec![VolumeId::parse("images").unwrap()],
                strategy: PlacementStrategy::Priority,
                allow_fallback: false,
            },
        ],
    };
    let manager = Manager::new(configuration, catalog.handle())?;
    manager.set_simulated_available_bytes(Some(PROACTIVE_TEST_AVAILABLE_BYTES));
    Ok((path, catalog, manager))
}

#[test]
fn proactive_runway_skips_thumbnail_volume_and_image_pressure_above_floor() -> anyhow::Result<()> {
    let (path, catalog, manager) = shared_proactive_fixture()?;
    let thumb = seed_proactive_thumbnail(&manager, &catalog)?;
    let (held, _) = recording(&manager, &catalog, 1000, true)?;
    catalog.handle().set_recording_protected(&held.id, true)?;
    let (eligible, _) = recording(&manager, &catalog, 2000, true)?;
    let ops = manager.collect_priority_retirements();
    assert_eq!(ops.len(), 1);
    assert!(manager.take_priority_operations().is_empty());
    assert!(manager.finish_recording_retirement(&ops[0])?);
    assert_eq!(
        catalog
            .handle()
            .volume_location(Request::Lookup(eligible))?,
        Reply::Location(None)
    );
    assert!(matches!(
        catalog
            .handle()
            .volume_location(Request::Lookup(thumb.clone()))?,
        Reply::Location(Some(_))
    ));
    assert!(
        manager
            .queue_recording_retention(&VolumeId::parse("media")?, 0)?
            .is_none()
    );
    assert!(
        manager
            .queue_recording_retention(&VolumeId::parse("images")?, 0)?
            .is_none()
    );
    assert!(matches!(
        catalog.handle().volume_location(Request::Lookup(thumb))?,
        Reply::Location(Some(_))
    ));
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

#[test]
fn proactive_runway_stops_once_free_space_reaches_warning_threshold() -> anyhow::Result<()> {
    let (path, catalog, manager) = shared_proactive_fixture()?;
    let thumb = seed_proactive_thumbnail(&manager, &catalog)?;
    let (_eligible, _) = recording(&manager, &catalog, 2000, true)?;
    let floor = PROACTIVE_TEST_AVAILABLE_BYTES - PROACTIVE_TEST_HEADROOM_BYTES;
    let warning = floor + PROACTIVE_TEST_HEADROOM_BYTES * 2;
    manager.set_simulated_available_bytes(Some(warning));
    assert!(manager.collect_priority_retirements().is_empty());

    manager.set_simulated_available_bytes(Some(PROACTIVE_TEST_AVAILABLE_BYTES));
    assert_eq!(manager.collect_priority_retirements().len(), 1);
    assert!(matches!(
        catalog.handle().volume_location(Request::Lookup(thumb))?,
        Reply::Location(Some(_))
    ));
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

#[test]
fn oversize_request_does_not_clear_existing_pressure_demand() -> anyhow::Result<()> {
    let (root, catalog, manager) = tests::fixture(64)?;
    let (_, first_path) = recording_with_bytes(&manager, &catalog, 1_000, true, 32)?;
    let (_, second_path) = recording_with_bytes(&manager, &catalog, 2_000, true, 32)?;
    let primary = VolumeId::parse("primary")?;
    let worker = worker::Worker::start(manager.clone())?;
    assert!(
        manager
            .reserve(
                VolumeRole::Export,
                "camera",
                &[],
                Object {
                    kind: Kind::Export,
                    id: uuid::Uuid::new_v4().to_string(),
                },
                48,
            )
            .is_err()
    );
    assert!(manager.queue_recording_retention(&primary, 128)?.is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while std::time::Instant::now() < deadline {
        if !first_path.exists() && !second_path.exists() && usage(&catalog)? == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!first_path.exists());
    assert!(!second_path.exists());
    assert_eq!(usage(&catalog)?, 0);
    worker.shutdown()?;
    drop(manager);
    catalog.shutdown();
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

#[test]
fn proactive_runway_honors_multi_gigabyte_warning_band_above_critical_floor() -> anyhow::Result<()>
{
    let (path, catalog, manager) = shared_proactive_fixture()?;
    let gib = 1024_u64 * 1024 * 1024;
    let critical = 10 * gib;
    let warning = 20 * gib;
    let mut volumes = manager.inner.configuration.clone();
    volumes.volumes[0].minimum_free_bytes = 2 * gib;
    volumes.volumes[0].critical_free_bytes = critical;
    volumes.volumes[0].warning_free_bytes = warning;
    let gib_manager = Manager::new(volumes, catalog.handle())?;
    let (eligible, _) = recording(&gib_manager, &catalog, 2000, true)?;

    // 11.2 GB free sits above a 256 MiB runway above critical (10.25 GiB) but below 20 GiB warning.
    gib_manager.set_simulated_available_bytes(Some(11_200_000_000));
    let ops = gib_manager.collect_priority_retirements();
    assert_eq!(ops.len(), 1);
    assert!(gib_manager.finish_recording_retirement(&ops[0])?);
    assert_eq!(
        catalog
            .handle()
            .volume_location(Request::Lookup(eligible))?,
        Reply::Location(None)
    );

    gib_manager.set_simulated_available_bytes(Some(warning));
    assert!(gib_manager.collect_priority_retirements().is_empty());

    drop(gib_manager);
    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

#[test]
fn named_volume_disk_pressure_marks_blocked_by_retention_when_policies_hold_all_recordings()
-> anyhow::Result<()> {
    use crate::storage::retention::{Policy, Predicate, Rule};
    use crate::storage::safety::StorageSafetyHealthRegistry;

    let (root, catalog, manager) = shared_proactive_fixture()?;
    let safety = StorageSafetyHealthRegistry::default();
    manager.attach_safety_health(safety.clone());
    let (held, _) = recording(&manager, &catalog, 1000, true)?;
    let policy = Policy::new(vec![Rule::new(
        "continuous",
        i64::MAX as u64 - 1100,
        Predicate::Continuous,
    )?])?;
    catalog.handle().commit_retention(&held.id, 1, &policy)?;

    manager.set_simulated_available_bytes(Some(PROACTIVE_TEST_AVAILABLE_BYTES));
    assert!(manager.collect_priority_retirements().is_empty());

    let snap = safety.snapshot();
    assert!(snap.blocked_by_retention);
    assert_eq!(snap.retention_held_files, 1);

    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn thumbnail_capacity_pressure_reclaims_with_hysteresis_and_clears() -> anyhow::Result<()> {
    use super::recording_retention::{THUMBNAIL_HYSTERESIS_MAX_BYTES, thumbnail_hysteresis_bytes};

    let (path, catalog, manager) = shared_proactive_fixture()?;
    let images = VolumeId::parse("images")?;
    let cap: u64 = 1_000;
    let hysteresis = thumbnail_hysteresis_bytes(cap);
    assert_eq!(hysteresis, 100);
    assert_eq!(
        thumbnail_hysteresis_bytes(2 * 1024 * 1024 * 1024),
        THUMBNAIL_HYSTERESIS_MAX_BYTES
    );

    let _thumb = seed_proactive_thumbnail(&manager, &catalog)?;
    assert!(!manager.thumbnail_hysteresis_active(&images));
    // Over cap activates hysteresis.
    manager.inspect_volume_retention_with_simulated_capacity_for_test(&images, cap, true);
    assert!(manager.thumbnail_hysteresis_active(&images));
    // Below the hysteresis floor clears the flag cleanly.
    let _ = manager.queue_recording_retention(&images, 0)?;
    assert!(!manager.thumbnail_hysteresis_active(&images));

    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

#[test]
fn pressure_inspection_backs_off_after_unconfirmed_timeout_and_resets_on_success()
-> anyhow::Result<()> {
    use super::recording_retention::PRESSURE_BACKOFF_BASE;
    use crate::storage::catalog::locations::UnconfirmedOutcome;
    use std::time::{Duration, Instant};

    let (path, catalog, manager) = shared_proactive_fixture()?;
    let media = VolumeId::parse("media")?;
    let t0 = Instant::now();
    {
        let _guard = manager
            .try_acquire_pressure_inspection(&media, t0)
            .expect("first inspection must acquire");
        assert!(
            manager
                .try_acquire_pressure_inspection(&media, t0)
                .is_none(),
            "concurrent inspection on same volume must be coalesced"
        );
    }
    manager.record_pressure_outcome(&media, &Err(UnconfirmedOutcome.into()), t0);
    assert!(
        manager
            .try_acquire_pressure_inspection(&media, t0 + Duration::from_secs(1))
            .is_none()
    );
    {
        let _guard = manager
            .try_acquire_pressure_inspection(&media, t0 + PRESSURE_BACKOFF_BASE)
            .expect("inspection must resume after backoff");
    }
    manager.record_pressure_outcome(&media, &Ok(None), t0 + PRESSURE_BACKOFF_BASE);
    assert!(
        manager
            .try_acquire_pressure_inspection(&media, t0 + PRESSURE_BACKOFF_BASE)
            .is_some()
    );

    drop(manager);
    catalog.shutdown();
    std::fs::remove_dir_all(&path)?;
    Ok(())
}
