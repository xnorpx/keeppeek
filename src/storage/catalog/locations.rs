//! Durable volume bindings and allocation ownership, serialized by the catalog actor.

use super::{BUSY_TIMEOUT, Command, RecordingCatalogHandle, to_i64, to_u64};
use std::{
    fmt,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

pub mod archives;
pub mod export_cleanup;
mod growth;
pub mod images;
mod materialization;
pub mod moves;
pub mod objects;
pub mod recording_recovery;
pub mod recordings;
pub use materialization::Materialization;
mod ownership;
mod removal;
#[cfg(test)]
pub(super) use growth::{GROW_ALLOCATION_SQL, USAGE_SQL};
#[cfg(test)]
pub(super) use materialization::MATERIALIZE_ALLOCATION_SQL;
#[cfg(test)]
pub(super) use ownership::{FINALIZE_RECORDING_SQL, LOOKUP_SQL, PUBLISH_ALLOCATION_SQL};
pub use ownership::{Location, Publication};

const MAX_BINDINGS: i64 = 37;
const MAX_PENDING_ALLOCATIONS: i64 = 4_096;
const OBSERVATION_LIFETIME: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct StaleCapacity(&'static str);

impl fmt::Display for StaleCapacity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} capacity observation expired or superseded",
            self.0
        )
    }
}

impl std::error::Error for StaleCapacity {}

pub(super) async fn ensure_fresh_observation(
    connection: &turso::Connection,
    capacity: &Capacity,
    operation: &'static str,
) -> anyhow::Result<()> {
    let current_revision = revision(connection).await?;
    anyhow::ensure!(
        capacity.observed_at <= Instant::now()
            && capacity.observed_at.elapsed() <= OBSERVATION_LIFETIME
            && capacity.ledger_revision == current_revision,
        StaleCapacity(operation)
    );
    Ok(())
}

pub(super) fn maintenance_identity(identity: &str) -> anyhow::Result<String> {
    ownership::recording_identity(identity)
}

pub(super) async fn reserve_archive_restore(
    connection: &turso::Connection,
    operation: &str,
    capacity: &Capacity,
) -> anyhow::Result<()> {
    ensure_fresh_observation(connection, capacity, "archive restore reservation").await?;
    let mut rows=connection.query("SELECT object_id,volume_id,generation,relative_key,bytes,state FROM storage_volume_allocations WHERE operation=?1 AND kind='recording'",[operation]).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("restore allocation is missing"))?;
    if row.get::<String>(5)? == "reserved" {
        return Ok(());
    }
    anyhow::ensure!(
        row.get::<String>(5)? == "cancelled",
        "restore allocation is not retired"
    );
    let allocation = Allocation {
        operation: operation.into(),
        object: Object {
            kind: Kind::Recording,
            id: row.get(0)?,
        },
        volume: row.get(1)?,
        generation: to_u64(row.get(2)?, "restore generation")?,
        relative_key: row.get(3)?,
        bytes: to_u64(row.get(4)?, "restore bytes")?,
        capacity: capacity.clone(),
    };
    drop(rows);
    admission(connection, &allocation, true).await?;
    connection.execute("UPDATE storage_volume_allocations SET state='reserved',file_identity=NULL,materialized_bytes=0 WHERE operation=?1 AND state='cancelled'",[operation]).await?;
    bump_revision(connection).await
}

#[derive(Debug)]
pub(super) struct FatalTransaction;

impl fmt::Display for FatalTransaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("volume catalog transaction state is unknown; writer stopped")
    }
}

impl std::error::Error for FatalTransaction {}

/// The caller did not receive a definitive acknowledgement of the volume operation.
#[derive(Debug)]
pub(crate) struct UnconfirmedOutcome;

impl fmt::Display for UnconfirmedOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("volume catalog outcome unknown; retry operation")
    }
}

impl std::error::Error for UnconfirmedOutcome {}

/// A pinned root identity. Changing its spelling or identity requires a new volume ID.
#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub id: String,
    pub generation: u64,
    pub root: PathBuf,
    pub filesystem: String,
    pub root_identity: String,
    pub writable: bool,
    pub draining: bool,
    pub limit_bytes: Option<u64>,
    pub minimum_free_bytes: u64,
}

impl Binding {
    pub(crate) fn metadata(
        volume: &crate::storage::volumes::Volume,
        root: &crate::storage::volumes::root::Root,
    ) -> Self {
        Self {
            id: volume.id.to_string(),
            generation: 1,
            root: volume.root.clone(),
            filesystem: root.identity().filesystem.clone(),
            root_identity: root.identity().directory.clone(),
            writable: true,
            draining: false,
            limit_bytes: volume.capacity_bytes,
            minimum_free_bytes: volume.minimum_free_bytes.max(volume.critical_free_bytes),
        }
    }
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binding")
            .field("id", &self.id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Recording,
    Export,
    Thumbnail,
}

impl Kind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Export => "export",
            Self::Thumbnail => "thumbnail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub id: String,
}

/// Probe after reading the ledger revision. Any intervening mutation rejects admission.
#[derive(Debug, Clone)]
pub struct Capacity {
    pub ledger_revision: u64,
    pub observed_at: Instant,
    pub available_bytes: u64,
    pub filesystem: String,
    pub root_identity: String,
}

#[derive(Clone)]
pub struct Allocation {
    pub operation: String,
    pub object: Object,
    pub volume: String,
    pub generation: u64,
    pub relative_key: String,
    pub bytes: u64,
    pub capacity: Capacity,
}

/// Ensures a pending writer owns at least this many bytes before writing them.
#[derive(Debug, Clone)]
pub struct Growth {
    pub operation: String,
    pub bytes: u64,
    pub capacity: Capacity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub volume: String,
    pub filesystem: String,
    pub allocated_bytes: u64,
    pub reserved_bytes: u64,
    pub configured_draining: bool,
    pub operator_draining: bool,
}

impl fmt::Debug for Allocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Allocation")
            .field("operation", &self.operation)
            .field("object", &self.object)
            .field("volume", &self.volume)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub enum Request {
    Bind(Binding),
    CheckBinding(Binding),
    EnsureRemovable(String),
    SetDraining {
        volume: String,
        generation: u64,
        draining: bool,
    },
    UpdateLimits {
        volume: String,
        limit_bytes: Option<u64>,
        minimum_free_bytes: u64,
    },
    BindingLimits(String),
    Revision,
    Reserve(Allocation),
    ReserveArchive(Allocation, archives::Intent),
    Grow(Growth),
    Materialize(Materialization),
    BeginMove(moves::Intent),
    Move(String),
    FindMove(String),
    Moves(moves::Page),
    PendingMoves(moves::Page),
    Archive(String),
    CompleteArchive {
        id: String,
        source: Location,
    },
    AdvanceMove(moves::Step),
    Usage,
    LegacyRecordingBytes,
    #[doc(hidden)]
    LegacyRecordingBytesUncached,
    Publish(Publication),
    Finalize(Publication),
    Lookup(Object),
    Objects(objects::Page),
    ObjectSource(Object),
    RecordingRetention(recordings::Action),
    RecordingRecovery(recording_recovery::Action),
    CommitImages(Box<images::Commit>),
    Image {
        event: String,
        attachment: String,
    },
    Images(Vec<(String, String)>),
    ImageRetirement(String),
    ImageRetired(Publication),
    ImageAbandoned(Publication),
    PendingImage(String),
    ImagePressure(String),
    EmptyImageAbandoned(String),
    RetireExport(String),
    ExportCleanup(export_cleanup::Action),
    ImageRetirementAcknowledged(String),
}

impl Request {
    pub(super) const fn is_read_only(&self) -> bool {
        match self {
            Self::CheckBinding(_)
            | Self::EnsureRemovable(_)
            | Self::Revision
            | Self::Move(_)
            | Self::FindMove(_)
            | Self::Moves(_)
            | Self::PendingMoves(_)
            | Self::Archive(_)
            | Self::Usage
            | Self::LegacyRecordingBytes
            | Self::LegacyRecordingBytesUncached
            | Self::Lookup(_)
            | Self::Objects(_)
            | Self::ObjectSource(_)
            | Self::RecordingRetention(recordings::Action::Load(_))
            | Self::RecordingRecovery(recording_recovery::Action::Load(_))
            | Self::Image { .. }
            | Self::Images(_)
            | Self::PendingImage(_)
            | Self::BindingLimits(_)
            | Self::ExportCleanup(
                export_cleanup::Action::Owned(_) | export_cleanup::Action::Load(_),
            ) => true,
            Self::Bind(_)
            | Self::SetDraining { .. }
            | Self::UpdateLimits { .. }
            | Self::Reserve(_)
            | Self::ReserveArchive(_, _)
            | Self::Grow(_)
            | Self::Materialize(_)
            | Self::BeginMove(_)
            | Self::CompleteArchive { .. }
            | Self::AdvanceMove(_)
            | Self::Publish(_)
            | Self::Finalize(_)
            | Self::RecordingRetention(
                recordings::Action::Begin { .. }
                | recordings::Action::Expire { .. }
                | recordings::Action::Complete(_)
                | recordings::Action::Acknowledge(_),
            )
            | Self::RecordingRecovery(
                recording_recovery::Action::Begin(_, _)
                | recording_recovery::Action::ReleaseUnopened(_)
                | recording_recovery::Action::Complete(_)
                | recording_recovery::Action::Acknowledge(_),
            )
            | Self::CommitImages(_)
            | Self::ImageRetirement(_)
            | Self::ImageRetired(_)
            | Self::ImageAbandoned(_)
            | Self::ImagePressure(_)
            | Self::EmptyImageAbandoned(_)
            | Self::RetireExport(_)
            | Self::ExportCleanup(
                export_cleanup::Action::Verify(_, _)
                | export_cleanup::Action::Complete(_)
                | export_cleanup::Action::Acknowledge(_),
            )
            | Self::ImageRetirementAcknowledged(_) => false,
        }
    }

    const fn is_idempotent(&self) -> bool {
        self.is_read_only()
            || matches!(
                self,
                Self::Reserve(_)
                    | Self::ReserveArchive(_, _)
                    | Self::Grow(_)
                    | Self::Materialize(_)
                    | Self::Publish(_)
                    | Self::Finalize(_)
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Bound,
    Revision(u64),
    Reserved { operation: String, bytes: u64 },
    Location(Option<Location>),
    ImageLocations(Vec<Option<Location>>),
    Usage(Vec<Usage>),
    Bytes(u64),
    Move(Box<moves::Job>),
    OptionalMove(Option<Box<moves::Job>>),
    Objects(Vec<Location>),
    ObjectSource(Option<String>),
    RecordingRetirement(Option<Box<recordings::Job>>),
    PendingRecording(Option<Box<recording_recovery::Pending>>),
    Moves(Vec<moves::Job>),
    PendingMoves(Vec<String>),
    Archive(Option<Box<archives::Job>>),
    ImageRetirement(Option<Box<images::retirement::Retirement>>),
    PendingImage(Option<Box<export_cleanup::Owned>>),
    ImagePressure(bool),
    ExportCleanup(Option<Box<export_cleanup::Job>>),
    ExportOwned(bool),
    Limits(Option<(Option<u64>, u64)>),
}

impl RecordingCatalogHandle {
    /// Serializes allocation decisions without touching media files.
    ///
    /// # Errors
    /// A timeout has an unknown outcome. Retry the exact same operation ID and intent.
    pub fn volume_location(&self, request: Request) -> anyhow::Result<Reply> {
        validate(&request)?;
        let deadline = Instant::now() + BUSY_TIMEOUT;
        if request.is_read_only() {
            let needs_fallback = matches!(request, Request::LegacyRecordingBytes);
            match self.send_location_read(request, deadline)? {
                Some(reply) => return Ok(reply),
                None if needs_fallback => {
                    if Instant::now() < deadline
                        && let Ok(reply) =
                            self.volume_location_writer(Request::LegacyRecordingBytes, deadline)
                    {
                        return Ok(reply);
                    }
                    // Fall back to a read-only WAL snapshot when writer healing is busy or timed out.
                    let snapshot_deadline = Instant::now() + BUSY_TIMEOUT.saturating_mul(5);
                    return self
                        .send_location_read(
                            Request::LegacyRecordingBytesUncached,
                            snapshot_deadline,
                        )?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "read-only legacy byte snapshot did not produce a reply"
                            )
                        });
                }
                None => anyhow::bail!("read-only volume location query did not produce a reply"),
            }
        }
        self.volume_location_writer(request, deadline)
    }

    fn send_location_read(
        &self,
        request: Request,
        deadline: Instant,
    ) -> anyhow::Result<Option<Reply>> {
        let (reply, response) = mpsc::sync_channel(1);
        match self
            .location_read_tx
            .try_send(super::LocationReadCommand::Execute {
                request: Box::new(request),
                deadline,
                reply,
            }) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => return Err(UnconfirmedOutcome.into()),
            Err(mpsc::TrySendError::Disconnected(_)) => {
                anyhow::bail!("volume read catalog unavailable");
            }
        }
        response
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| UnconfirmedOutcome)?
    }

    fn volume_location_writer(&self, request: Request, deadline: Instant) -> anyhow::Result<Reply> {
        let (reply, response) = mpsc::sync_channel(1);
        self.tx
            .try_send(Command::VolumeLocation {
                request,
                deadline,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("volume catalog unavailable"))?;
        response
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| UnconfirmedOutcome)?
    }

    /// Retries a strictly read-only location query up to two times on unconfirmed timeouts.
    ///
    /// # Panics
    /// Panics if `request` is not read-only.
    ///
    /// # Errors
    /// Returns any non-timeout catalog error immediately, or [`UnconfirmedOutcome`] when retries
    /// run out or `deadline` expires.
    pub(crate) fn volume_location_read_only_retried(
        &self,
        request: Request,
        deadline: Option<Instant>,
    ) -> anyhow::Result<Reply> {
        assert!(
            request.is_read_only(),
            "read-only retry requires a read-only location request"
        );
        self.volume_location_retried(request, deadline)
    }

    /// Retries an operation-keyed idempotent location request up to two times on unconfirmed
    /// timeouts.
    ///
    /// # Panics
    /// Panics if `request` is not idempotent.
    ///
    /// # Errors
    /// Returns any non-timeout catalog error immediately, or [`UnconfirmedOutcome`] when retries
    /// run out or `deadline` expires.
    pub(crate) fn volume_location_idempotent_retried(
        &self,
        request: Request,
        deadline: Option<Instant>,
    ) -> anyhow::Result<Reply> {
        assert!(
            request.is_idempotent(),
            "idempotent retry requires an idempotent location request"
        );
        self.volume_location_retried(request, deadline)
    }

    fn volume_location_retried(
        &self,
        request: Request,
        deadline: Option<Instant>,
    ) -> anyhow::Result<Reply> {
        // ponytail: Retry transient catalog timeouts only when replay cannot duplicate an effect.
        let mut retries_remaining = 2;
        loop {
            match self.volume_location(request.clone()) {
                Ok(reply) => return Ok(reply),
                Err(error)
                    if retries_remaining > 0
                        && error.is::<UnconfirmedOutcome>()
                        && deadline.is_none_or(|limit| Instant::now() < limit) =>
                {
                    retries_remaining -= 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Resamples up to three times if a competing write invalidates the observation before admission.
    pub(crate) fn with_fresh_capacity<T>(
        &self,
        root: &crate::storage::volumes::root::Root,
        mut submit: impl FnMut(Capacity) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let deadline = Instant::now() + OBSERVATION_LIFETIME;
        let mut retries = 3;
        loop {
            let Reply::Revision(revision) =
                self.volume_location_read_only_retried(Request::Revision, Some(deadline))?
            else {
                unreachable!("revision requests return revisions");
            };
            let capacity = root.capacity(revision)?;
            match submit(capacity) {
                Err(error)
                    if error.is::<StaleCapacity>() && retries > 0 && Instant::now() < deadline =>
                {
                    retries -= 1;
                    std::thread::yield_now();
                }
                result => return result,
            }
        }
    }

    /// Returns the revision to fence a subsequent filesystem capacity probe.
    ///
    /// # Errors
    /// Returns an error when the bounded catalog request cannot complete.
    pub fn volume_ledger_revision(&self) -> anyhow::Result<u64> {
        match self.volume_location(Request::Revision)? {
            Reply::Revision(revision) => Ok(revision),
            _ => unreachable!("revision requests return revisions"),
        }
    }
}

pub(super) async fn initialize(connection: &turso::Connection) -> anyhow::Result<()> {
    materialization::migrate(connection).await?;
    connection
        .execute_batch(include_str!("locations/schema.sql"))
        .await?;
    super::ensure_column(
        connection,
        "storage_volume_bindings",
        "draining",
        "INTEGER NOT NULL DEFAULT 0 CHECK (draining IN (0, 1))",
    )
    .await?;
    super::ensure_column(
        connection,
        "storage_volume_bindings",
        "operator_draining",
        "INTEGER NOT NULL DEFAULT 0 CHECK (operator_draining IN (0, 1))",
    )
    .await?;
    moves::initialize(connection).await?;
    archives::initialize(connection).await?;
    export_cleanup::initialize(connection).await?;
    images::initialize(connection).await?;
    recordings::initialize(connection).await?;
    recording_recovery::initialize(connection).await?;
    removal::initialize(connection).await?;
    // A sample from a previous actor lifetime must never authorize another allocation.
    bump_revision(connection).await?;
    connection.execute("INSERT OR IGNORE INTO catalog_schema_migrations (version, applied_at_ms) VALUES (3, ?1)", [super::current_unix_time_ms()]).await?;
    Ok(())
}

pub(in crate::storage::catalog) fn identifier(value: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control),
        "invalid volume ledger identifier"
    );
    Ok(())
}

fn validate(request: &Request) -> anyhow::Result<()> {
    match request {
        Request::Revision
        | Request::Usage
        | Request::LegacyRecordingBytes
        | Request::LegacyRecordingBytesUncached => {}
        Request::Move(id)
        | Request::EnsureRemovable(id)
        | Request::FindMove(id)
        | Request::ImageRetirement(id)
        | Request::PendingImage(id)
        | Request::ImagePressure(id)
        | Request::BindingLimits(id)
        | Request::EmptyImageAbandoned(id)
        | Request::ImageRetirementAcknowledged(id) => identifier(id)?,
        Request::Archive(id) => identifier(id)?,
        Request::RetireExport(id) => {
            export_cleanup::validate_id(id)?;
        }
        Request::ExportCleanup(action) => action.validate()?,
        Request::RecordingRetention(action) => action.validate()?,
        Request::RecordingRecovery(action) => action.validate()?,
        Request::CompleteArchive { id, source } => {
            identifier(id)?;
            identifier(&source.object.id)?;
            anyhow::ensure!(source.revision > 0, "invalid archive source revision");
        }
        Request::Moves(page) | Request::PendingMoves(page) => {
            anyhow::ensure!((1..=64).contains(&page.limit), "invalid move page size");
            if let Some(after) = &page.after {
                identifier(after)?;
            }
        }
        Request::AdvanceMove(step) => validate_step(step)?,
        Request::BeginMove(intent) => validate_move(intent)?,
        Request::Materialize(materialized) => {
            identifier(&materialized.operation)?;
            identifier(&materialized.file_identity)?;
            to_i64(materialized.bytes, "materialized bytes")?;
        }
        Request::Grow(growth) => {
            identifier(&growth.operation)?;
            anyhow::ensure!(growth.bytes > 0, "invalid allocation growth");
            to_i64(growth.bytes, "allocation growth")?;
            identifier(&growth.capacity.filesystem)?;
            identifier(&growth.capacity.root_identity)?;
            to_i64(
                growth.capacity.available_bytes,
                "filesystem available bytes",
            )?;
        }
        Request::Publish(publication) | Request::Finalize(publication) => {
            validate_publication(publication)?;
        }
        Request::ImageAbandoned(evidence) | Request::ImageRetired(evidence) => {
            identifier(&evidence.operation)?;
            identifier(&evidence.file_identity)?;
            to_i64(evidence.bytes, "retired image bytes")?;
        }
        Request::Lookup(object) | Request::ObjectSource(object) => identifier(&object.id)?,
        Request::Objects(page) => page.validate()?,
        Request::CommitImages(commit) => commit.validate()?,
        Request::Image { event, attachment } => {
            identifier(event)?;
            identifier(attachment)?;
        }
        Request::Images(pairs) => {
            anyhow::ensure!(pairs.len() <= 256, "too many image locations requested");
            for (event, attachment) in pairs {
                identifier(event)?;
                identifier(attachment)?;
            }
        }
        Request::Bind(binding) | Request::CheckBinding(binding) => validate_binding(binding)?,
        Request::SetDraining {
            volume, generation, ..
        } => {
            identifier(volume)?;
            anyhow::ensure!(*generation > 0, "invalid volume generation");
            to_i64(*generation, "volume generation")?;
        }
        Request::UpdateLimits {
            volume,
            limit_bytes,
            minimum_free_bytes,
        } => {
            identifier(volume)?;
            to_i64(*minimum_free_bytes, "volume reserve")?;
            if let Some(limit) = limit_bytes {
                anyhow::ensure!(*limit > 0, "invalid volume limit");
                to_i64(*limit, "volume limit")?;
            }
        }
        Request::Reserve(allocation) => validate_allocation(allocation)?,
        Request::ReserveArchive(allocation, intent) => {
            validate_allocation(allocation)?;
            intent.validate()?;
            anyhow::ensure!(
                allocation.object.kind == Kind::Recording
                    && allocation.object.id != intent.id
                    && allocation.operation != intent.id,
                "archive requires a recording"
            );
        }
    }
    Ok(())
}

fn validate_step(step: &moves::Step) -> anyhow::Result<()> {
    identifier(step.id())?;
    if let moves::Step::Verified(evidence) | moves::Step::Retired(evidence) = step {
        validate_publication(evidence)?;
    }
    if let moves::Step::CancellationVerified {
        evidence:
            moves::Cancellation::File {
                relative_key,
                bytes,
                file_identity,
                ..
            },
        ..
    } = step
    {
        validate_key(relative_key)?;
        identifier(file_identity)?;
        to_i64(*bytes, "cancelled copy bytes")?;
    }
    Ok(())
}

fn validate_move(intent: &moves::Intent) -> anyhow::Result<()> {
    identifier(&intent.id)?;
    identifier(&intent.object.id)?;
    anyhow::ensure!(intent.expected_revision > 0, "invalid source revision");
    to_i64(intent.expected_revision, "source revision")?;
    anyhow::ensure!(
        intent.destination.operation == intent.id
            && intent.destination.object.id == intent.id
            && intent.destination.object.kind == intent.object.kind
            && intent.object.id != intent.id,
        "invalid move destination identity"
    );
    validate_allocation(&intent.destination)
}

fn validate_binding(binding: &Binding) -> anyhow::Result<()> {
    identifier(&binding.id)?;
    identifier(&binding.filesystem)?;
    identifier(&binding.root_identity)?;
    anyhow::ensure!(binding.generation > 0, "invalid volume generation");
    to_i64(binding.generation, "volume generation")?;
    to_i64(binding.minimum_free_bytes, "volume reserve")?;
    if let Some(limit) = binding.limit_bytes {
        anyhow::ensure!(limit > 0, "invalid volume limit");
        to_i64(limit, "volume limit")?;
    }
    crate::storage::volumes::validation::comparison_root(&binding.root)?;
    Ok(())
}

fn validate_key(key: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !key.is_empty() && key.len() <= 1_024,
        "invalid object key length"
    );
    let parts: Vec<_> = key.split('/').collect();
    anyhow::ensure!(parts.len() <= 16, "object key is too deep");
    for part in parts {
        anyhow::ensure!(
            !part.is_empty()
                && part.len() <= 240
                && !part.ends_with(['.', ' '])
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            "object key is not confined"
        );
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        anyhow::ensure!(
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9')),
            "reserved object key"
        );
    }
    Ok(())
}

fn check_deadline(deadline: Instant) -> anyhow::Result<()> {
    anyhow::ensure!(Instant::now() < deadline, "volume catalog deadline expired");
    Ok(())
}

const SLOW_LOCATION_QUERY_THRESHOLD: Duration = Duration::from_millis(250);

const fn request_label(request: &Request) -> &'static str {
    match request {
        Request::Bind(_) => "bind",
        Request::CheckBinding(_) => "check_binding",
        Request::EnsureRemovable(_) => "ensure_removable",
        Request::SetDraining { .. } => "set_draining",
        Request::UpdateLimits { .. } => "update_limits",
        Request::BindingLimits(_) => "binding_limits",
        Request::Reserve(_) => "reserve",
        Request::ReserveArchive(_, _) => "reserve_archive",
        Request::Grow(_) => "grow",
        Request::BeginMove(_) => "begin_move",
        Request::Move(_) => "move",
        Request::Objects(_) => "objects",
        Request::ObjectSource(_) => "object_source",
        Request::FindMove(_) => "find_move",
        Request::Moves(_) => "moves",
        Request::PendingMoves(_) => "pending_moves",
        Request::Archive(_) => "archive",
        Request::CompleteArchive { .. } => "complete_archive",
        Request::AdvanceMove(_) => "advance_move",
        Request::Materialize(_) => "materialize",
        Request::Usage => "usage",
        Request::Publish(_) => "publish",
        Request::Finalize(_) => "finalize",
        Request::Lookup(_) => "lookup",
        Request::LegacyRecordingBytes => "legacy_recording_bytes",
        Request::LegacyRecordingBytesUncached => "legacy_recording_bytes_uncached",
        Request::Revision => "revision",
        Request::CommitImages(_) => "commit_images",
        Request::ImageRetirement(_) => "image_retirement",
        Request::ImageRetired(_) => "image_retired",
        Request::ImageAbandoned(_) => "image_abandoned",
        Request::PendingImage(_) => "pending_image",
        Request::EmptyImageAbandoned(_) => "empty_image_abandoned",
        Request::ImagePressure(_) => "image_pressure",
        Request::RetireExport(_) => "retire_export",
        Request::ExportCleanup(_) => "export_cleanup",
        Request::RecordingRetention(_) => "recording_retention",
        Request::RecordingRecovery(_) => "recording_recovery",
        Request::ImageRetirementAcknowledged(_) => "image_retirement_acknowledged",
        Request::Image { .. } => "image",
        Request::Images(_) => "images",
    }
}

fn log_slow_query(label: &'static str, started: Instant) {
    let elapsed = started.elapsed();
    if elapsed >= SLOW_LOCATION_QUERY_THRESHOLD {
        tracing::warn!(
            op = label,
            elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "slow volume catalog query"
        );
    }
}

pub(super) async fn execute_read_only(
    connection: &turso::Connection,
    request: Request,
    deadline: Instant,
) -> anyhow::Result<Option<Reply>> {
    assert!(
        request.is_read_only(),
        "read-only executor requires a read-only location request"
    );
    check_deadline(deadline)?;
    validate(&request)?;
    let label = request_label(&request);
    let started = Instant::now();
    let reply = match request {
        Request::LegacyRecordingBytes => recordings::legacy_bytes_read_only(connection)
            .await?
            .map(Reply::Bytes),
        Request::LegacyRecordingBytesUncached => Some(Reply::Bytes(
            recordings::read_snapshot_uncached(connection).await?,
        )),
        other => Some(dispatch(connection, other).await?),
    };
    log_slow_query(label, started);
    check_deadline(deadline)?;
    Ok(reply)
}

pub(super) async fn execute(
    connection: &turso::Connection,
    request: Request,
    deadline: Instant,
) -> anyhow::Result<Reply> {
    check_deadline(deadline)?;
    validate(&request)?;
    let label = request_label(&request);
    let started = Instant::now();
    if request.is_read_only() {
        let reply = dispatch(connection, request).await?;
        log_slow_query(label, started);
        check_deadline(deadline)?;
        return Ok(reply);
    }
    connection.execute_batch("BEGIN IMMEDIATE").await?;
    let result = async {
        let reply = dispatch(connection, request).await?;
        check_deadline(deadline)?;
        Ok(reply)
    }
    .await;
    log_slow_query(label, started);
    match result {
        Ok(reply) => {
            if let Err(error) = connection.execute_batch("COMMIT").await {
                rollback(connection).await?;
                return Err(error.into());
            }
            Ok(reply)
        }
        Err(error) => {
            rollback(connection).await?;
            Err(error)
        }
    }
}

async fn dispatch(connection: &turso::Connection, request: Request) -> anyhow::Result<Reply> {
    Ok(match request {
        Request::Bind(binding) => bind(connection, &binding).await?,
        Request::CheckBinding(binding) => {
            check_binding(connection, &binding).await?;
            Reply::Bound
        }
        Request::EnsureRemovable(volume) => removal::check(connection, &volume).await?,
        Request::SetDraining {
            volume,
            generation,
            draining,
        } => set_draining(connection, &volume, generation, draining).await?,
        Request::UpdateLimits {
            volume,
            limit_bytes,
            minimum_free_bytes,
        } => update_limits(connection, &volume, limit_bytes, minimum_free_bytes).await?,
        Request::BindingLimits(volume) => binding_limits(connection, &volume).await?,
        Request::Reserve(allocation) => reserve(connection, &allocation).await?,
        Request::ReserveArchive(allocation, intent) => {
            archives::reserve(connection, &allocation, &intent).await?
        }
        Request::Grow(growth) => growth::grow(connection, &growth).await?,
        Request::BeginMove(intent) => {
            Reply::Move(Box::new(archives::begin_move(connection, &intent).await?))
        }
        Request::Move(id) => Reply::Move(Box::new(moves::load(connection, &id).await?)),
        Request::Objects(page) => Reply::Objects(objects::page(connection, &page).await?),
        Request::ObjectSource(object) => {
            Reply::ObjectSource(objects::source(connection, &object).await?)
        }
        Request::FindMove(id) => Reply::OptionalMove(moves::find(connection, &id).await?),
        Request::Moves(page) => Reply::Moves(moves::page(connection, &page).await?),
        Request::PendingMoves(page) => {
            Reply::PendingMoves(archives::pending(connection, &page).await?)
        }
        Request::Archive(id) => {
            Reply::Archive(archives::load(connection, &id).await?.map(Box::new))
        }
        Request::CompleteArchive { id, source } => {
            archives::complete(connection, &id, &source).await?
        }
        Request::AdvanceMove(step) => {
            Reply::Move(Box::new(moves::advance(connection, &step).await?))
        }
        Request::Materialize(materialized) => {
            materialization::checkpoint(connection, &materialized).await?
        }
        Request::Usage => growth::usage(connection).await?,
        Request::Publish(publication) => ownership::publish(connection, &publication).await?,
        Request::Finalize(publication) => ownership::finalize(connection, &publication).await?,
        Request::Lookup(object) => ownership::lookup(connection, &object).await?,
        Request::LegacyRecordingBytes | Request::LegacyRecordingBytesUncached => {
            Reply::Bytes(recordings::legacy_bytes(connection).await?)
        }
        Request::Revision => Reply::Revision(revision(connection).await?),
        other => dispatch_media_and_retirement(connection, other).await?,
    })
}

async fn dispatch_media_and_retirement(
    connection: &turso::Connection,
    request: Request,
) -> anyhow::Result<Reply> {
    Ok(match request {
        Request::CommitImages(commit) => images::commit(connection, *commit).await?,
        Request::ImageRetirement(id) => Reply::ImageRetirement(
            images::retirement::begin(connection, &id)
                .await?
                .map(Box::new),
        ),
        Request::ImageRetired(evidence) => {
            images::retirement::complete(connection, &evidence).await?
        }
        Request::ImageAbandoned(evidence) => {
            images::retirement::abandon(connection, &evidence).await?
        }
        Request::PendingImage(id) => Reply::PendingImage(
            images::recovery::pending(connection, &id)
                .await?
                .map(Box::new),
        ),
        Request::EmptyImageAbandoned(id) => images::recovery::empty(connection, &id).await?,
        Request::ImagePressure(volume) => {
            Reply::ImagePressure(images::pressure::begin(connection, &volume).await?)
        }
        Request::RetireExport(id) => export_cleanup::retire(connection, &id).await?,
        Request::ExportCleanup(action) => export_cleanup::dispatch(connection, action).await?,
        Request::RecordingRetention(action) => recordings::dispatch(connection, action).await?,
        Request::RecordingRecovery(action) => {
            recording_recovery::dispatch(connection, action).await?
        }
        Request::ImageRetirementAcknowledged(id) => {
            images::retirement::acknowledge(connection, &id).await?
        }
        Request::Image { event, attachment } => {
            Reply::Location(images::lookup(connection, &event, &attachment).await?)
        }
        Request::Images(pairs) => {
            Reply::ImageLocations(images::lookup_batch(connection, &pairs).await?)
        }
        _ => unreachable!("handled by primary location dispatcher"),
    })
}

async fn rollback(connection: &turso::Connection) -> anyhow::Result<()> {
    if connection
        .is_autocommit()
        .map_err(|error| anyhow::Error::new(error).context(FatalTransaction))?
    {
        return Ok(());
    }
    let result = connection.execute_batch("ROLLBACK").await;
    match connection.is_autocommit() {
        Ok(true) => {}
        Ok(false) => {
            return Err(result.err().map_or_else(
                || anyhow::Error::new(FatalTransaction),
                |error| anyhow::Error::new(error).context(FatalTransaction),
            ));
        }
        Err(error) => return Err(anyhow::Error::new(error).context(FatalTransaction)),
    }
    Ok(())
}

pub(super) async fn revision(connection: &turso::Connection) -> anyhow::Result<u64> {
    let row = super::query_optional_row_cached(
        connection,
        "SELECT revision FROM storage_volume_ledger WHERE singleton = 1",
        (),
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("volume ledger missing"))?;
    to_u64(row.get::<i64>(0)?, "volume ledger revision")
}

pub(in crate::storage::catalog) async fn bump_revision(
    connection: &turso::Connection,
) -> anyhow::Result<()> {
    let count = super::execute_cached(
        connection,
        "UPDATE storage_volume_ledger SET revision = revision + 1 WHERE singleton = 1 AND revision < 9223372036854775807",
        (),
    )
    .await?;
    anyhow::ensure!(count == 1, "volume ledger revision exhausted");
    Ok(())
}

/// Checks immutable identity without installing or changing a binding.
pub(crate) async fn check_binding(
    connection: &turso::Connection,
    binding: &Binding,
) -> anyhow::Result<()> {
    validate_binding(binding)?;
    let root = binding.root.to_str().expect("validated UTF-8 root");
    let generation = to_i64(binding.generation, "volume generation")?;
    let mut rows = connection.query("SELECT generation, root, filesystem, root_identity FROM storage_volume_bindings WHERE id = ?1", [binding.id.as_str()]).await?;
    if let Some(row) = rows.next().await? {
        anyhow::ensure!(
            row.get::<i64>(0)? == generation
                && row.get::<String>(1)? == root
                && row.get::<String>(2)? == binding.filesystem
                && row.get::<String>(3)? == binding.root_identity,
            "volume identity cannot be rebound"
        );
    } else {
        let mut counts = connection
            .query("SELECT COUNT(*) FROM storage_volume_bindings", ())
            .await?;
        anyhow::ensure!(
            counts.next().await?.expect("count row").get::<i64>(0)? < MAX_BINDINGS,
            "volume binding limit reached"
        );
    }
    let mut aliases = connection.query(
        "SELECT 1 FROM storage_volume_bindings WHERE filesystem=?1 AND root_identity=?2 AND id<>?3 LIMIT 1",
        turso::params![binding.filesystem.as_str(), binding.root_identity.as_str(), binding.id.as_str()],
    ).await?;
    anyhow::ensure!(
        aliases.next().await?.is_none(),
        "volume root is already bound to another identity"
    );
    Ok(())
}

async fn bind(connection: &turso::Connection, binding: &Binding) -> anyhow::Result<Reply> {
    check_binding(connection, binding).await?;
    if !binding.id.starts_with("legacy-") {
        super::authority::install_format_barrier(connection).await?;
    }
    let root = binding.root.to_str().expect("validated UTF-8 root");
    let generation = to_i64(binding.generation, "volume generation")?;
    connection.execute("INSERT INTO storage_volume_bindings (id, generation, root, filesystem, root_identity, writable, limit_bytes, minimum_free_bytes, draining) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) ON CONFLICT(id) DO UPDATE SET writable = excluded.writable, limit_bytes = excluded.limit_bytes, minimum_free_bytes = excluded.minimum_free_bytes, draining = excluded.draining", turso::params![binding.id.clone(), generation, root, binding.filesystem.clone(), binding.root_identity.clone(), i64::from(binding.writable), binding.limit_bytes.map(|v| to_i64(v, "volume limit")).transpose()?, to_i64(binding.minimum_free_bytes, "volume reserve")?, i64::from(binding.draining)]).await?;
    bump_revision(connection).await?;
    Ok(Reply::Bound)
}

async fn update_limits(
    connection: &turso::Connection,
    volume: &str,
    limit_bytes: Option<u64>,
    minimum_free_bytes: u64,
) -> anyhow::Result<Reply> {
    let limit = limit_bytes.map(|v| to_i64(v, "volume limit")).transpose()?;
    let min_free = to_i64(minimum_free_bytes, "volume reserve")?;
    let changed = connection
        .execute(
            "UPDATE storage_volume_bindings SET limit_bytes = ?2, minimum_free_bytes = ?3 WHERE id = ?1",
            turso::params![volume, limit, min_free],
        )
        .await?;
    if changed > 0 {
        bump_revision(connection).await?;
    }
    Ok(Reply::Bound)
}

async fn binding_limits(connection: &turso::Connection, volume: &str) -> anyhow::Result<Reply> {
    let mut rows = connection
        .query(
            "SELECT limit_bytes, minimum_free_bytes FROM storage_volume_bindings WHERE id = ?1",
            [volume],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(Reply::Limits(None));
    };
    let limit = row
        .get::<Option<i64>>(0)?
        .map(|v| to_u64(v, "volume limit"))
        .transpose()?;
    let min_free = to_u64(row.get::<i64>(1)?, "volume reserve")?;
    Ok(Reply::Limits(Some((limit, min_free))))
}

async fn set_draining(
    connection: &turso::Connection,
    volume: &str,
    generation: u64,
    draining: bool,
) -> anyhow::Result<Reply> {
    let generation = to_i64(generation, "volume generation")?;
    let mut rows = connection.query(
        "SELECT operator_draining FROM storage_volume_bindings WHERE id = ?1 AND generation = ?2",
        turso::params![volume, generation],
    ).await?;
    let current = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("volume generation is not bound"))?;
    let current = current.get::<i64>(0)? != 0;
    drop(rows);
    if current != draining {
        let changed = connection.execute(
            "UPDATE storage_volume_bindings SET operator_draining = ?3 WHERE id = ?1 AND generation = ?2",
            turso::params![volume, generation, i64::from(draining)],
        ).await?;
        anyhow::ensure!(changed == 1, "volume generation changed");
        bump_revision(connection).await?;
    }
    Ok(Reply::Bound)
}

pub(super) const RESERVE_ALLOCATION_SQL: &str = "INSERT INTO storage_volume_allocations (operation, kind, object_id, volume_id, generation, relative_key, bytes, intent_bytes, state, destination_path) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, 'reserved', ?8)";

async fn reserve(connection: &turso::Connection, allocation: &Allocation) -> anyhow::Result<Reply> {
    export_cleanup::ensure_active(connection, &allocation.object).await?;
    if let Some(reply) = retry(connection, allocation).await? {
        return Ok(reply);
    }
    let capacity = &allocation.capacity;
    ensure_fresh_observation(connection, capacity, "storage allocation reservation").await?;
    let destination_path = admission(connection, allocation, true).await?;
    super::execute_cached(
        connection,
        RESERVE_ALLOCATION_SQL,
        turso::params![
            allocation.operation.clone(),
            allocation.object.kind.as_str(),
            allocation.object.id.clone(),
            allocation.volume.clone(),
            to_i64(allocation.generation, "volume generation")?,
            allocation.relative_key.clone(),
            to_i64(allocation.bytes, "allocation bytes")?,
            destination_path
        ],
    )
    .await?;
    bump_revision(connection).await?;
    Ok(Reply::Reserved {
        operation: allocation.operation.clone(),
        bytes: allocation.bytes,
    })
}

async fn retry(
    connection: &turso::Connection,
    allocation: &Allocation,
) -> anyhow::Result<Option<Reply>> {
    let Some(row) = super::query_optional_row_cached(
        connection,
        "SELECT kind, object_id, volume_id, generation, relative_key, intent_bytes, state, bytes FROM storage_volume_allocations WHERE operation = ?1",
        [allocation.operation.as_str()],
    )
    .await?
    else {
        return Ok(None);
    };
    anyhow::ensure!(
        row.get::<String>(0)? == allocation.object.kind.as_str()
            && row.get::<String>(1)? == allocation.object.id
            && row.get::<String>(2)? == allocation.volume
            && to_u64(row.get::<i64>(3)?, "volume generation")? == allocation.generation
            && row.get::<String>(4)? == allocation.relative_key
            && to_u64(row.get::<i64>(5)?, "allocation bytes")? == allocation.bytes,
        "operation ID was already used with different allocation intent"
    );
    anyhow::ensure!(
        row.get::<String>(6)? == "reserved",
        "allocation is no longer pending"
    );
    Ok(Some(Reply::Reserved {
        operation: allocation.operation.clone(),
        bytes: to_u64(row.get::<i64>(7)?, "allocation bytes")?,
    }))
}

async fn admission(
    connection: &turso::Connection,
    allocation: &Allocation,
    new_allocation: bool,
) -> anyhow::Result<String> {
    let row = super::query_optional_row_cached(
        connection,
        "SELECT generation, writable, limit_bytes, minimum_free_bytes, filesystem, root_identity, root, (draining OR operator_draining) FROM storage_volume_bindings WHERE id = ?1",
        [allocation.volume.as_str()],
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("volume is not bound"))?;
    anyhow::ensure!(
        to_u64(row.get::<i64>(0)?, "volume generation")? == allocation.generation
            && row.get::<i64>(1)? == 1,
        "volume is not writable at this generation"
    );
    anyhow::ensure!(
        !new_allocation || row.get::<i64>(7)? == 0,
        "volume is draining"
    );
    let filesystem = row.get::<String>(4)?;
    anyhow::ensure!(
        allocation.capacity.filesystem == filesystem
            && allocation.capacity.root_identity == row.get::<String>(5)?,
        "capacity observation belongs to another root"
    );
    check_admission_capacity(connection, allocation, new_allocation, &filesystem, &row).await?;
    let destination = PathBuf::from(row.get::<String>(6)?).join(&allocation.relative_key);
    Ok(destination
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .replace('\\', "/"))
}

async fn check_admission_capacity(
    connection: &turso::Connection,
    allocation: &Allocation,
    new_allocation: bool,
    filesystem: &str,
    binding_row: &turso::Row,
) -> anyhow::Result<()> {
    // ponytail: At most 37 bindings share capacity; counters avoid scanning media history.
    let total = super::query_optional_row_cached(
        connection,
        "SELECT (SELECT allocated_bytes FROM storage_volume_bindings WHERE id = ?1),
        (SELECT COALESCE(SUM(reserved_bytes), 0) FROM storage_volume_bindings WHERE filesystem = ?2)
        +(SELECT COALESCE(SUM(a.target_reserved_bytes-a.target_materialized_bytes),0) FROM archive_replicas a JOIN archive_bindings b ON b.id=a.target_id WHERE b.filesystem=?2 AND a.target_reserved_bytes>a.target_materialized_bytes),
        (SELECT pending_count FROM storage_volume_ledger WHERE singleton = 1)",
        turso::params![allocation.volume.clone(), filesystem],
    )
    .await?
    .expect("aggregate row");
    let owned = to_u64(total.get::<i64>(0)?, "volume owned bytes")?;
    let reserved = to_u64(total.get::<i64>(1)?, "filesystem reserved bytes")?;
    to_i64(
        owned
            .checked_add(allocation.bytes)
            .ok_or_else(|| anyhow::anyhow!("volume accounting overflow"))?,
        "volume allocated bytes",
    )?;
    to_i64(
        reserved
            .checked_add(allocation.bytes)
            .ok_or_else(|| anyhow::anyhow!("filesystem accounting overflow"))?,
        "filesystem reserved bytes",
    )?;
    anyhow::ensure!(
        !new_allocation || total.get::<i64>(2)? < MAX_PENDING_ALLOCATIONS,
        "pending allocation limit reached"
    );
    let minimum = to_u64(binding_row.get::<i64>(3)?, "volume reserve")?;
    anyhow::ensure!(
        allocation.bytes
            <= allocation
                .capacity
                .available_bytes
                .saturating_sub(reserved)
                .saturating_sub(minimum),
        "filesystem allocation capacity exhausted"
    );
    if let Some(limit) = binding_row.get::<Option<i64>>(2)? {
        anyhow::ensure!(
            allocation.bytes <= to_u64(limit, "volume limit")?.saturating_sub(owned),
            "volume allocation capacity exhausted"
        );
    }
    Ok(())
}

#[cfg(test)]
mod archives_tests;
#[cfg(test)]
mod drain_tests;
#[cfg(test)]
mod finalize_tests;
#[cfg(test)]
mod growth_tests;
#[cfg(test)]
mod materialization_tests;
#[cfg(test)]
mod move_recording_tests;
#[cfg(test)]
mod moves_tests;
#[cfg(test)]
mod removal_tests;
#[cfg(test)]
mod tests;

fn validate_publication(publication: &Publication) -> anyhow::Result<()> {
    identifier(&publication.operation)?;
    identifier(&publication.file_identity)?;
    anyhow::ensure!(publication.bytes > 0, "empty media publication");
    to_i64(publication.bytes, "publication bytes")?;
    Ok(())
}

fn validate_allocation(allocation: &Allocation) -> anyhow::Result<()> {
    identifier(&allocation.operation)?;
    identifier(&allocation.object.id)?;
    identifier(&allocation.volume)?;
    identifier(&allocation.capacity.filesystem)?;
    identifier(&allocation.capacity.root_identity)?;
    validate_key(&allocation.relative_key)?;
    anyhow::ensure!(
        allocation.bytes > 0 && allocation.generation > 0,
        "invalid allocation"
    );
    to_i64(allocation.bytes, "allocation bytes")?;
    to_i64(allocation.generation, "volume generation")?;
    to_i64(
        allocation.capacity.available_bytes,
        "filesystem available bytes",
    )?;
    Ok(())
}
