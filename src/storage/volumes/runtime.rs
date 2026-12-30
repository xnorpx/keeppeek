//! Confined writers backed by durable, actor-serialized capacity reservations.

use super::{
    PlacementRequest, Volume, VolumeConfiguration, VolumeHealth, VolumeObservation, VolumeRole,
    VolumeState,
    root::{OwnedFile, Root},
};
use crate::storage::catalog::{
    RecordingCatalogHandle,
    locations::{
        Allocation, Binding, Growth, Kind, Materialization, Object, Publication, Reply, Request,
        Usage,
    },
};
use std::{
    cell::{Cell, RefCell},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const GROWTH_BYTES: u64 = 1_048_576;

mod archive;
mod cancellation;
#[cfg(test)]
mod export_move_tests;
#[cfg(test)]
mod export_tests;
mod exports;
mod image_recovery;
#[cfg(test)]
mod image_recovery_tests;
mod images;
pub mod management;
mod movement;
#[cfg(test)]
mod movement_tests;
mod recording_recovery;
#[cfg(test)]
mod recording_recovery_tests;
mod recording_retention;
#[cfg(test)]
mod recording_retention_tests;
mod retirement;
pub mod worker;

/// Shares admission serialization and pinned roots among local writers.
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SafetyRetentionTarget {
    pub(crate) reason: crate::storage::safety::StorageCleanupReason,
    pub(crate) recovery_free_bytes: u64,
    pub(crate) archive_target_bytes: Option<u64>,
}

#[derive(Default)]
struct PressureDemandState {
    next_generation: u64,
    volumes: std::collections::HashMap<super::VolumeId, (u64, u64)>,
}

#[derive(Default)]
struct PressureControlState {
    in_flight: std::collections::HashSet<super::VolumeId>,
    backoff: std::collections::HashMap<super::VolumeId, (u32, std::time::Instant)>,
    thumbnail_hysteresis_active: std::collections::HashSet<super::VolumeId>,
}

struct Inner {
    configuration: VolumeConfiguration,
    catalog: RecordingCatalogHandle,
    roots: Vec<OnceLock<Root>>,
    admission: Mutex<()>,
    rescan_requested: std::sync::atomic::AtomicBool,
    pressure_demand_bytes: Mutex<PressureDemandState>,
    pressure_control: Mutex<PressureControlState>,
    safety_retention_target: Mutex<Option<SafetyRetentionTarget>>,
    safety_health: OnceLock<crate::storage::safety::StorageSafetyHealthRegistry>,
    priority_operations: Mutex<std::collections::VecDeque<String>>,
}

/// Durable capacity ownership that has not yet created its file.
pub struct Reservation {
    inner: Arc<Inner>,
    index: usize,
    operation: String,
    key: String,
    path: PathBuf,
    bytes: u64,
    _writer_lease: Option<crate::storage::catalog::readers::MoveLease>,
}

/// A fixed-volume writer that reserves capacity before extending its file.
pub struct ReservedFile {
    // Close the file before releasing the reservation's recovery fence.
    file: OwnedFile,
    reservation: Reservation,
    position: u64,
    materialized_len: u64,
    evidence: RefCell<Option<Publication>>,
    published: Cell<bool>,
    failed: Arc<AtomicBool>,
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Manager")
            .field("volumes", &self.inner.configuration.volumes.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reservation")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ReservedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReservedFile")
            .field("reservation", &self.reservation)
            .field("published", &self.published.get())
            .field("failed", &self.failed.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl Manager {
    pub(crate) fn deletion_archive(
        &self,
        claim: &crate::storage::catalog::maintenance::jobs::claims::Claim,
    ) -> anyhow::Result<crate::storage::long_term::inspection::Archive> {
        anyhow::ensure!(
            claim.volume_operation.is_some(),
            "named deletion ownership is missing"
        );
        let object = Object {
            kind: Kind::Recording,
            id: claim.recording_id.clone(),
        };
        let Reply::Location(Some(location)) = self
            .inner
            .catalog
            .volume_location(Request::Lookup(object))?
        else {
            anyhow::bail!("named deletion location is unavailable");
        };
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id.as_str() == location.volume)
            .ok_or_else(|| anyhow::anyhow!("named deletion volume is unavailable"))?;
        let root = self.inner.writable_root(index)?;
        let configured_root = &self.inner.configuration.volumes[index].root;
        anyhow::ensure!(
            configured_root.join(&location.relative_key) == claim.path
                && location.bytes == claim.file_bytes,
            "named deletion location changed"
        );
        let archive = crate::storage::long_term::inspection::Archive::open(configured_root)?;
        archive.require_root(root)?;
        Ok(archive)
    }
    pub(crate) fn open_owned(
        &self,
        location: &crate::storage::catalog::locations::Location,
    ) -> anyhow::Result<OwnedFile> {
        anyhow::ensure!(location.generation == 1, "owned volume generation changed");
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id.as_str() == location.volume)
            .ok_or_else(|| anyhow::anyhow!("owned volume is not configured"))?;
        self.inner.root(index)?.open_owned(
            &location.relative_key,
            &location.file_identity,
            location.bytes,
        )
    }

    /// Resolves an owned file through its recorded volume and validates its identity.
    ///
    /// # Errors
    /// Rejects removed configuration, unavailable roots, and replaced files.
    pub(crate) fn owned_path(
        &self,
        location: &super::super::catalog::locations::Location,
    ) -> anyhow::Result<PathBuf> {
        anyhow::ensure!(location.generation == 1, "owned volume generation changed");
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id.as_str() == location.volume)
            .ok_or_else(|| anyhow::anyhow!("owned volume is not configured"))?;
        let root = self.inner.root(index)?;
        let _file = root.open_owned(
            &location.relative_key,
            &location.file_identity,
            location.bytes,
        )?;
        Ok(self.inner.configuration.volumes[index]
            .root
            .join(&location.relative_key)
            .canonicalize()?)
    }

    /// Checks a batch of owned locations while validating each volume root directory once.
    pub(crate) fn has_owned_batch(
        &self,
        locations: &[Option<&super::super::catalog::locations::Location>],
    ) -> Vec<bool> {
        let mut results = vec![false; locations.len()];
        let mut by_volume: std::collections::BTreeMap<usize, Vec<(usize, &str, &str, u64)>> =
            std::collections::BTreeMap::new();
        for (index, location) in locations.iter().enumerate() {
            let Some(location) = location else {
                continue;
            };
            if location.generation != 1 {
                continue;
            }
            let Some(volume_index) = self
                .inner
                .configuration
                .volumes
                .iter()
                .position(|volume| volume.id.as_str() == location.volume)
            else {
                continue;
            };
            by_volume.entry(volume_index).or_default().push((
                index,
                location.relative_key.as_str(),
                location.file_identity.as_str(),
                location.bytes,
            ));
        }
        for (volume_index, group) in by_volume {
            let Ok(root) = self.inner.root(volume_index) else {
                continue;
            };
            let items: Vec<_> = group
                .iter()
                .map(|&(_, key, identity, bytes)| (key, identity, bytes))
                .collect();
            let valid = root.has_owned_batch(&items);
            for ((index, _, _, _), is_valid) in group.into_iter().zip(valid) {
                results[index] = is_valid;
            }
        }
        results
    }

    /// Copies an owned object to its resolved destination and publishes its stable identity.
    /// The old copy remains owned until a separate reader-aware retirement completes.
    ///
    /// # Errors
    /// Refuses stale ownership, unavailable destinations, cancellation, or failed verification.
    pub fn move_object(
        &self,
        job_id: &str,
        object: Object,
        request: &PlacementRequest<'_>,
        groups: &[&str],
        cancelled: impl Fn() -> bool,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(!cancelled(), "move cancelled");
        let Some((source, destination)) = self.reserve_move(job_id, object, request, groups)?
        else {
            return Ok(false);
        };
        self.copy_move(job_id, &source, destination, cancelled)?;
        Ok(true)
    }

    fn reserve_move(
        &self,
        job_id: &str,
        object: Object,
        request: &PlacementRequest<'_>,
        groups: &[&str],
    ) -> anyhow::Result<Option<(crate::storage::catalog::locations::Location, Reservation)>> {
        anyhow::ensure!(uuid::Uuid::parse_str(job_id).is_ok(), "invalid move job ID");
        anyhow::ensure!(groups.len() <= super::RULES_MAX, "too many source groups");
        let _guard = self
            .inner
            .admission
            .lock()
            .map_err(|_| anyhow::anyhow!("volume admission unavailable"))?;
        let Reply::Location(Some(source)) = self
            .inner
            .catalog
            .volume_location(Request::Lookup(object.clone()))?
        else {
            anyhow::bail!("move source is not owned");
        };
        let request = PlacementRequest {
            required_bytes: source.bytes,
            ..*request
        };
        let rule = self
            .inner
            .configuration
            .matching_rule(&request, groups)
            .ok_or_else(|| anyhow::anyhow!("no placement rule for the requested storage role"))?;
        let observations = self.inner.observations(&rule.candidates)?;
        let decision =
            self.inner
                .configuration
                .place_with_groups(&request, groups, &observations)?;
        let selected = decision
            .selected
            .ok_or_else(|| anyhow::anyhow!("move policy has no writable destination"))?;
        if selected.as_str() == source.volume {
            return Ok(None);
        }
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id == selected)
            .expect("configured destination");
        self.commit_move(index, source, object, job_id, request.role)
            .map(Some)
    }

    fn commit_move(
        &self,
        index: usize,
        source: crate::storage::catalog::locations::Location,
        object: Object,
        job_id: &str,
        role: VolumeRole,
    ) -> anyhow::Result<(crate::storage::catalog::locations::Location, Reservation)> {
        use crate::storage::catalog::locations::moves::Intent;
        let volume = &self.inner.configuration.volumes[index];
        let key = object_key(
            role,
            &Object {
                kind: object.kind,
                id: job_id.to_owned(),
            },
        )?;
        let destination = Allocation {
            operation: job_id.to_owned(),
            object: Object {
                kind: object.kind,
                id: job_id.to_owned(),
            },
            volume: volume.id.to_string(),
            generation: 1,
            relative_key: key.clone(),
            bytes: source.bytes,
            capacity: self
                .inner
                .root(index)?
                .capacity(self.inner.catalog.volume_ledger_revision()?)?,
        };
        let Reply::Move(job) = self
            .inner
            .catalog
            .volume_location(Request::BeginMove(Intent {
                id: job_id.to_owned(),
                object,
                expected_revision: source.revision,
                destination,
            }))?
        else {
            anyhow::bail!("invalid move admission reply");
        };
        anyhow::ensure!(
            job.phase == "reserved",
            "move requires recovery of its durable phase"
        );
        Ok((
            source.clone(),
            Reservation {
                inner: Arc::clone(&self.inner),
                index,
                operation: job_id.to_owned(),
                path: volume.root.join(&key),
                key,
                bytes: source.bytes,
                _writer_lease: None,
            },
        ))
    }

    /// Checks whether a published move's source has no remaining reader workers.
    /// This does not authorize deletion or substitute for pinned file validation.
    ///
    /// # Errors
    /// Rejects unavailable journals, changed authority, and unknown source roots.
    pub fn retirement_ready(&self, job_id: &str) -> anyhow::Result<bool> {
        let Reply::Move(job) = self
            .inner
            .catalog
            .volume_location(Request::Move(job_id.to_owned()))?
        else {
            anyhow::bail!("invalid move journal reply");
        };
        anyhow::ensure!(
            matches!(job.phase.as_str(), "published" | "retiring"),
            "move has no published destination"
        );
        let Reply::Location(Some(current)) = self
            .inner
            .catalog
            .volume_location(Request::Lookup(job.object.clone()))?
        else {
            anyhow::bail!("move destination is not authoritative");
        };
        anyhow::ensure!(
            current.revision > job.source.revision,
            "move source is still authoritative"
        );
        let volume = self
            .inner
            .configuration
            .volumes
            .iter()
            .find(|volume| volume.id.as_str() == job.source.volume)
            .ok_or_else(|| anyhow::anyhow!("move source volume is not configured"))?;
        let path = volume.root.join(&job.source.relative_key);
        Ok(!self
            .inner
            .catalog
            .reader_leases()
            .conflicts(&job.object.id, &path.to_string_lossy())?)
    }

    /// Opens and binds qualified roots, isolating any unavailable root from placement.
    ///
    /// # Errors
    /// Rejects invalid configuration. Individual root failures leave that root offline.
    pub fn new(
        configuration: VolumeConfiguration,
        catalog: RecordingCatalogHandle,
    ) -> anyhow::Result<Self> {
        configuration.validate()?;
        let roots = configuration
            .volumes
            .iter()
            .map(|volume| {
                let slot = OnceLock::new();
                if volume.state == VolumeState::Disabled {
                    return slot;
                }
                if let Ok(root) = bind_root(volume, &catalog) {
                    slot.set(root).expect("new root slot is empty");
                }
                slot
            })
            .collect();
        Ok(Self {
            inner: Arc::new(Inner {
                configuration,
                catalog,
                roots,
                admission: Mutex::new(()),
                rescan_requested: std::sync::atomic::AtomicBool::new(false),
                pressure_demand_bytes: Mutex::new(PressureDemandState::default()),
                pressure_control: Mutex::new(PressureControlState::default()),
                safety_retention_target: Mutex::new(None),
                safety_health: OnceLock::new(),
                priority_operations: Mutex::new(std::collections::VecDeque::new()),
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_simulated_available_bytes(&self, bytes: Option<u64>) {
        for slot in &self.inner.roots {
            if let Some(root) = slot.get() {
                root.set_simulated_available_bytes(bytes);
            }
        }
    }

    fn recover_roots(&self) -> anyhow::Result<()> {
        // ponytail: Retry at most 32 startup-offline roots in the existing journal scan.
        for (index, volume) in self.inner.configuration.volumes.iter().enumerate() {
            let slot = &self.inner.roots[index];
            if volume.state == VolumeState::Disabled || slot.get().is_some() {
                continue;
            }
            let root = match open_root(volume) {
                Ok(root) => root,
                Err(_) => continue,
            };
            let _guard = self
                .inner
                .admission
                .lock()
                .map_err(|_| anyhow::anyhow!("volume admission unavailable"))?;
            if slot.get().is_some() {
                continue;
            }
            match bind_opened_root(volume, &root, &self.inner.catalog) {
                Ok(()) => {
                    slot.set(root)
                        .expect("admission lock protects empty root slot");
                    tracing::info!(volume_id = %volume.id, "storage volume recovered");
                }
                Err(_) => tracing::warn!(volume_id = %volume.id, "storage volume recovery refused"),
            }
        }
        Ok(())
    }

    /// Reserves one configured destination. Returns `None` only when no rule matches.
    ///
    /// # Errors
    /// Rejects unavailable configured policies, invalid objects, or refused admission.
    pub fn reserve(
        &self,
        role: VolumeRole,
        source: &str,
        groups: &[&str],
        object: Object,
        required_bytes: u64,
    ) -> anyhow::Result<Option<Reservation>> {
        let request = PlacementRequest {
            role,
            source,
            group: "",
            required_bytes,
        };
        anyhow::ensure!(groups.len() <= super::RULES_MAX, "too many source groups");
        let rule = self
            .inner
            .configuration
            .matching_rule(&request, groups)
            .ok_or_else(|| anyhow::anyhow!("no placement rule for the requested storage role"))?;
        let key = object_key(role, &object)?;
        let _guard = self
            .inner
            .admission
            .lock()
            .map_err(|_| anyhow::anyhow!("volume admission unavailable"))?;
        let observations = self.inner.observations(&rule.candidates)?;
        let decision =
            self.inner
                .configuration
                .place_with_groups(&request, groups, &observations)?;
        let Some(selected) = decision.selected else {
            self.request_pressure_retention(&decision.rejected, required_bytes);
            anyhow::bail!("configured volume policy has no writable destination");
        };
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id == selected)
            .expect("placement selects configured volume");
        self.reserve_on_volume(index, object, key, &request, groups)
            .map(Some)
    }

    fn reserve_on_volume(
        &self,
        index: usize,
        object: Object,
        key: String,
        placement: &PlacementRequest<'_>,
        groups: &[&str],
    ) -> anyhow::Result<Reservation> {
        let volume = &self.inner.configuration.volumes[index];
        let root = self.inner.root(index)?;
        let operation = uuid::Uuid::new_v4().to_string();
        let writer_lease = matches!(object.kind, Kind::Thumbnail | Kind::Recording)
            .then(|| self.inner.catalog.claim_volume_move(&operation))
            .transpose()?;
        let archive = (placement.role == VolumeRole::Active)
            .then(|| self.archive_policy(placement.source, groups))
            .flatten()
            .map(
                |policy| crate::storage::catalog::locations::archives::Intent {
                    id: uuid::Uuid::new_v4().to_string(),
                    policy,
                },
            );
        let catalog = &self.inner.catalog;
        let reply = catalog.with_fresh_capacity(root, |capacity| {
            let allocation = Allocation {
                operation: operation.clone(),
                object: object.clone(),
                volume: volume.id.to_string(),
                generation: 1,
                relative_key: key.clone(),
                bytes: placement.required_bytes,
                capacity,
            };
            let request = match &archive {
                Some(intent) => Request::ReserveArchive(allocation, intent.clone()),
                None => Request::Reserve(allocation),
            };
            catalog.volume_location_idempotent_retried(request, None)
        })?;
        let Reply::Reserved { bytes, .. } = reply else {
            anyhow::bail!("invalid reservation reply");
        };
        Ok(Reservation {
            inner: Arc::clone(&self.inner),
            index,
            operation,
            path: volume.root.join(&key),
            key,
            bytes,
            _writer_lease: writer_lease,
        })
    }
}

fn bind_root(volume: &Volume, catalog: &RecordingCatalogHandle) -> anyhow::Result<Root> {
    let root = open_root(volume)?;
    bind_opened_root(volume, &root, catalog)?;
    Ok(root)
}

fn open_root(volume: &Volume) -> anyhow::Result<Root> {
    let root = Root::open(&volume.root)?;
    if volume.state == VolumeState::Enabled {
        root.sync()?;
    }
    Ok(root)
}

fn bind_opened_root(
    volume: &Volume,
    root: &Root,
    catalog: &RecordingCatalogHandle,
) -> anyhow::Result<()> {
    catalog.volume_location(Request::Bind(Binding {
        id: volume.id.to_string(),
        generation: 1,
        root: volume.root.clone(),
        filesystem: root.identity().filesystem.clone(),
        root_identity: root.identity().directory.clone(),
        writable: matches!(volume.state, VolumeState::Enabled | VolumeState::Draining),
        draining: volume.state == VolumeState::Draining,
        limit_bytes: volume.capacity_bytes,
        minimum_free_bytes: volume.minimum_free_bytes.max(volume.critical_free_bytes),
    }))?;
    Ok(())
}

fn object_key(role: VolumeRole, object: &Object) -> anyhow::Result<String> {
    let extension = match (role, object.kind) {
        (VolumeRole::Active | VolumeRole::Archive, Kind::Recording)
        | (VolumeRole::Export, Kind::Export) => "mp4",
        (VolumeRole::Thumbnail, Kind::Thumbnail) => "jpg",
        _ => anyhow::bail!("object kind does not match volume role"),
    };
    anyhow::ensure!(
        matches!(object.id.len(), 32 | 36) && uuid::Uuid::parse_str(&object.id).is_ok(),
        "object ID must be a UUID"
    );
    Ok(format!("{}.{extension}", object.id))
}

impl Inner {
    fn writable_root(&self, index: usize) -> anyhow::Result<&Root> {
        anyhow::ensure!(
            matches!(
                self.configuration.volumes[index].state,
                VolumeState::Enabled | VolumeState::Draining
            ),
            "volume does not permit changes to existing objects"
        );
        self.root(index)
    }

    fn root(&self, index: usize) -> anyhow::Result<&Root> {
        self.roots[index]
            .get()
            .ok_or_else(|| anyhow::anyhow!("configured volume is offline"))
    }

    fn observations(
        &self,
        candidates: &[super::VolumeId],
    ) -> anyhow::Result<Vec<VolumeObservation>> {
        let Reply::Usage(usage) = self
            .catalog
            .volume_location_read_only_retried(Request::Usage, None)?
        else {
            anyhow::bail!("invalid volume usage reply");
        };
        let Reply::Revision(revision) = self
            .catalog
            .volume_location_read_only_retried(Request::Revision, None)?
        else {
            anyhow::bail!("invalid volume ledger revision reply");
        };
        self.configuration
            .volumes
            .iter()
            .enumerate()
            .filter(|(_, volume)| candidates.contains(&volume.id))
            .map(|(index, volume)| {
                let sample = self.root(index).and_then(|root| root.capacity(revision));
                let owned_bytes = usage
                    .iter()
                    .find(|item| item.volume == volume.id.as_str())
                    .map_or(0, |item| item.allocated_bytes);
                let (health, available_bytes) = match sample {
                    Ok(sample) => (
                        VolumeHealth::Online,
                        sample
                            .available_bytes
                            .saturating_sub(reserved_on_filesystem(&usage, &sample.filesystem)?),
                    ),
                    Err(_) => (VolumeHealth::Offline, 0),
                };
                // Total capacity is unavailable. This probe reports only caller-available bytes.
                Ok(VolumeObservation {
                    id: volume.id.clone(),
                    health,
                    draining: usage
                        .iter()
                        .find(|item| item.volume == volume.id.as_str())
                        .is_some_and(|item| item.configured_draining || item.operator_draining),
                    total_bytes: u64::MAX,
                    available_bytes,
                    owned_bytes,
                })
            })
            .collect()
    }
}

fn reserved_on_filesystem(usage: &[Usage], filesystem: &str) -> anyhow::Result<u64> {
    usage
        .iter()
        .filter(|item| item.filesystem == filesystem)
        .try_fold(0_u64, |total, item| {
            total
                .checked_add(item.reserved_bytes)
                .ok_or_else(|| anyhow::anyhow!("filesystem reservation overflow"))
        })
}

impl Reservation {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates the exclusively owned file after its reservation commits.
    ///
    /// # Errors
    /// Rejects changed roots or conflicting leaves. Ownership stays reserved on failure.
    pub fn open(self) -> anyhow::Result<ReservedFile> {
        let file = self
            .inner
            .writable_root(self.index)?
            .create_file(&self.key)?;
        let writer = ReservedFile::new(file, self);
        if let Err(error) = writer.checkpoint() {
            let ReservedFile {
                reservation, file, ..
            } = writer;
            drop(file);
            // Remove the new 0-byte leaf while the writer MoveLease stays alive so failed
            // Materialize checkpoints never leave empty leaves for recovery.
            if let Ok(root) = reservation.inner.writable_root(reservation.index)
                && let Err(cleanup) = root.reclaim_empty_or_confirm_absent(&reservation.key)
            {
                tracing::warn!(
                    key = %reservation.key,
                    %cleanup,
                    "failed to reclaim uncheckpointed empty recording leaf"
                );
            }
            drop(reservation);
            return Err(error);
        }
        Ok(writer)
    }
}

impl ReservedFile {
    pub(super) fn new(file: OwnedFile, reservation: Reservation) -> Self {
        Self {
            file,
            reservation,
            position: 0,
            materialized_len: 0,
            evidence: RefCell::new(None),
            published: Cell::new(false),
            failed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn failed_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.failed)
    }

    pub(crate) fn seal_image(&mut self) -> anyhow::Result<Publication> {
        let evidence = self.evidence()?;
        self.published.set(true);
        Ok(evidence)
    }

    pub(crate) fn validate_sealed_image(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.published.get() && self.evidence.borrow().is_some(),
            "image is not sealed"
        );
        self.file.revalidate()
    }

    /// Synchronizes the pinned file and captures evidence for publication.
    ///
    /// # Errors
    /// Rejects changed files, unavailable roots, or failed synchronization.
    pub fn evidence(&mut self) -> anyhow::Result<Publication> {
        self.evidence_with_progress(|_| Ok(()))
    }

    pub(crate) fn evidence_with_progress(
        &mut self,
        progress: impl FnMut(u64) -> anyhow::Result<()>,
    ) -> anyhow::Result<Publication> {
        anyhow::ensure!(
            !self.failed.load(Ordering::Acquire),
            "failed writer cannot publish"
        );
        let (bytes, file_identity, digest) = self.file.evidence_with_progress(progress)?;
        let publication = Publication {
            operation: self.reservation.operation.clone(),
            bytes,
            file_identity,
            digest,
        };
        *self.evidence.borrow_mut() = Some(publication.clone());
        Ok(publication)
    }

    /// Publishes captured evidence after the recording owner finalizes its catalog row.
    ///
    /// # Errors
    /// Rejects stale evidence, changed names, or a refused catalog transition.
    pub fn publish(&self, publication: Publication) -> anyhow::Result<()> {
        self.commit_publication(publication, false)
    }

    /// Finalizes recording metadata and publishes its location in one transaction.
    ///
    /// # Errors
    /// Rejects stale evidence, changed names, or a refused catalog transition.
    pub fn finalize(&self, publication: Publication) -> anyhow::Result<()> {
        self.commit_publication(publication, true)
    }

    fn commit_publication(&self, publication: Publication, finalize: bool) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.failed.load(Ordering::Acquire),
            "failed writer cannot publish"
        );
        self.file.revalidate()?;
        anyhow::ensure!(
            self.evidence.borrow().as_ref() == Some(&publication),
            "publication does not match captured evidence"
        );
        let reply = self
            .reservation
            .inner
            .catalog
            .volume_location_idempotent_retried(
                if finalize {
                    Request::Finalize(publication)
                } else {
                    Request::Publish(publication)
                },
                None,
            )?;
        anyhow::ensure!(
            matches!(reply, Reply::Location(Some(_))),
            "publication returned no location"
        );
        self.published.set(true);
        Ok(())
    }

    fn grow(&mut self, needed: u64) -> anyhow::Result<()> {
        if needed <= self.reservation.bytes {
            return Ok(());
        }
        anyhow::ensure!(
            needed - self.reservation.bytes <= GROWTH_BYTES,
            "write exceeds bounded growth increment"
        );
        self.checkpoint()?;
        let inner = &self.reservation.inner;
        let _guard = inner
            .admission
            .lock()
            .map_err(|_| anyhow::anyhow!("volume admission unavailable"))?;
        let volume = &inner.configuration.volumes[self.reservation.index];
        let cap = volume
            .capacity_bytes
            .unwrap_or(i64::MAX as u64)
            .min(i64::MAX as u64);
        anyhow::ensure!(needed <= cap, "write exceeds volume capacity");
        let rounded = needed
            .div_ceil(GROWTH_BYTES)
            .checked_mul(GROWTH_BYTES)
            .unwrap_or(cap)
            .min(cap)
            .min(self.reservation.bytes.saturating_add(GROWTH_BYTES));
        let first = self.request_growth(rounded);
        let bytes = match first {
            Ok(bytes) => bytes,
            Err(_) => match self.request_growth(needed) {
                Ok(bytes) => bytes,
                Err(error) => {
                    let manager = Manager {
                        inner: Arc::clone(inner),
                    };
                    if let Err(cause) = manager.queue_recording_retention(
                        &volume.id,
                        needed.saturating_sub(self.reservation.bytes),
                    ) {
                        tracing::warn!(volume = %volume.id, %cause, "volume growth retention deferred");
                    }
                    return Err(error);
                }
            },
        };
        self.reservation.bytes = bytes;
        Ok(())
    }

    fn request_growth(&self, bytes: u64) -> anyhow::Result<u64> {
        let reservation = &self.reservation;
        let root = reservation.inner.root(reservation.index)?;
        let catalog = &reservation.inner.catalog;
        let reply = catalog.with_fresh_capacity(root, |capacity| {
            catalog.volume_location_idempotent_retried(
                Request::Grow(Growth {
                    operation: reservation.operation.clone(),
                    bytes,
                    capacity,
                }),
                None,
            )
        })?;
        let Reply::Reserved { bytes, .. } = reply else {
            anyhow::bail!("invalid growth reply");
        };
        Ok(bytes)
    }

    fn checkpoint(&self) -> anyhow::Result<()> {
        let result = (|| {
            let (bytes, file_identity) = self.file.checkpoint()?;
            self.reservation
                .inner
                .catalog
                .volume_location_idempotent_retried(
                    Request::Materialize(Materialization {
                        operation: self.reservation.operation.clone(),
                        bytes,
                        file_identity,
                    }),
                    None,
                )?;
            Ok(())
        })();
        if result.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        result
    }
}

impl Write for ReservedFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.published.get() || self.failed.load(Ordering::Acquire) {
            return Err(io::Error::other("sealed or failed files cannot be changed"));
        }
        let result: io::Result<usize> = (|| {
            self.reservation
                .inner
                .writable_root(self.reservation.index)
                .map_err(io::Error::other)?;
            // ponytail: Pinned-handle writes revalidate at open, growth/checkpoint, and publication boundaries instead of every write chunk.
            if buffer.is_empty() {
                return Ok(0);
            }
            let amount = buffer.len().min(GROWTH_BYTES as usize);
            let needed = self
                .position
                .checked_add(amount as u64)
                .ok_or_else(|| io::Error::other("file position overflow"))?;
            self.grow(needed).map_err(io::Error::other)?;
            *self.evidence.borrow_mut() = None;
            let written = self.file.file_mut().write(&buffer[..amount])?;
            self.position += written as u64;
            self.materialized_len = self.materialized_len.max(self.position);
            Ok(written)
        })();
        // A buffered owner's drop must not replay a failed write into this file.
        // Interrupted wrote zero bytes and leaves the file position valid for retry.
        if let Err(ref error) = result
            && error.kind() != io::ErrorKind::Interrupted
        {
            self.failed.store(true, Ordering::Release);
        }
        result
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        if self.published.get() || self.failed.load(Ordering::Acquire) {
            return Err(io::Error::other("sealed or failed files cannot be changed"));
        }
        let result: io::Result<usize> = (|| {
            self.reservation
                .inner
                .writable_root(self.reservation.index)
                .map_err(io::Error::other)?;
            let mut total = 0usize;
            let mut bounded_count = 0usize;
            for slice in bufs {
                if slice.len() > (GROWTH_BYTES as usize) - total {
                    break;
                }
                total += slice.len();
                bounded_count += 1;
            }
            if total == 0 {
                // First non-empty slice alone exceeds GROWTH_BYTES (or all slices are empty).
                let Some(first) = bufs.iter().find(|s| !s.is_empty()) else {
                    return Ok(0);
                };
                let amount = first.len().min(GROWTH_BYTES as usize);
                let needed = self
                    .position
                    .checked_add(amount as u64)
                    .ok_or_else(|| io::Error::other("file position overflow"))?;
                self.grow(needed).map_err(io::Error::other)?;
                *self.evidence.borrow_mut() = None;
                let written = self.file.file_mut().write(&first[..amount])?;
                self.position += written as u64;
                self.materialized_len = self.materialized_len.max(self.position);
                return Ok(written);
            }
            let needed = self
                .position
                .checked_add(total as u64)
                .ok_or_else(|| io::Error::other("file position overflow"))?;
            self.grow(needed).map_err(io::Error::other)?;
            *self.evidence.borrow_mut() = None;
            let written = self
                .file
                .file_mut()
                .write_vectored(&bufs[..bounded_count])?;
            self.position += written as u64;
            self.materialized_len = self.materialized_len.max(self.position);
            Ok(written)
        })();
        if let Err(ref error) = result
            && error.kind() != io::ErrorKind::Interrupted
        {
            self.failed.store(true, Ordering::Release);
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.file_mut().flush()
    }
}

impl Seek for ReservedFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let destination = match position {
            SeekFrom::Start(value) => Some(value),
            SeekFrom::End(delta) => self.materialized_len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .filter(|value| *value <= self.materialized_len)
        .ok_or_else(|| io::Error::other("seek exceeds materialized file"))?;
        if destination != self.position {
            self.file.file_mut().seek(SeekFrom::Start(destination))?;
            self.position = destination;
        }
        Ok(self.position)
    }
}

#[cfg(test)]
pub(crate) mod tests;
