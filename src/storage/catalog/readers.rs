//! Reader leases bind a catalog resolution to the lifetime of its file reader.

use super::{CatalogMediaFragment, CatalogMediaObjectLocation, Command, RecordingCatalogHandle};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
};

const MAX_LOCATIONS: usize = 4096;
const MAX_MOVE_WORKERS: usize = 4096;
type Key = (String, String);

/// Typed error when a volume move or active writer already leases `job_id`.
#[derive(Debug)]
pub struct MoveWorkerActive;

impl std::fmt::Display for MoveWorkerActive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("volume move worker is already active")
    }
}

impl std::error::Error for MoveWorkerActive {}

#[derive(Default)]
pub struct Registry {
    active: Mutex<BTreeMap<Key, usize>>,
    active_count: AtomicUsize,
    moves: Mutex<BTreeMap<String, Weak<()>>>,
    authority: Weak<super::authority::Lease>,
}

impl Registry {
    pub(super) fn new(authority: &Arc<super::authority::Lease>) -> Self {
        Self {
            active: Mutex::new(BTreeMap::new()),
            active_count: AtomicUsize::new(0),
            moves: Mutex::new(BTreeMap::new()),
            authority: Arc::downgrade(authority),
        }
    }

    fn is_idle(&self) -> bool {
        self.active_count.load(Ordering::Acquire) == 0 && !self.active.is_poisoned()
    }

    fn lock_moves(&self) -> anyhow::Result<std::sync::MutexGuard<'_, BTreeMap<String, Weak<()>>>> {
        let mut moves = self
            .moves
            .lock()
            .map_err(|_| anyhow::anyhow!("volume move registry is poisoned"))?;
        // ponytail: Reap at most 4096 expired workers on access; no cleanup thread.
        moves.retain(|_, worker| worker.strong_count() != 0);
        Ok(moves)
    }

    pub(crate) fn is_move_active(&self, job_id: &str) -> anyhow::Result<bool> {
        Ok(self.lock_moves()?.contains_key(job_id))
    }

    fn claim_move(&self, job_id: &str) -> anyhow::Result<MoveLease> {
        anyhow::ensure!(
            !job_id.is_empty() && job_id.len() <= 256 && !job_id.chars().any(char::is_control),
            "invalid volume move identity"
        );
        let authority = self
            .authority
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("catalog authority is unavailable"))?;
        let mut moves = self.lock_moves()?;
        if moves.contains_key(job_id) {
            return Err(MoveWorkerActive.into());
        }
        anyhow::ensure!(
            moves.len() < MAX_MOVE_WORKERS,
            "volume move worker limit exceeded"
        );
        let token = Arc::new(());
        moves.insert(job_id.to_owned(), Arc::downgrade(&token));
        Ok(MoveLease {
            _token: token,
            _authority: authority,
        })
    }

    /// Fail closed when a reader holds this object or its destination path.
    pub(crate) fn conflicts(&self, recording_id: &str, path: &str) -> anyhow::Result<bool> {
        if self.is_idle() {
            return Ok(false);
        }
        let active = self
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("recording reader registry is poisoned"))?;
        // ponytail: scan at most 4096 entries; add indexes only if admission becomes hot.
        Ok(active.keys().any(|(id, location)| {
            id == recording_id
                || location
                    .replace('\\', "/")
                    .eq_ignore_ascii_case(&path.replace('\\', "/"))
        }))
    }

    fn acquire(self: &Arc<Self>, keys: BTreeSet<Key>) -> anyhow::Result<LeaseSet> {
        anyhow::ensure!(
            keys.len() <= MAX_LOCATIONS,
            "recording reader location limit exceeded"
        );
        let mut active = self
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("recording reader registry is poisoned"))?;
        let additional = keys.iter().filter(|key| !active.contains_key(*key)).count();
        anyhow::ensure!(
            active.len() + additional <= MAX_LOCATIONS,
            "recording reader location limit exceeded"
        );
        anyhow::ensure!(
            keys.iter()
                .all(|key| active.get(key).is_none_or(|count| *count < usize::MAX)),
            "recording reader count overflow"
        );
        // Publish non-zero count before inserting so is_idle() never skips checks during mutation or unwind.
        self.active_count
            .store(active.len() + additional, Ordering::Release);
        for key in &keys {
            *active.entry(key.clone()).or_default() += 1;
        }
        Ok(LeaseSet {
            _authority: if keys.is_empty() {
                None
            } else {
                self.authority.upgrade()
            },
            registry: Arc::clone(self),
            keys,
        })
    }
}

/// Keep this guard in the actual move worker through file and catalog publication.
#[must_use]
pub struct MoveLease {
    _token: Arc<()>,
    _authority: Arc<super::authority::Lease>,
}

/// Keep this guard in the worker until all source file handles have closed.
#[must_use]
pub struct LeaseSet {
    _authority: Option<Arc<super::authority::Lease>>,
    registry: Arc<Registry>,
    keys: BTreeSet<Key>,
}

impl Drop for LeaseSet {
    fn drop(&mut self) {
        let Ok(mut active) = self.registry.active.lock() else {
            // A poisoned registry retains its entries and rejects future mutations.
            return;
        };
        for key in &self.keys {
            if let Some(count) = active.get_mut(key) {
                *count -= 1;
                if *count == 0 {
                    active.remove(key);
                }
            }
        }
        self.registry
            .active_count
            .store(active.len(), Ordering::Release);
    }
}

pub(super) enum Request {
    FrameWindow {
        stream: String,
        start: i64,
        anchor: i64,
        end: i64,
    },
    FrameCatalogRevision,
    Fragments {
        stream: String,
        start: i64,
        end: i64,
        maximum: Option<u32>,
    },
    Object {
        source: String,
        stream: String,
        legacy: Option<String>,
        id: String,
        sequence: u64,
    },
    ScrubKeyframe {
        source: String,
        stream: String,
        recording_stream: String,
        time_ms: i64,
    },
    Snapshots(BTreeSet<Key>),
    Export(String),
    ArchiveExport {
        job_id: String,
        artifact_id: String,
        expected: super::archive_playback::ArchiveRead,
    },
    Image {
        event: String,
        attachment: String,
        revision: u64,
    },
}

pub(super) enum Reply {
    FrameWindow(u64, Vec<CatalogMediaFragment>, LeaseSet),
    FrameCatalogRevision(u64),
    Fragments(Vec<CatalogMediaFragment>, LeaseSet),
    Object(Option<(CatalogMediaObjectLocation, LeaseSet)>),
    ScrubKeyframe(Option<(super::CatalogScrubKeyframe, LeaseSet)>),
    Snapshots(LeaseSet),
    Image(Option<(super::locations::Location, LeaseSet)>),
    Export(Option<(super::locations::Location, LeaseSet)>),
    ArchiveExport(super::archive_playback::ArchiveRead, LeaseSet),
}

impl RecordingCatalogHandle {
    /// Resolves an export and prevents its retirement until the returned lease closes.
    ///
    /// # Errors
    /// Rejects retiring exports and unavailable catalog authority.
    pub fn leased_export(
        &self,
        id: &str,
    ) -> anyhow::Result<Option<(super::locations::Location, LeaseSet)>> {
        match self.read_lease(Request::Export(id.into()))? {
            Reply::Export(export) => Ok(export),
            _ => anyhow::bail!("unexpected export reader reply"),
        }
    }

    pub(crate) fn leased_archive_export(
        &self,
        job: &super::archive::Job,
    ) -> anyhow::Result<(super::archive_playback::ArchiveRead, LeaseSet)> {
        let expected = super::archive_playback::ArchiveRead::from_ready_export(job)?;
        match self.read_lease(Request::ArchiveExport {
            job_id: job.id.clone(),
            artifact_id: job.recording_id.clone(),
            expected,
        })? {
            Reply::ArchiveExport(archive, lease) => Ok((archive, lease)),
            _ => anyhow::bail!("unexpected archive export reader reply"),
        }
    }

    pub(crate) fn leased_event_image(
        &self,
        event: &super::TimelineEvent,
        attachment: &str,
    ) -> anyhow::Result<Option<(super::locations::Location, LeaseSet)>> {
        match self.read_lease(Request::Image {
            event: event.id.clone(),
            attachment: attachment.to_owned(),
            revision: event.revision,
        })? {
            Reply::Image(image) => Ok(image),
            _ => anyhow::bail!("unexpected event image reader reply"),
        }
    }

    pub(crate) fn claim_volume_move(&self, job_id: &str) -> anyhow::Result<MoveLease> {
        self.readers.claim_move(job_id)
    }

    pub(crate) const fn reader_leases(&self) -> &Arc<Registry> {
        &self.readers
    }

    pub(crate) fn leased_media_fragments_in_range(
        &self,
        stream: &str,
        start: i64,
        end: i64,
    ) -> anyhow::Result<(Vec<CatalogMediaFragment>, LeaseSet)> {
        anyhow::ensure!(start < end, "recording range must be nonempty");
        match self.read_lease(Request::Fragments {
            stream: stream.to_owned(),
            start,
            end,
            maximum: None,
        })? {
            Reply::Fragments(fragments, lease) => Ok((fragments, lease)),
            _ => anyhow::bail!("unexpected recording reader reply"),
        }
    }

    pub(crate) fn leased_media_fragments_in_range_bounded(
        &self,
        stream: &str,
        start: i64,
        end: i64,
        maximum: u32,
    ) -> anyhow::Result<(Vec<CatalogMediaFragment>, LeaseSet)> {
        anyhow::ensure!(start < end, "recording range must be nonempty");
        anyhow::ensure!(
            (1..=32).contains(&maximum),
            "invalid bounded fragment limit"
        );
        match self.read_lease(Request::Fragments {
            stream: stream.to_owned(),
            start,
            end,
            maximum: Some(maximum),
        })? {
            Reply::Fragments(fragments, lease) => Ok((fragments, lease)),
            _ => anyhow::bail!("unexpected bounded recording reader reply"),
        }
    }

    pub(crate) fn frame_step_window(
        &self,
        stream: &str,
        anchor_ms: i64,
        deadline: std::time::Instant,
    ) -> anyhow::Result<(u64, Vec<CatalogMediaFragment>, LeaseSet)> {
        use crate::storage::sample_index::MAX_SPAN_MS;
        let start = anchor_ms.saturating_sub(MAX_SPAN_MS);
        // The catalog range is half-open. Include the final millisecond after the anchor.
        let end = anchor_ms.saturating_add(MAX_SPAN_MS + 1);
        let request = Request::FrameWindow {
            stream: stream.to_owned(),
            start,
            anchor: anchor_ms,
            end,
        };
        match self.read_lease_until(request, deadline)? {
            Reply::FrameWindow(revision, fragments, lease) => Ok((revision, fragments, lease)),
            _ => anyhow::bail!("unexpected frame-window response"),
        }
    }

    pub(crate) fn frame_catalog_revision(
        &self,
        deadline: std::time::Instant,
    ) -> anyhow::Result<u64> {
        match self.read_lease_until(Request::FrameCatalogRevision, deadline)? {
            Reply::FrameCatalogRevision(revision) => Ok(revision),
            _ => anyhow::bail!("unexpected frame revision response"),
        }
    }

    pub(crate) fn leased_resolve_media_object(
        &self,
        source: &str,
        stream: &str,
        legacy: Option<&str>,
        id: &str,
        sequence: u64,
    ) -> anyhow::Result<Option<(CatalogMediaObjectLocation, LeaseSet)>> {
        match self.read_lease(Request::Object {
            source: source.to_owned(),
            stream: stream.to_owned(),
            legacy: legacy.map(str::to_owned),
            id: id.to_owned(),
            sequence,
        })? {
            Reply::Object(object) => Ok(object),
            _ => anyhow::bail!("unexpected recording reader reply"),
        }
    }

    pub(crate) fn leased_scrub_keyframe_at(
        &self,
        source: &str,
        stream: &str,
        recording_stream: &str,
        time_ms: i64,
    ) -> anyhow::Result<Option<(super::CatalogScrubKeyframe, LeaseSet)>> {
        match self.read_lease(Request::ScrubKeyframe {
            source: source.to_owned(),
            stream: stream.to_owned(),
            recording_stream: recording_stream.to_owned(),
            time_ms,
        })? {
            Reply::ScrubKeyframe(keyframe) => Ok(keyframe),
            _ => anyhow::bail!("unexpected scrub keyframe reader reply"),
        }
    }

    pub(crate) fn lease_media_fragments(
        &self,
        fragments: &[CatalogMediaFragment],
    ) -> anyhow::Result<LeaseSet> {
        let keys = fragment_keys(fragments)?;
        match self.read_lease(Request::Snapshots(keys))? {
            Reply::Snapshots(lease) => Ok(lease),
            _ => anyhow::bail!("unexpected recording reader reply"),
        }
    }

    pub(crate) fn lease_archive_source(
        &self,
        recording_id: &str,
        path: &str,
    ) -> anyhow::Result<LeaseSet> {
        let key = (recording_id.to_owned(), path.to_owned());
        match self.read_lease(Request::Snapshots(BTreeSet::from([key.clone()])))? {
            Reply::Snapshots(lease) if lease.keys.contains(&key) => Ok(lease),
            Reply::Snapshots(_) => anyhow::bail!("archive source is not readable"),
            _ => anyhow::bail!("unexpected archive source reader reply"),
        }
    }

    pub(crate) fn lease_event_keyframe(
        &self,
        location: &super::EventKeyframeLocation,
    ) -> anyhow::Result<LeaseSet> {
        let path = location.archive.as_ref().map_or_else(
            || location.path.clone(),
            |archive| archive.path().to_string_lossy().into_owned(),
        );
        let key = (location.recording_id.clone(), path);
        let keys = BTreeSet::from([key.clone()]);
        match self.read_lease(Request::Snapshots(keys))? {
            Reply::Snapshots(lease) if location.archive.is_none() || lease.keys.contains(&key) => {
                Ok(lease)
            }
            Reply::Snapshots(_) => anyhow::bail!("archive keyframe location changed"),
            _ => anyhow::bail!("unexpected recording reader reply"),
        }
    }

    fn read_lease(&self, request: Request) -> anyhow::Result<Reply> {
        self.read_lease_until(request, std::time::Instant::now() + super::BUSY_TIMEOUT)
    }

    fn read_lease_until(
        &self,
        request: Request,
        deadline: std::time::Instant,
    ) -> anyhow::Result<Reply> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::ReadLease { request, reply })
            .map_err(|_| anyhow::anyhow!("recording catalog is unavailable"))?;
        response
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => {
                    anyhow::anyhow!("recording catalog read lease timed out")
                }
                mpsc::RecvTimeoutError::Disconnected => {
                    anyhow::anyhow!("recording catalog stopped before replying")
                }
            })?
    }
}

fn fragment_keys(fragments: &[CatalogMediaFragment]) -> anyhow::Result<BTreeSet<Key>> {
    let mut keys = BTreeSet::new();
    for fragment in fragments {
        let path = fragment.archive.as_ref().map_or_else(
            || fragment.path.clone(),
            |archive| archive.path().to_string_lossy().into_owned(),
        );
        keys.insert((fragment.recording_id.clone(), path));
        anyhow::ensure!(
            keys.len() <= MAX_LOCATIONS,
            "recording reader location limit exceeded"
        );
    }
    Ok(keys)
}

pub(super) async fn execute(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    request: Request,
) -> anyhow::Result<Reply> {
    match request {
        Request::FrameCatalogRevision => Ok(Reply::FrameCatalogRevision(
            frame_catalog_revision(connection).await?,
        )),
        Request::FrameWindow {
            stream,
            start,
            anchor,
            end,
        } => {
            let fragments =
                super::frame_step_fragments_in_window(connection, &stream, start, anchor, end)
                    .await?;
            let lease = acquire_fragment_leases(connection, registry, &fragments).await?;
            Ok(Reply::FrameWindow(
                frame_catalog_revision(connection).await?,
                fragments,
                lease,
            ))
        }
        Request::Image {
            event,
            attachment,
            revision,
        } => image(connection, registry, &event, &attachment, revision).await,
        Request::Fragments {
            stream,
            start,
            end,
            maximum,
        } => fragments_reply(connection, registry, &stream, start, end, maximum).await,
        Request::Object {
            source,
            stream,
            legacy,
            id,
            sequence,
        } => {
            let object = super::resolve_media_object(
                connection,
                &source,
                &stream,
                legacy.as_deref(),
                &id,
                sequence,
            )
            .await?;
            let Some(object) = object else {
                return Ok(Reply::Object(None));
            };
            let path = object.archive.as_ref().map_or_else(
                || object.path.clone(),
                |archive| archive.path().to_string_lossy().into_owned(),
            );
            let keys = BTreeSet::from([(object.recording_id.clone(), path)]);
            let owned = owned_locations(connection, keys.clone()).await?;
            anyhow::ensure!(
                object.archive.is_none() || owned == keys,
                "archive recording location changed"
            );
            Ok(Reply::Object(Some((object, registry.acquire(owned)?))))
        }
        Request::ScrubKeyframe {
            source,
            stream,
            recording_stream,
            time_ms,
        } => {
            let resolved = super::resolve_scrub_keyframe(
                connection,
                &source,
                &stream,
                &recording_stream,
                time_ms,
            )
            .await?;
            let Some(resolved) = resolved else {
                return Ok(Reply::ScrubKeyframe(None));
            };
            let path = resolved.location.archive.as_ref().map_or_else(
                || resolved.location.path.clone(),
                |archive| archive.path().to_string_lossy().into_owned(),
            );
            let keys = BTreeSet::from([(resolved.location.recording_id.clone(), path)]);
            let owned = owned_locations(connection, keys.clone()).await?;
            anyhow::ensure!(
                resolved.location.archive.is_none() || owned == keys,
                "archive recording location changed"
            );
            Ok(Reply::ScrubKeyframe(Some((
                resolved,
                registry.acquire(owned)?,
            ))))
        }
        Request::Snapshots(keys) => {
            let keys = owned_locations(connection, keys).await?;
            Ok(Reply::Snapshots(registry.acquire(keys)?))
        }
        Request::Export(id) => {
            let Some(location) =
                super::locations::export_cleanup::readable(connection, &id).await?
            else {
                return Ok(Reply::Export(None));
            };
            let lease = volume_lease(connection, registry, &location).await?;
            Ok(Reply::Export(Some((location, lease))))
        }
        Request::ArchiveExport {
            job_id,
            artifact_id,
            expected,
        } => archive_export_reply(connection, registry, &job_id, &artifact_id, expected).await,
    }
}

async fn frame_catalog_revision(connection: &turso::Connection) -> anyhow::Result<u64> {
    let row = super::query_optional_row_cached(
        connection,
        "SELECT revision FROM recording_catalog_state WHERE id = 1",
        (),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("missing recording catalog revision"))?;
    super::to_u64(row.get(0)?, "recording catalog revision")
}

async fn acquire_fragment_leases(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    fragments: &[CatalogMediaFragment],
) -> anyhow::Result<LeaseSet> {
    let owned = owned_locations(connection, fragment_keys(fragments)?).await?;
    anyhow::ensure!(
        fragments
            .iter()
            .filter(|item| item.archive.is_some())
            .all(|item| {
                let archive = item.archive.as_ref().expect("filtered archive");
                owned.contains(&(
                    item.recording_id.clone(),
                    archive.path().to_string_lossy().into_owned(),
                ))
            }),
        "archive recording location changed"
    );
    registry.acquire(owned)
}

async fn fragments_reply(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    stream: &str,
    start: i64,
    end: i64,
    maximum: Option<u32>,
) -> anyhow::Result<Reply> {
    let fragments =
        super::media_fragments_in_range_with_limit(connection, stream, start, end, maximum).await?;
    let lease = acquire_fragment_leases(connection, registry, &fragments).await?;
    Ok(Reply::Fragments(fragments, lease))
}

async fn archive_export_reply(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    job_id: &str,
    artifact_id: &str,
    expected: super::archive_playback::ArchiveRead,
) -> anyhow::Result<Reply> {
    let job = super::archive::load(connection, job_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("archive export disappeared"))?;
    anyhow::ensure!(
        job.recording_id == artifact_id,
        "archive export identity changed"
    );
    let current = super::archive_playback::ArchiveRead::from_ready_export(&job)?;
    anyhow::ensure!(current == expected, "archive export version changed");
    let key = (
        format!("archive-export:{artifact_id}"),
        current.path().to_string_lossy().into_owned(),
    );
    let lease = registry.acquire(BTreeSet::from([key]))?;
    Ok(Reply::ArchiveExport(current, lease))
}

async fn image(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    event: &str,
    attachment: &str,
    revision: u64,
) -> anyhow::Result<Reply> {
    let current = super::event_by_id(connection, event)
        .await?
        .ok_or_else(|| anyhow::anyhow!("event image owner disappeared"))?;
    anyhow::ensure!(current.revision == revision, "event image owner changed");
    anyhow::ensure!(
        current.attachments.iter().any(|item| item.id == attachment),
        "event attachment disappeared"
    );
    let Some(location) = super::locations::images::lookup(connection, event, attachment).await?
    else {
        return Ok(Reply::Image(None));
    };
    super::locations::images::retirement::ensure_not_retiring(connection, &location.object).await?;
    let lease = volume_lease(connection, registry, &location).await?;
    Ok(Reply::Image(Some((location, lease))))
}

async fn volume_lease(
    connection: &turso::Connection,
    registry: &Arc<Registry>,
    location: &super::locations::Location,
) -> anyhow::Result<LeaseSet> {
    let root = super::query_optional_row_cached(
        connection,
        "SELECT root FROM storage_volume_bindings WHERE id=?1 AND generation=?2",
        turso::params![
            location.volume.clone(),
            super::to_i64(location.generation, "volume generation")?
        ],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("media volume binding disappeared"))?
    .get::<String>(0)?;
    let path = std::path::Path::new(&root).join(&location.relative_key);
    let keys = BTreeSet::from([(
        location.object.id.clone(),
        path.to_string_lossy().into_owned(),
    )]);
    registry.acquire(keys)
}

async fn owned_locations(
    connection: &turso::Connection,
    keys: BTreeSet<Key>,
) -> anyhow::Result<BTreeSet<Key>> {
    anyhow::ensure!(
        keys.len() <= MAX_LOCATIONS,
        "recording reader location limit exceeded"
    );
    let mut owned = BTreeSet::new();
    for (id, path) in keys {
        if let Some(archive) = super::archive_playback::read(connection, &id).await? {
            anyhow::ensure!(
                archive.path().to_string_lossy() == path,
                "recording archive location changed"
            );
            let claim = super::query_optional_row_cached(
                connection,
                "SELECT 1 FROM recording_files r WHERE r.id=?1 AND r.cleanup_pending=0
                 AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id=r.id AND active=1)",
                [id.as_str()],
            )
            .await?;
            anyhow::ensure!(claim.is_some(), "archive recording is unavailable");
            owned.insert((id, path));
            continue;
        }
        let row = super::query_optional_row_cached(
            connection,
            // ponytail: Split object_id and destination_path probes so Turso seeks unique/partial indexes cleanly.
            "SELECT r.path, (r.finalized=1 OR EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.kind = 'recording' AND a.object_id = r.id AND a.state != 'cancelled')
                 OR EXISTS (SELECT 1 FROM storage_volume_allocations a WHERE a.destination_path = replace(r.path, char(92), '/') COLLATE NOCASE AND a.kind = 'recording' AND a.state != 'cancelled'))
             FROM recording_files r WHERE r.id = ?1 AND r.cleanup_pending = 0
             AND NOT EXISTS (SELECT 1 FROM archive_replicas WHERE recording_id=r.id AND local_evicted!=0)
             AND NOT EXISTS (SELECT 1 FROM storage_recording_retirements WHERE recording_id = r.id AND complete = 0)
             AND NOT EXISTS (SELECT 1 FROM storage_recording_recovery q JOIN storage_volume_allocations a ON a.operation=q.operation
                 WHERE q.complete=0 AND (q.recording_id=r.id OR a.destination_path=replace(r.path,char(92),'/') COLLATE NOCASE))
             AND NOT EXISTS (SELECT 1 FROM storage_volume_moves m JOIN storage_volume_allocations source ON source.operation = m.source_operation
                 WHERE m.phase IN ('published','retiring','complete') AND source.destination_path = replace(r.path, char(92), '/') COLLATE NOCASE)
             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE recording_id = r.id AND active = 1)
             AND NOT EXISTS (SELECT 1 FROM recording_maintenance_claims WHERE replace(path, char(92), '/') COLLATE NOCASE = replace(r.path, char(92), '/') AND active = 1)",
            [id.as_str()],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("recording reader location changed or is unavailable"))?;
        anyhow::ensure!(
            same_primary_path(&row.get::<String>(0)?, &path),
            "recording reader location changed or is unavailable"
        );
        // Finalized legacy segments retain the source entry through catalog publication.
        // Open legacy writers still publish their first finalized name independently.
        if row.get::<i64>(1)? != 0 {
            owned.insert((id, path));
        }
    }
    Ok(owned)
}

fn same_primary_path(catalog: &str, requested: &str) -> bool {
    #[cfg(windows)]
    {
        catalog
            .replace('\\', "/")
            .eq_ignore_ascii_case(&requested.replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        catalog == requested
    }
}

pub(super) async fn ensure_recording_idle(
    connection: &turso::Connection,
    registry: &Registry,
    id: &str,
    destination: &str,
) -> anyhow::Result<()> {
    if registry.is_idle() {
        return Ok(());
    }
    anyhow::ensure!(
        !registry.conflicts(id, destination)?,
        "recording has active readers"
    );
    if let Some(row) = super::query_optional_row_cached(
        connection,
        "SELECT path FROM recording_files WHERE id = ?1",
        [id],
    )
    .await?
    {
        let path: String = row.get(0)?;
        anyhow::ensure!(
            !registry.conflicts(id, &path)?,
            "recording has active readers"
        );
    }
    Ok(())
}

pub(super) async fn ensure_job_idle(
    connection: &turso::Connection,
    registry: &Registry,
    actor: &str,
    id: &str,
) -> anyhow::Result<()> {
    let mut rows = connection
        .query(
            "SELECT snapshot_json FROM recording_maintenance_intents WHERE id = ?1 AND actor = ?2",
            (id, actor),
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(());
    };
    let snapshot: super::maintenance::Snapshot = serde_json::from_str(&row.get::<String>(0)?)?;
    anyhow::ensure!(
        snapshot.recordings.len() <= super::maintenance::MAX_RECORDINGS,
        "maintenance reader check limit exceeded"
    );
    drop(rows);
    for recording in snapshot.recordings {
        ensure_recording_idle(connection, registry, &recording.recording_id, "").await?;
    }
    Ok(())
}

pub(super) fn ensure_idle(registry: &Registry) -> anyhow::Result<()> {
    let active = registry
        .active
        .lock()
        .map_err(|_| anyhow::anyhow!("recording reader registry is poisoned"))?;
    // ponytail: rare reconciliation requires all readers idle; narrow this if needed.
    anyhow::ensure!(active.is_empty(), "recording readers are active");
    Ok(())
}

pub(super) async fn ensure_path_change_idle(
    connection: &turso::Connection,
    registry: &Registry,
    id: &str,
    destination: &str,
) -> anyhow::Result<()> {
    if registry.is_idle() {
        return Ok(());
    }
    let old = super::query_optional_row_cached(
        connection,
        "SELECT path FROM recording_files WHERE id = ?1",
        [id],
    )
    .await?
    .map(|row| row.get::<String>(0))
    .transpose()?;
    if old.as_deref() == Some(destination) {
        return Ok(());
    }
    anyhow::ensure!(
        !registry.conflicts(id, destination)?,
        "recording has active readers"
    );
    if let Some(old) = old {
        anyhow::ensure!(
            !registry.conflicts(id, &old)?,
            "recording has active readers"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::catalog::{
        CatalogFragment, CatalogKeyframe, CatalogRecording, RecordingCatalog,
    };

    fn named_path(root: &std::path::Path, handle: &RecordingCatalogHandle) -> String {
        use super::super::locations::{
            Allocation, Binding, Capacity, Kind, Object, Reply, Request,
        };
        handle
            .volume_location(Request::Bind(Binding {
                id: "readers".into(),
                generation: 1,
                root: root.to_path_buf(),
                filesystem: "readers-fs".into(),
                root_identity: "readers-root".into(),
                writable: true,
                draining: false,
                limit_bytes: Some(4096),
                minimum_free_bytes: 0,
            }))
            .unwrap();
        let Reply::Revision(revision) = handle.volume_location(Request::Revision).unwrap() else {
            panic!("revision missing")
        };
        handle
            .volume_location(Request::Reserve(Allocation {
                operation: "reader-allocation".into(),
                object: Object {
                    kind: Kind::Recording,
                    id: "reader-recording".into(),
                },
                volume: "readers".into(),
                generation: 1,
                relative_key: "reader.mp4".into(),
                bytes: 120,
                capacity: Capacity {
                    ledger_revision: revision,
                    observed_at: std::time::Instant::now(),
                    available_bytes: 4096,
                    filesystem: "readers-fs".into(),
                    root_identity: "readers-root".into(),
                },
            }))
            .unwrap();
        root.join("reader.mp4").to_string_lossy().into_owned()
    }

    fn fixture(
        name: &str,
        named: bool,
    ) -> (std::path::PathBuf, RecordingCatalog, RecordingCatalogHandle) {
        let root = super::super::tests::test_dir(name);
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let path = if named {
            named_path(&root, &handle)
        } else {
            "reader.mp4".into()
        };
        handle
            .upsert_recording(CatalogRecording {
                id: "reader-recording".into(),
                stream_id: "camera/main".into(),
                source_id: Some("camera".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 1000,
                ended_at_ms: Some(3000),
                path,
                init_offset: 0,
                init_len: 20,
                finalized: true,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "reader-recording".into(),
                    sequence: 1,
                    start_ms: 1000,
                    duration_ms: 2000,
                    byte_offset: 20,
                    byte_len: 100,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "reader-recording".into(),
                    fragment_sequence: 1,
                    byte_offset: 40,
                    byte_len: 30,
                },
            )
            .unwrap();
        (root, catalog, handle)
    }

    #[test]
    fn shared_reader_leases_release_only_after_last_worker() {
        let registry = Arc::new(Registry::default());
        let keys = BTreeSet::from([("one".into(), "root/file.mp4".into())]);
        let first = registry.acquire(keys.clone()).unwrap();
        let second = registry.acquire(keys).unwrap();
        assert!(registry.conflicts("other", "ROOT\\file.mp4").unwrap());
        drop(first);
        assert!(registry.conflicts("one", "different").unwrap());
        let (ready, started) = mpsc::sync_channel(1);
        let (release, finish) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let _lease = second;
            ready.send(()).unwrap();
            finish
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        });
        started
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(registry.conflicts("one", "").unwrap());
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(!registry.conflicts("one", "").unwrap());
    }

    #[test]
    fn reader_capacity_rejection_preserves_existing_counts() {
        let registry = Arc::new(Registry::default());
        let keys = (0..MAX_LOCATIONS)
            .map(|n| (n.to_string(), format!("{n}.mp4")))
            .collect();
        let full = registry.acquire(keys).unwrap();
        let shared = registry
            .acquire(BTreeSet::from([("0".into(), "0.mp4".into())]))
            .unwrap();
        assert!(
            registry
                .acquire(BTreeSet::from([
                    ("0".into(), "0.mp4".into()),
                    ("overflow".into(), "overflow.mp4".into())
                ]))
                .is_err()
        );
        assert_eq!(
            *registry
                .active
                .lock()
                .unwrap()
                .get(&("0".into(), "0.mp4".into()))
                .unwrap(),
            2
        );
        drop(full);
        assert!(registry.conflicts("0", "").unwrap());
        drop(shared);
        assert!(registry.active.lock().unwrap().is_empty());
    }

    #[test]
    fn named_resolution_retains_both_reader_leases_until_drop() {
        let (root, catalog, handle) = fixture("reader-leases-fences", true);
        let (fragments, range_lease) = handle
            .leased_media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        let (_, object_lease) = handle
            .leased_resolve_media_object("camera", "main", None, "reader-recording", 1)
            .unwrap()
            .unwrap();
        assert_eq!(fragments.len(), 1);
        assert!(handle.claim_cleanup_candidate().unwrap().is_none());
        assert!(handle.delete_recording("reader-recording").is_err());
        assert!(
            handle
                .update_recording_path("reader-recording", std::path::Path::new("moved.mp4"), true)
                .is_err()
        );
        drop(range_lease);
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(object_lease);
        let second = handle.lease_media_fragments(&fragments).unwrap();
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(second);
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn export_snapshot_rejects_path_change_without_leaking_a_lease() {
        let (root, catalog, handle) = fixture("reader-leases-snapshot", false);
        let (fragments, legacy_guard) = handle
            .leased_media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        assert!(
            handle
                .update_recording_path("reader-recording", std::path::Path::new("moved.mp4"), true)
                .is_err()
        );
        drop(legacy_guard);
        handle
            .update_recording_path("reader-recording", std::path::Path::new("moved.mp4"), true)
            .unwrap();
        assert!(handle.lease_media_fragments(&fragments).is_err());
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        let (fresh, lease) = handle
            .leased_media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        assert_eq!(fresh[0].path, "moved.mp4");
        drop(lease);
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_keyframe_lease_blocks_mutation_until_reader_finishes() {
        let (root, catalog, handle) = fixture("reader-keyframe-lease", true);
        let fragments = handle
            .media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        let location = super::super::EventKeyframeLocation {
            event_id: "event".into(),
            stream_id: "main".into(),
            event_time_ms: 1000,
            recording_id: "reader-recording".into(),
            fragment_sequence: 1,
            fragment_start_ms: 1000,
            path: fragments[0].path.clone(),
            byte_offset: 40,
            byte_len: 30,
            archive: None,
        };
        let lease = handle.lease_event_keyframe(&location).unwrap();
        assert!(handle.delete_recording("reader-recording").is_err());
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(lease);
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn named_reader_retains_catalog_authority_after_shutdown() {
        let (root, catalog, handle) = fixture("reader-leases-authority", true);
        let (_, lease) = handle
            .leased_media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        catalog.shutdown();
        assert!(RecordingCatalog::open(&root.join("recordings.db")).is_err());
        drop(lease);
        let reopened = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        reopened.shutdown();
        drop(handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn abandoned_actor_reply_releases_reader_lease() {
        let (root, catalog, handle) = fixture("reader-leases-abandoned", true);
        let (reply, response) = mpsc::sync_channel(1);
        drop(response);
        handle
            .tx
            .send(Command::ReadLease {
                request: Request::Fragments {
                    stream: "camera/main".into(),
                    start: 1000,
                    end: 3000,
                    maximum: None,
                },
                reply,
            })
            .unwrap();
        // The following actor command waits until the abandoned reply was dropped.
        handle
            .media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", "")
                .unwrap()
        );
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_executor_is_shared_between_handles_until_worker_returns() {
        let (root, catalog, handle) = fixture("move-worker-lease-duplicate", false);
        let worker_handle = handle.clone();
        let (ready, started) = mpsc::sync_channel(1);
        let (release, finish) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let _lease = worker_handle.claim_volume_move("move-worker").unwrap();
            ready.send(()).unwrap();
            finish
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        });
        started
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(handle.claim_volume_move("move-worker").is_err());
        assert!(handle.claim_volume_move("").is_err());
        assert!(handle.claim_volume_move(&"a".repeat(257)).is_err());
        release.send(()).unwrap();
        worker.join().unwrap();
        let lease = handle.claim_volume_move("move-worker").unwrap();
        drop(lease);
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_worker_retains_authority_across_catalog_shutdown() {
        let (root, catalog, handle) = fixture("move-worker-lease-authority", false);
        let lease = handle.claim_volume_move("move-worker").unwrap();
        catalog.shutdown();
        assert!(RecordingCatalog::open(&root.join("recordings.db")).is_err());
        drop(lease);
        assert!(handle.claim_volume_move("move-worker").is_err());
        let reopened = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        reopened.shutdown();
        drop(handle);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_worker_capacity_reaps_only_released_entries() {
        let (root, catalog, handle) = fixture("move-worker-lease-capacity", false);
        let mut leases = (0..MAX_MOVE_WORKERS)
            .map(|index| handle.claim_volume_move(&format!("move-{index}")).unwrap())
            .collect::<Vec<_>>();
        assert!(handle.claim_volume_move("overflow").is_err());
        assert!(handle.claim_volume_move("move-0").is_err());
        drop(leases.pop());
        let replacement = handle.claim_volume_move("replacement").unwrap();
        assert!(handle.claim_volume_move("overflow").is_err());
        drop(replacement);
        drop(leases);
        let reopened = handle.claim_volume_move("move-0").unwrap();
        assert_eq!(handle.readers.moves.lock().unwrap().len(), 1);
        drop(reopened);
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_worker_active_check_tracks_and_reaps_leases_with_typed_error() {
        let (root, catalog, handle) = fixture("move-worker-active-check", false);
        assert!(
            !handle
                .reader_leases()
                .is_move_active("move-active")
                .unwrap()
        );
        let lease = handle.claim_volume_move("move-active").unwrap();
        assert!(
            handle
                .reader_leases()
                .is_move_active("move-active")
                .unwrap()
        );
        let Err(duplicate) = handle.claim_volume_move("move-active") else {
            panic!("active move worker claim unexpectedly succeeded");
        };
        assert!(duplicate.is::<MoveWorkerActive>());
        assert_eq!(
            duplicate.to_string(),
            "volume move worker is already active"
        );
        drop(lease);
        assert!(
            !handle
                .reader_leases()
                .is_move_active("move-active")
                .unwrap()
        );
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn same_path_alias_reader_leases_the_owned_location() {
        let (root, catalog, handle) = fixture("reader-leases-path-alias", true);
        let original = handle
            .media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        let alias_path = alternate_separators(&original[0].path);
        insert_alias(&handle, &alias_path);
        let (_, lease) = handle
            .leased_media_fragments_in_range("alias/main", 1000, 3000)
            .unwrap();
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", &original[0].path)
                .unwrap()
        );
        assert!(
            handle
                .reader_leases()
                .conflicts("legacy-alias", "")
                .unwrap()
        );
        drop(lease);
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", &alias_path)
                .unwrap()
        );
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn archive_source_lease_accepts_the_owned_windows_path_spelling() {
        let (root, catalog, handle) = fixture("archive-source-windows-path", true);
        let original = handle
            .media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        let source_path = alternate_separators(&original[0].path);
        let lease = handle
            .lease_archive_source("reader-recording", &source_path)
            .unwrap();
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", &original[0].path)
                .unwrap()
        );
        assert!(
            handle
                .lease_archive_source("reader-recording", "stale.mp4")
                .is_err()
        );
        drop(lease);
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn alternate_separators(path: &str) -> String {
        let alias = if path.contains('\\') {
            path.replace('\\', "/")
        } else {
            path.replace('/', "\\")
        };
        assert_ne!(alias, path, "alias must remain a distinct catalog spelling");
        alias
    }

    fn insert_alias(handle: &RecordingCatalogHandle, alias_path: &str) {
        handle
            .upsert_recording(CatalogRecording {
                id: "legacy-alias".into(),
                stream_id: "alias/main".into(),
                source_id: None,
                logical_stream_id: None,
                started_at_ms: 1000,
                ended_at_ms: Some(3000),
                path: alias_path.to_owned(),
                init_offset: 0,
                init_len: 20,
                finalized: true,
            })
            .unwrap();
        handle
            .insert_fragment(CatalogFragment {
                recording_id: "legacy-alias".into(),
                sequence: 1,
                start_ms: 1000,
                duration_ms: 2000,
                byte_offset: 20,
                byte_len: 100,
                random_access: true,
            })
            .unwrap();
    }

    fn publish_reader_move(handle: &RecordingCatalogHandle, root: &std::path::Path) {
        use super::super::locations::{
            Allocation, Binding, Capacity, Kind, Object, Publication, Request, moves,
        };
        handle
            .volume_location(Request::Publish(Publication {
                operation: "reader-allocation".into(),
                bytes: 120,
                file_identity: "source-file".into(),
                digest: [7; 32],
            }))
            .unwrap();
        handle
            .volume_location(Request::Bind(Binding {
                id: "destination".into(),
                generation: 1,
                root: root.join("destination"),
                filesystem: "readers-fs".into(),
                root_identity: "destination-root".into(),
                writable: true,
                draining: false,
                limit_bytes: Some(4096),
                minimum_free_bytes: 0,
            }))
            .unwrap();
        let intent = moves::Intent {
            id: "reader-move".into(),
            object: Object {
                kind: Kind::Recording,
                id: "reader-recording".into(),
            },
            expected_revision: 1,
            destination: Allocation {
                operation: "reader-move".into(),
                object: Object {
                    kind: Kind::Recording,
                    id: "reader-move".into(),
                },
                volume: "destination".into(),
                generation: 1,
                relative_key: "move.mp4".into(),
                bytes: 120,
                capacity: Capacity {
                    ledger_revision: handle.volume_ledger_revision().unwrap(),
                    observed_at: std::time::Instant::now(),
                    available_bytes: 4096,
                    filesystem: "readers-fs".into(),
                    root_identity: "destination-root".into(),
                },
            },
        };
        handle.volume_location(Request::BeginMove(intent)).unwrap();
        for step in [
            moves::Step::Verified(Publication {
                operation: "reader-move".into(),
                bytes: 120,
                file_identity: "destination-file".into(),
                digest: [7; 32],
            }),
            moves::Step::FilePublished("reader-move".into()),
            moves::Step::Publish("reader-move".into()),
        ] {
            handle.volume_location(Request::AdvanceMove(step)).unwrap();
        }
    }

    #[test]
    fn published_move_rejects_new_alias_readers_but_retains_existing_guards() {
        let (root, catalog, handle) = fixture("reader-leases-retired-alias", true);
        let original = handle
            .media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        let alias = alternate_separators(&original[0].path);
        insert_alias(&handle, &alias);
        let (old_snapshots, old_lease) = handle
            .leased_media_fragments_in_range("alias/main", 1000, 3000)
            .unwrap();
        publish_reader_move(&handle, &root);
        assert!(
            handle
                .reader_leases()
                .conflicts("reader-recording", &original[0].path)
                .unwrap()
        );
        assert!(
            handle
                .leased_media_fragments_in_range("alias/main", 1000, 3000)
                .is_err()
        );
        assert!(handle.lease_media_fragments(&old_snapshots).is_err());
        let (current, current_lease) = handle
            .leased_media_fragments_in_range("camera/main", 1000, 3000)
            .unwrap();
        assert_ne!(current[0].path, original[0].path);
        assert_eq!(current[0].recording_id, "reader-recording");
        drop(current_lease);
        drop(old_lease);
        assert!(
            !handle
                .reader_leases()
                .conflicts("reader-recording", &original[0].path)
                .unwrap()
        );
        drop(handle);
        drop(catalog);
        std::fs::remove_dir_all(root).unwrap();
    }
}
