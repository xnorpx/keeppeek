use crate::privacy::PrivacyRegistry;
#[cfg(feature = "event-preroll-benchmark")]
#[doc(hidden)]
pub mod admission_benchmark;
mod event;
mod relocation;
mod retention;
use super::event_recording::{EventOutput, EventRecordings, EventSettings, QueuedEventFrame};
use crate::{
    cameras::CameraRecordingMode,
    config::StorageToml,
    storage::{
        catalog::RecordingCatalogHandle,
        demand::RecordingDemand,
        health::RecordingHealthRegistry,
        identity::RecordingStreamIdentity,
        long_term::LongTermStore,
        medium_term::{MediumTermWriter, PreparedFinalization, WriteProgress},
        recording_policy::{AdmissionDecision, CameraRecordingPolicy},
        safety::{
            FilesystemCapacity, StorageCleanupReason, StorageCleanupTrigger,
            StorageSafetyEvaluation, StorageSafetyHealthRegistry, StorageSafetyPolicy,
            filesystem_capacity,
        },
        segment::RecordingFrame,
        short_term::ShortTermBuffer,
    },
};
use event::{EventAdmission, EventFence, EventSourceState};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const DEMAND_INACTIVITY_GRACE: Duration = Duration::from_secs(30);
const SHORT_TERM_KEYFRAME_FALLBACK_GRACE: Duration = Duration::from_secs(16);
const MEBIBYTE_BYTES: u64 = 1_048_576;
const GIBIBYTE_BYTES: u64 = 1_073_741_824;
// This capacity absorbs short disk stalls and limits encoded camera data.
const COMMAND_CAPACITY: usize = 16_384;
const QUEUED_MEDIA_BYTES_CAPACITY: usize = 64 * 1_048_576;
const INGEST_COALESCE_BATCH_MAX: usize = 256;
const FINALIZER_QUEUE_CAPACITY: usize = 128;
const FINALIZER_FAILED_STREAMS_LIMIT: usize = 4_096;
const MAX_CLIP_INGEST_BYTES: usize = 64 * 1_048_576;

#[derive(Clone)]
pub struct StorageConfig {
    pub archive: Option<super::archive::settings::Settings>,
    pub archive_runtime: Option<super::archive::Handle>,
    pub retention: Option<super::retention::settings::Settings>,
    pub metadata: Option<crate::config::MetadataBinding>,
    pub metadata_history_path: Option<PathBuf>,
    pub named_volumes: Option<super::volumes::VolumeConfiguration>,
    pub volume_runtime: Option<Arc<super::volumes::runtime::Manager>>,
    pub volume_mover: Option<super::volumes::runtime::worker::Handle>,
    pub volume_groups: Arc<RwLock<HashMap<String, Vec<String>>>>,
    pub medium_term_path: PathBuf,
    pub long_term_path: PathBuf,
    pub recording_catalog_path: PathBuf,
    pub event_thumbnail_path: PathBuf,
    pub event_thumbnail_max_bytes: u64,
    pub short_term_duration: Duration,
    pub medium_term_duration: Duration,
    pub flush_interval: Duration,
    pub write_buffer_bytes: usize,
    pub short_term_max_bytes: usize,
    pub long_term_max_bytes: u64,
    pub minimum_free_bytes: u64,
    pub maximum_used_percent: Option<u8>,
    pub warning_free_bytes: u64,
    pub critical_free_bytes: u64,
    pub cleanup_hysteresis_bytes: u64,
    pub pre_recording_stream_max_bytes: usize,
    pub pre_recording_global_max_bytes: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self::from_toml(&StorageToml::default())
    }
}

impl StorageConfig {
    pub(crate) fn metadata_root(&self) -> anyhow::Result<super::volumes::root::Root> {
        let binding = self
            .metadata
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("metadata binding is unavailable"))?;
        let parent = self
            .recording_catalog_path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("metadata parent is unavailable"))?;
        let root = super::volumes::root::Root::open(parent)?;
        anyhow::ensure!(
            *root.identity() == binding.root_identity(),
            "metadata root changed"
        );
        Ok(root)
    }

    pub fn from_toml(toml: &StorageToml) -> Self {
        let default_root = crate::config::config_dir().join("recordings");
        let medium_term_path = Self::named_root(toml, super::volumes::VolumeRole::Active)
            .or_else(|| toml.medium_term_path.as_deref().map(PathBuf::from))
            .unwrap_or_else(|| default_root.clone());
        let long_term_path = Self::named_root(toml, super::volumes::VolumeRole::Archive)
            .or_else(|| Self::named_root(toml, super::volumes::VolumeRole::Active))
            .or_else(|| toml.long_term_path.as_deref().map(PathBuf::from))
            .unwrap_or(default_root);
        let mut recording_catalog_path = toml
            .recording_catalog_path
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| long_term_path.join("recordings.db"));
        let metadata_history_path = toml.metadata.as_ref().map(|binding| {
            let (catalog, history) = binding.paths(toml).expect("validated metadata binding");
            recording_catalog_path = catalog;
            history
        });
        let event_thumbnail_path = Self::named_root(toml, super::volumes::VolumeRole::Thumbnail)
            .or_else(|| toml.event_thumbnail_path.as_deref().map(PathBuf::from))
            .unwrap_or_else(|| long_term_path.join(".event-thumbnails"));
        Self {
            archive: toml.archive.clone(),
            archive_runtime: None,
            metadata: toml.metadata.clone(),
            retention: toml.retention.clone(),
            metadata_history_path,
            named_volumes: toml.named_volumes.clone(),
            volume_runtime: None,
            volume_mover: None,
            volume_groups: Arc::default(),
            medium_term_path,
            long_term_path,
            recording_catalog_path,
            event_thumbnail_path,
            event_thumbnail_max_bytes: toml.event_thumbnail_max_mb.saturating_mul(MEBIBYTE_BYTES),
            short_term_duration: Duration::from_secs(toml.short_term_secs),
            medium_term_duration: Duration::from_secs(toml.medium_term_secs),
            flush_interval: Duration::from_secs(toml.flush_interval_secs),
            write_buffer_bytes: toml.write_buffer_bytes,
            short_term_max_bytes: usize::try_from(toml.short_term_max_bytes)
                .expect("validated short-term memory budget fits this platform"),
            long_term_max_bytes: toml.long_term_max_gb.saturating_mul(GIBIBYTE_BYTES),
            minimum_free_bytes: toml.minimum_free_gb.saturating_mul(GIBIBYTE_BYTES),
            maximum_used_percent: toml.maximum_used_percent,
            warning_free_bytes: toml.warning_free_gb.saturating_mul(GIBIBYTE_BYTES),
            critical_free_bytes: toml.critical_free_gb.saturating_mul(GIBIBYTE_BYTES),
            cleanup_hysteresis_bytes: toml.cleanup_hysteresis_gb.saturating_mul(GIBIBYTE_BYTES),
            pre_recording_stream_max_bytes: usize::try_from(toml.pre_recording_stream_max_bytes)
                .expect("validated pre-recording stream budget fits this platform"),
            pre_recording_global_max_bytes: usize::try_from(toml.pre_recording_global_max_bytes)
                .expect("validated pre-recording global budget fits this platform"),
        }
    }

    fn named_root(toml: &StorageToml, role: super::volumes::VolumeRole) -> Option<PathBuf> {
        let configuration = toml.named_volumes.as_ref()?;
        let rule = configuration
            .placement
            .iter()
            .find(|rule| rule.role == role && rule.source.is_none() && rule.group.is_none())?;
        let id = rule.candidates.first()?;
        configuration
            .volumes
            .iter()
            .find(|volume| &volume.id == id)
            .map(|volume| volume.root.clone())
    }

    pub fn initialize_named_volumes(
        &mut self,
        catalog: RecordingCatalogHandle,
    ) -> anyhow::Result<()> {
        catalog.request_retention_settings(self.retention.as_ref())?;
        let configuration = self
            .named_volumes
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("named storage volumes are not initialized"))?;
        self.volume_runtime = Some(Arc::new(super::volumes::runtime::Manager::new(
            configuration.clone(),
            catalog,
        )?));
        Ok(())
    }

    pub(crate) const fn safety_policy(&self) -> StorageSafetyPolicy {
        StorageSafetyPolicy {
            archive_max_bytes: self.long_term_max_bytes,
            minimum_free_bytes: self.minimum_free_bytes,
            maximum_used_percent: self.maximum_used_percent,
            warning_free_bytes: self.warning_free_bytes,
            critical_free_bytes: self.critical_free_bytes,
            cleanup_hysteresis_bytes: self.cleanup_hysteresis_bytes,
        }
    }

    const fn has_safety_limits(&self) -> bool {
        self.long_term_max_bytes > 0
            || self.minimum_free_bytes > 0
            || self.maximum_used_percent.is_some()
            || self.warning_free_bytes > 0
            || self.critical_free_bytes > 0
    }

    const fn is_direct_write(&self) -> bool {
        self.short_term_duration.is_zero() && self.flush_interval.is_zero()
    }
}

const EVENT_LIVE_FLUSH_WINDOW: Duration = Duration::from_secs(30);

enum Command {
    ConfigureEventRecording {
        source: String,
        settings: EventSettings,
        fence: EventFence,
        current: Arc<RecordingConfigurationToken>,
        reply: mpsc::SyncSender<Result<(), &'static str>>,
    },
    EventInput {
        identity: RecordingStreamIdentity,
        // Keep optional history from enlarging every legacy channel slot.
        input: Box<QueuedEventFrame>,
        fence: EventFence,
        main_slot: Option<event::OptionalMainSlot>,
    },
    RecordingEvent {
        source: String,
        at: Instant,
        fence: EventFence,
    },
    ResetEventStream {
        source: String,
        fence: EventFence,
    },
    Ingest {
        identity: RecordingStreamIdentity,
        frame: RecordingFrame,
        discontinuity: bool,
    },
    IngestClip {
        identity: RecordingStreamIdentity,
        frames: Vec<RecordingFrame>,
    },
    FlushSource {
        source: String,
        live_window: Duration,
        reply: Option<mpsc::SyncSender<()>>,
    },
    FlushAll,
    Shutdown,
}

#[derive(Clone)]
struct StorageCommandSender {
    tx: mpsc::SyncSender<Command>,
    queued_media_bytes: Arc<AtomicUsize>,
    media_bytes_capacity: usize,
    command_capacity: usize,
    optional_main_slots: Arc<AtomicUsize>,
}

struct StorageCommandReceiver {
    rx: mpsc::Receiver<Command>,
    queued_media_bytes: Arc<AtomicUsize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StorageEnqueueError {
    Full,
    Disconnected,
}

fn storage_command_channel(
    command_capacity: usize,
    media_bytes_capacity: usize,
) -> (StorageCommandSender, StorageCommandReceiver) {
    let (tx, rx) = mpsc::sync_channel(command_capacity);
    let queued_media_bytes = Arc::new(AtomicUsize::new(0));
    (
        StorageCommandSender {
            tx,
            queued_media_bytes: queued_media_bytes.clone(),
            media_bytes_capacity,
            command_capacity,
            optional_main_slots: Arc::new(AtomicUsize::new(0)),
        },
        StorageCommandReceiver {
            rx,
            queued_media_bytes,
        },
    )
}

impl StorageCommandSender {
    fn reserve_media_bytes(&self, media_bytes: usize) -> Result<(), StorageEnqueueError> {
        self.queued_media_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
                queued
                    .checked_add(media_bytes)
                    .filter(|total| *total <= self.media_bytes_capacity)
            })
            .map(|_| ())
            .map_err(|_| StorageEnqueueError::Full)
    }

    fn send_with_reserved_bytes(
        &self,
        command: Command,
        media_bytes: usize,
    ) -> Result<(), StorageEnqueueError> {
        match self.tx.try_send(command) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                self.queued_media_bytes
                    .fetch_sub(media_bytes, Ordering::Relaxed);
                Err(StorageEnqueueError::Full)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.queued_media_bytes
                    .fetch_sub(media_bytes, Ordering::Relaxed);
                Err(StorageEnqueueError::Disconnected)
            }
        }
    }

    fn try_ingest(
        &self,
        identity: RecordingStreamIdentity,
        frame: RecordingFrame,
        discontinuity: bool,
    ) -> Result<(), (StorageEnqueueError, RecordingStreamIdentity)> {
        let media_bytes = frame.byte_len();
        if let Err(err) = self.reserve_media_bytes(media_bytes) {
            return Err((err, identity));
        }
        match self.tx.try_send(Command::Ingest {
            identity,
            frame,
            discontinuity,
        }) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(Command::Ingest { identity, .. })) => {
                self.queued_media_bytes
                    .fetch_sub(media_bytes, Ordering::Relaxed);
                Err((StorageEnqueueError::Full, identity))
            }
            Err(mpsc::TrySendError::Disconnected(Command::Ingest { identity, .. })) => {
                self.queued_media_bytes
                    .fetch_sub(media_bytes, Ordering::Relaxed);
                Err((StorageEnqueueError::Disconnected, identity))
            }
            Err(_) => unreachable!("try_ingest only sends Command::Ingest"),
        }
    }

    fn try_ingest_clip(
        &self,
        identity: RecordingStreamIdentity,
        frames: Vec<RecordingFrame>,
        media_bytes: usize,
    ) -> Result<(), StorageEnqueueError> {
        self.reserve_media_bytes(media_bytes)?;
        self.send_with_reserved_bytes(Command::IngestClip { identity, frames }, media_bytes)
    }

    fn send_control(&self, command: Command) {
        debug_assert!(!matches!(
            &command,
            Command::Ingest { .. } | Command::IngestClip { .. }
        ));
        let _ = self.tx.send(command);
    }
}

impl StorageCommandReceiver {
    fn recv(&self) -> Result<Command, mpsc::RecvError> {
        let command = self.rx.recv()?;
        self.release_media_bytes(&command);
        Ok(command)
    }

    fn recv_timeout(&self, timeout: Duration) -> Result<Command, mpsc::RecvTimeoutError> {
        let command = self.rx.recv_timeout(timeout)?;
        self.release_media_bytes(&command);
        Ok(command)
    }

    fn try_recv(&self) -> Result<Command, mpsc::TryRecvError> {
        let command = self.rx.try_recv()?;
        self.release_media_bytes(&command);
        Ok(command)
    }

    fn release_media_bytes(&self, command: &Command) {
        let bytes = match command {
            Command::Ingest { frame, .. } => frame.byte_len(),
            Command::IngestClip { frames, .. } => frames.iter().map(RecordingFrame::byte_len).sum(),
            _ => return,
        };
        self.queued_media_bytes.fetch_sub(bytes, Ordering::Relaxed);
    }
}
struct CameraPipeline {
    identity: RecordingStreamIdentity,
    short_term: ShortTermBuffer,
    medium_term: Option<MediumTermWriter>,
    last_flush: Instant,
    live_flush_until: Option<Instant>,
}

impl WriteProgress {
    fn report(self, health: &RecordingHealthRegistry, stream: &str) {
        if self.accepted || !self.recorded_duration.is_zero() {
            health.note_progress(stream, self.recorded_duration);
        }
        if self.keyframe_gap {
            let error = super::medium_term::keyframe_budget_error();
            health.note_failure(stream, &error.to_string());
            tracing::warn!(camera = stream, %error, "recording gap");
        }
    }
}

#[derive(Clone, Default)]
struct RecordingAdmission {
    policies: Arc<RwLock<HashMap<String, RecordingPolicy>>>,
    discontinuous_streams: Arc<Mutex<HashMap<String, (String, String)>>>,
    has_discontinuous: Arc<AtomicBool>,
    health: RecordingHealthRegistry,
    privacy: Arc<RwLock<Option<Arc<PrivacyRegistry>>>>,
    privacy_enabled: Arc<AtomicBool>,
    events: Arc<Mutex<HashMap<String, EventAdmission>>>,
    events_enabled: Arc<AtomicBool>,
}

struct RecordingPolicy {
    policy: CameraRecordingPolicy,
    current: Arc<RecordingConfigurationToken>,
}

struct RecordingConfigurationToken {
    current: AtomicBool,
    acknowledged: AtomicBool,
    // ponytail: Keep failure sticky until reconfiguration; add progress tracking for recovery.
    failed: AtomicBool,
}

impl RecordingConfigurationToken {
    const fn new() -> Self {
        Self {
            current: AtomicBool::new(true),
            acknowledged: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        }
    }

    fn is_current(&self) -> bool {
        self.current.load(Ordering::Acquire)
    }

    fn invalidate(&self) {
        self.current.store(false, Ordering::Release);
    }

    fn acknowledge(&self) {
        self.acknowledged.store(true, Ordering::Release);
    }

    fn failed(&self) -> bool {
        self.is_current()
            && self.acknowledged.load(Ordering::Acquire)
            && self.failed.load(Ordering::Acquire)
    }
}

impl RecordingPolicy {
    fn new(mode: CameraRecordingMode, event_duration: Duration) -> Self {
        Self {
            policy: CameraRecordingPolicy::new(mode, event_duration),
            current: Arc::new(RecordingConfigurationToken::new()),
        }
    }
}

impl RecordingAdmission {
    fn new(health: RecordingHealthRegistry) -> Self {
        Self {
            health,
            ..Self::default()
        }
    }

    fn set_privacy(&self, privacy: Arc<PrivacyRegistry>) {
        *self
            .privacy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(privacy);
        self.privacy_enabled.store(true, Ordering::Release);
    }

    fn configure(&self, camera_id: &str, mode: CameraRecordingMode, event_duration: Duration) {
        let mut policies = self
            .policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.clear_event_admission(camera_id);
        if let Some(previous) = policies.get(camera_id) {
            previous.current.invalidate();
        }
        policies.insert(
            camera_id.to_owned(),
            RecordingPolicy::new(mode, event_duration),
        );
    }

    fn note_event_at(&self, camera_id: &str, now: Instant) {
        let mut policies = self
            .policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(policy) = policies.get_mut(camera_id) else {
            return;
        };
        policy.policy.note_event(now);
    }

    fn allows_clip_ingest(&self, identity: &RecordingStreamIdentity) -> bool {
        if self.privacy_active(&identity.source_id) {
            return false;
        }
        if self.events_enabled.load(Ordering::Acquire) {
            let events = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = events.get(&identity.source_id) {
                return entry.allows_clip_stream(&identity.stream_id);
            }
        }
        let policies = self
            .policies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        policies
            .get(&identity.source_id)
            .is_none_or(|policy| match policy.policy.mode() {
                CameraRecordingMode::Off => false,
                CameraRecordingMode::Sub => identity.stream_id == "sub",
                CameraRecordingMode::Main => identity.stream_id == "main",
                CameraRecordingMode::Both
                | CameraRecordingMode::EventBoost
                | CameraRecordingMode::EventOnly => true,
            })
    }

    #[cfg(test)]
    fn decide_at(
        &self,
        camera_id: &str,
        stream_id: &str,
        is_video: bool,
        is_video_keyframe: bool,
        now: Instant,
    ) -> AdmissionDecision {
        let mut policies = self
            .policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let policy = policies.entry(camera_id.to_owned()).or_insert_with(|| {
            RecordingPolicy::new(CameraRecordingMode::default(), Duration::from_secs(60))
        });
        policy
            .policy
            .decide(stream_id, is_video, is_video_keyframe, now)
    }

    fn ingest_at(
        &self,
        tx: &StorageCommandSender,
        identity: RecordingStreamIdentity,
        frame: RecordingFrame,
        now: Instant,
    ) {
        self.ingest_with_hook_at(tx, identity, frame, now, || {});
    }

    fn ingest_with_hook_at(
        &self,
        tx: &StorageCommandSender,
        mut identity: RecordingStreamIdentity,
        mut frame: RecordingFrame,
        now: Instant,
        before_send: impl FnOnce(),
    ) {
        if self.privacy_active(&identity.source_id) {
            let mut discontinuous = self
                .discontinuous_streams
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            discontinuous.insert(
                identity.storage_key.clone(),
                (identity.source_id.clone(), identity.stream_id.clone()),
            );
            self.has_discontinuous.store(true, Ordering::Release);
            return;
        }
        // ponytail: Enabled control commands already serialize on the event mutex.
        if self.events_enabled.load(Ordering::Acquire) {
            let events = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = events.get(&identity.source_id) {
                self.ingest_event(tx, entry, identity, frame);
                return;
            }
        }
        // Fast-path static modes under a shared read lock without cloning source_id.
        if !self.events_enabled.load(Ordering::Acquire) {
            let policies = self
                .policies
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(policy) = policies.get(&identity.source_id)
                && let Some(decision) = policy.policy.decide_read_only(&identity.stream_id)
            {
                before_send();
                if matches!(decision, AdmissionDecision::Record) {
                    self.enqueue(tx, identity, frame);
                }
                return;
            }
        }
        let mut policies = self
            .policies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Configuration can enable a source between the early lookup and this lock.
        if self.events_enabled.load(Ordering::Acquire) {
            let events = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = events.get(&identity.source_id) {
                self.ingest_event(tx, entry, identity, frame);
                return;
            }
        }
        let (decision, boost_timestamp) =
            Self::legacy_decision(&mut policies, &identity, &frame, now);
        before_send();
        match decision {
            AdmissionDecision::Record => {
                self.enqueue(tx, identity, frame);
            }
            AdmissionDecision::RecordAs(stream_id) => {
                frame.timestamp = boost_timestamp;
                identity = identity.with_recording_stream(stream_id);
                self.enqueue(tx, identity, frame);
            }
            AdmissionDecision::Ignore => {}
        }
    }

    fn legacy_decision(
        policies: &mut HashMap<String, RecordingPolicy>,
        identity: &RecordingStreamIdentity,
        frame: &RecordingFrame,
        now: Instant,
    ) -> (AdmissionDecision, Option<Duration>) {
        if !policies.contains_key(&identity.source_id) {
            policies.insert(
                identity.source_id.clone(),
                RecordingPolicy::new(CameraRecordingMode::default(), Duration::from_secs(60)),
            );
        }
        let policy = policies
            .get_mut(&identity.source_id)
            .expect("inserted policy must exist");
        let decision = policy.policy.decide(
            &identity.stream_id,
            frame.frame.is_video(),
            frame.is_video_keyframe(),
            now,
        );
        let boost_timestamp = match decision {
            AdmissionDecision::RecordAs(_) => policy.policy.map_boost_timestamp(
                &identity.stream_id,
                frame.frame.is_video(),
                frame.received_at,
                frame.timestamp,
            ),
            AdmissionDecision::Record | AdmissionDecision::Ignore => frame.timestamp,
        };
        (decision, boost_timestamp)
    }

    fn privacy_active(&self, camera_id: &str) -> bool {
        if !self.privacy_enabled.load(Ordering::Acquire) {
            return false;
        }
        self.privacy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|privacy| {
                privacy
                    .decision(camera_id, chrono::Utc::now())
                    .map_or(true, |decision| decision.0)
            })
    }

    fn enqueue(
        &self,
        tx: &StorageCommandSender,
        identity: RecordingStreamIdentity,
        frame: RecordingFrame,
    ) {
        // Fast path: skip discontinuous_streams mutex and 3 String clones when no stream is recovering.
        if !self.has_discontinuous.load(Ordering::Acquire) {
            match tx.try_ingest(identity, frame, false) {
                Ok(()) => return,
                Err((error, identity)) => {
                    let message = match error {
                        StorageEnqueueError::Full => {
                            "recording writer queue is full; dropping frames until the next keyframe"
                        }
                        StorageEnqueueError::Disconnected => {
                            "recording writer queue is disconnected"
                        }
                    };
                    self.health.note_failure(&identity.storage_key, message);
                    let mut discontinuous = self
                        .discontinuous_streams
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    discontinuous.insert(
                        identity.storage_key.clone(),
                        (identity.source_id.clone(), identity.stream_id.clone()),
                    );
                    self.has_discontinuous.store(true, Ordering::Release);
                    return;
                }
            }
        }
        let storage_key = identity.storage_key.clone();
        let stream_identity = (identity.source_id.clone(), identity.stream_id.clone());
        let is_keyframe = frame.is_video_keyframe();
        let mut discontinuous = self
            .discontinuous_streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        discontinuous.retain(|marked_key, marked_identity| {
            marked_key == &storage_key || marked_identity != &stream_identity
        });
        let resumes_after_discontinuity = discontinuous.contains_key(&storage_key);
        if resumes_after_discontinuity && !is_keyframe {
            if discontinuous.is_empty() {
                self.has_discontinuous.store(false, Ordering::Release);
            }
            return;
        }

        match tx.try_ingest(identity, frame, resumes_after_discontinuity) {
            Ok(()) => {
                if is_keyframe {
                    discontinuous.remove(&storage_key);
                }
                if discontinuous.is_empty() {
                    self.has_discontinuous.store(false, Ordering::Release);
                }
            }
            Err((StorageEnqueueError::Full, _)) => {
                discontinuous.insert(storage_key.clone(), stream_identity);
                self.has_discontinuous.store(true, Ordering::Release);
                self.health.note_failure(
                    &storage_key,
                    "recording writer queue is full; dropping frames until the next keyframe",
                );
            }
            Err((StorageEnqueueError::Disconnected, _)) => {
                discontinuous.insert(storage_key.clone(), stream_identity);
                self.has_discontinuous.store(true, Ordering::Release);
                self.health
                    .note_failure(&storage_key, "recording writer queue is disconnected");
            }
        }
    }

    fn preferred_audio_stream(&self, camera_id: &str) -> &'static str {
        let policies = self
            .policies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        policies
            .get(camera_id)
            .map_or("sub", |entry| entry.policy.preferred_audio_stream())
    }

    fn note_writer_failure(&self, source: &str) {
        let policies = self
            .policies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(current) = policies.get(source).map(|policy| &policy.current)
            && current.is_current()
            && current.acknowledged.load(Ordering::Acquire)
        {
            current.failed.store(true, Ordering::Release);
        }
    }

    fn recording_configuration_failed(&self, source: &str) -> bool {
        let policies = self
            .policies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        policies
            .get(source)
            .is_some_and(|policy| policy.current.failed())
    }
}

#[derive(Clone)]
pub struct StorageHandle {
    tx: StorageCommandSender,
    admission: RecordingAdmission,
}

pub(crate) struct RecordingConfiguration {
    source: String,
    current: Arc<RecordingConfigurationToken>,
    handle: StorageHandle,
    reply: mpsc::Receiver<Result<(), &'static str>>,
}

#[cfg(test)]
type TestRecordingReplies = Vec<Option<Result<(), &'static str>>>;

impl StorageHandle {
    #[cfg(test)]
    pub(crate) fn with_test_queue(capacity: usize) -> (Self, impl Fn() -> usize) {
        let (tx, rx) = storage_command_channel(capacity, 4096);
        let handle = Self {
            tx,
            admission: RecordingAdmission::default(),
        };
        (handle, move || {
            (0..capacity).take_while(|_| rx.try_recv().is_ok()).count()
        })
    }

    #[cfg(test)]
    pub(crate) fn with_test_ack_queue(
        capacity: usize,
    ) -> (
        Self,
        impl Fn(TestRecordingReplies) -> usize + Send + Sync + Clone,
    ) {
        let (tx, rx) = storage_command_channel(capacity, 4096);
        let rx = Arc::new(Mutex::new(rx));
        let handle = Self {
            tx,
            admission: RecordingAdmission::default(),
        };
        (handle, move |responses| {
            let rx = rx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let count = responses.len();
            for response in responses {
                let Command::ConfigureEventRecording { reply, .. } = rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("writer test command did not arrive")
                else {
                    panic!("writer test expected a configuration command");
                };
                if let Some(response) = response {
                    let _ = reply.try_send(response);
                }
            }
            count
        })
    }

    pub fn ingest(&self, camera_id: &str, frame: RecordingFrame) {
        self.ingest_stream(RecordingStreamIdentity::legacy(camera_id), frame);
    }

    pub fn ingest_stream(&self, identity: RecordingStreamIdentity, frame: RecordingFrame) {
        self.admission
            .ingest_at(&self.tx, identity, frame, Instant::now());
    }

    /// Writes a self-contained uploaded video clip directly into its own finalized segment.
    pub fn ingest_clip_frames(
        &self,
        identity: RecordingStreamIdentity,
        frames: Vec<RecordingFrame>,
    ) -> bool {
        if frames.is_empty() {
            return false;
        }
        let mut total_bytes = 0usize;
        for frame in &frames {
            let Some(next) = total_bytes.checked_add(frame.byte_len()) else {
                return false;
            };
            total_bytes = next;
        }
        if total_bytes > MAX_CLIP_INGEST_BYTES || !self.admission.allows_clip_ingest(&identity) {
            return false;
        }
        self.tx
            .try_ingest_clip(identity, frames, total_bytes)
            .is_ok()
    }

    pub fn configure_camera_recording(
        &self,
        camera_id: &str,
        mode: CameraRecordingMode,
        event_duration: Duration,
    ) {
        self.admission.configure(camera_id, mode, event_duration);
    }

    pub fn note_camera_event(&self, camera_id: &str) {
        self.admission
            .note_event(&self.tx, camera_id, Instant::now());
    }

    pub fn flush_source_sync(&self, source: &str, timeout: Duration) -> bool {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .tx
            .try_send(Command::FlushSource {
                source: source.to_owned(),
                live_window: EVENT_LIVE_FLUSH_WINDOW,
                reply: Some(reply_tx),
            })
            .is_err()
        {
            return false;
        }
        reply_rx.recv_timeout(timeout).is_ok()
    }

    pub fn preferred_audio_stream(&self, camera_id: &str) -> &'static str {
        self.admission.preferred_audio_stream(camera_id)
    }

    pub(crate) fn recording_configuration_failed(&self, source: &str) -> bool {
        self.admission.recording_configuration_failed(source)
    }

    #[cfg(test)]
    pub(crate) fn note_test_writer_failure(&self, source: &str) {
        self.admission.note_writer_failure(source);
    }
}

pub struct StorageEngine {
    retention: Option<retention::Worker>,
    tx: StorageCommandSender,
    demand: RecordingDemand,
    admission: RecordingAdmission,
    health: RecordingHealthRegistry,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StorageEngine {
    pub fn start(config: StorageConfig) -> Self {
        Self::start_inner(config, None)
    }

    pub fn start_with_catalog(config: StorageConfig, catalog: RecordingCatalogHandle) -> Self {
        Self::start_inner(config, Some(catalog))
    }

    fn start_inner(config: StorageConfig, catalog: Option<RecordingCatalogHandle>) -> Self {
        tracing::info!(
            medium_term_path = %config.medium_term_path.display(),
            long_term_path = %config.long_term_path.display(),
            recording_catalog_path = %config.recording_catalog_path.display(),
            event_thumbnail_path = %config.event_thumbnail_path.display(),
            event_thumbnail_max_mb = config.event_thumbnail_max_bytes / MEBIBYTE_BYTES,
            short_term_secs = config.short_term_duration.as_secs(),
            medium_term_secs = config.medium_term_duration.as_secs(),
            flush_interval_secs = config.flush_interval.as_secs(),
            write_buffer_bytes = config.write_buffer_bytes,
            short_term_max_bytes = config.short_term_max_bytes,
            direct_write = config.is_direct_write(),
            long_term_max_gb = config.long_term_max_bytes / GIBIBYTE_BYTES,
            minimum_free_gb = config.minimum_free_bytes / GIBIBYTE_BYTES,
            maximum_used_percent = config.maximum_used_percent,
            warning_free_gb = config.warning_free_bytes / GIBIBYTE_BYTES,
            critical_free_gb = config.critical_free_bytes / GIBIBYTE_BYTES,
            cleanup_hysteresis_gb = config.cleanup_hysteresis_bytes / GIBIBYTE_BYTES,
            "storage engine initialized",
        );

        let health = RecordingHealthRegistry::default();
        let demand = RecordingDemand::new(DEMAND_INACTIVITY_GRACE);
        let admission = RecordingAdmission::new(health.clone());
        let retention = match retention::Worker::start(config.clone(), catalog.clone()) {
            Ok(worker) => worker,
            Err(error) => {
                health.storage().cleanup_failed(&error.to_string());
                tracing::error!(%error,"retention runtime failed to start");
                None
            }
        };
        let worker_demand = demand.clone();
        let worker_health = health.clone();
        let worker_admission = admission.clone();
        let (tx, rx) = storage_command_channel(COMMAND_CAPACITY, QUEUED_MEDIA_BYTES_CAPACITY);
        let thread = std::thread::Builder::new()
            .name("storage-writer".into())
            .spawn(move || {
                let mut worker = WriterWorker::new_with_health(
                    config,
                    worker_demand,
                    catalog,
                    worker_health,
                    worker_admission,
                );
                worker.run(rx);
            })
            .expect("failed to spawn storage writer thread");

        Self {
            tx,
            demand,
            admission,
            health,
            retention,
            thread: Some(thread),
        }
    }

    pub fn handle(&self) -> StorageHandle {
        StorageHandle {
            tx: self.tx.clone(),
            admission: self.admission.clone(),
        }
    }

    pub(crate) fn set_privacy_registry(&self, privacy: Arc<PrivacyRegistry>) {
        self.admission.set_privacy(privacy);
    }

    pub fn demand(&self) -> RecordingDemand {
        self.demand.clone()
    }

    pub(crate) fn health(&self) -> RecordingHealthRegistry {
        self.health.clone()
    }

    pub fn ingest(&self, camera_id: &str, frame: RecordingFrame) {
        self.ingest_stream(RecordingStreamIdentity::legacy(camera_id), frame);
    }

    pub fn ingest_stream(&self, identity: RecordingStreamIdentity, frame: RecordingFrame) {
        self.admission.enqueue(&self.tx, identity, frame);
    }

    pub fn flush_all(&self) {
        self.tx.send_control(Command::FlushAll);
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(worker) = self.retention.take() {
            worker.shutdown();
        }
        tracing::debug!("sending shutdown command to storage writer thread");
        self.tx.send_control(Command::Shutdown);
        if let Some(handle) = self.thread.take() {
            tracing::debug!("waiting for storage writer thread to finish");
            if let Err(panic) = handle.join() {
                tracing::error!("storage writer thread panicked: {:?}", panic);
            }
            tracing::debug!("storage writer thread finished");
        }
    }
}

impl Drop for StorageEngine {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

enum FinalizeCommand {
    Segment {
        stream: String,
        recording_id: String,
        prepared: Box<PreparedFinalization>,
        dispatch: tracing::Dispatch,
    },
    Flush(mpsc::SyncSender<()>),
    Shutdown,
}

#[derive(Clone, Copy)]
struct RelocationContext<'a> {
    config: &'a StorageConfig,
    catalog: Option<&'a RecordingCatalogHandle>,
    long_term: &'a LongTermStore,
    safety: &'a StorageSafetyHealthRegistry,
    relocator_wake: Option<&'a mpsc::SyncSender<()>>,
}

#[derive(Clone)]
struct FinalizerContext {
    config: StorageConfig,
    catalog: Option<RecordingCatalogHandle>,
    health: RecordingHealthRegistry,
    safety: StorageSafetyHealthRegistry,
    long_term: LongTermStore,
    relocator_wake: Option<mpsc::SyncSender<()>>,
}

impl FinalizerContext {
    const fn relocation(&self) -> RelocationContext<'_> {
        RelocationContext {
            config: &self.config,
            catalog: self.catalog.as_ref(),
            long_term: &self.long_term,
            safety: &self.safety,
            relocator_wake: self.relocator_wake.as_ref(),
        }
    }
}

struct SegmentFinalizer {
    tx: Option<mpsc::SyncSender<FinalizeCommand>>,
    thread: Option<std::thread::JoinHandle<()>>,
    failed_relocations: Arc<Mutex<HashSet<String>>>,
    has_failed_relocations: Arc<AtomicBool>,
}

fn record_failed_relocation(
    failed_relocations: &Mutex<HashSet<String>>,
    has_failed_relocations: &AtomicBool,
    stream: String,
) {
    let mut failed = failed_relocations
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if failed.len() < FINALIZER_FAILED_STREAMS_LIMIT || failed.contains(&stream) {
        failed.insert(stream);
        has_failed_relocations.store(true, Ordering::Release);
    }
}

impl SegmentFinalizer {
    fn start(context: FinalizerContext) -> Self {
        let (tx, rx) = mpsc::sync_channel(FINALIZER_QUEUE_CAPACITY);
        let failed_relocations = Arc::new(Mutex::new(HashSet::new()));
        let has_failed_relocations = Arc::new(AtomicBool::new(false));
        let failed_store = Arc::clone(&failed_relocations);
        let failed_flag = Arc::clone(&has_failed_relocations);
        let thread = std::thread::Builder::new()
            .name("storage-finalizer".into())
            .spawn(move || {
                while let Ok(command) = rx.recv() {
                    match command {
                        FinalizeCommand::Segment {
                            stream,
                            recording_id,
                            prepared,
                            dispatch,
                        } => {
                            let failure = tracing::dispatcher::with_default(&dispatch, || {
                                let path = match (*prepared).complete() {
                                    Ok(path) => path,
                                    Err(error) => {
                                        if let Some(mover) = &context.config.volume_mover {
                                            let _ = mover.scan();
                                        }
                                        context.health.note_failure(&stream, &error.to_string());
                                        tracing::error!(camera = stream, %error, "unable to finalize recording segment");
                                        return false;
                                    }
                                };
                                let relocation = context.relocation();
                                if let Err(error) = move_to_long_term_with(
                                    &relocation,
                                    &stream,
                                    &path,
                                    &recording_id,
                                ) {
                                    tracing::error!(camera = stream, id = %recording_id, %error, "finalized recording relocation pending");
                                    if relocation::can_scan(&context.config, context.catalog.is_some())
                                        && relocation::legacy_path(&context.config, &path)
                                    {
                                        context.health.relocation_failed(&stream);
                                        return true;
                                    }
                                    context.health.note_failure(&stream, &error.to_string());
                                }
                                false
                            });
                            if failure {
                                record_failed_relocation(&failed_store, &failed_flag, stream);
                            }
                        }
                        FinalizeCommand::Flush(reply) => {
                            let _ = reply.send(());
                        }
                        FinalizeCommand::Shutdown => break,
                    }
                }
            })
            .expect("failed to spawn storage finalizer thread");
        Self {
            tx: Some(tx),
            thread: Some(thread),
            failed_relocations,
            has_failed_relocations,
        }
    }

    fn drain(&self, block_pending: bool) -> Vec<String> {
        if block_pending && let Some(tx) = &self.tx {
            let (reply, done) = mpsc::sync_channel(1);
            if tx.send(FinalizeCommand::Flush(reply)).is_ok() {
                let _ = done.recv();
            }
        }
        if !self.has_failed_relocations.swap(false, Ordering::AcqRel) {
            return Vec::new();
        }
        let mut failed = self
            .failed_relocations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *failed).into_iter().collect()
    }
}

impl Drop for SegmentFinalizer {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(FinalizeCommand::Shutdown);
        }
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("storage finalizer thread panicked");
        }
    }
}

struct WriterWorker {
    config: StorageConfig,
    demand: RecordingDemand,
    health: RecordingHealthRegistry,
    safety: StorageSafetyHealthRegistry,
    catalog: Option<RecordingCatalogHandle>,
    pipelines: HashMap<String, CameraPipeline>,
    long_term: LongTermStore,
    relocation_scan: relocation::Scan,
    // Drop the finalizer (joining its thread) before shutting down the background relocator.
    finalizer: Option<SegmentFinalizer>,
    relocator: Option<relocation::Background>,
    admission: RecordingAdmission,
    event_recordings: Option<EventRecordings>,
    event_sources: HashMap<String, EventSourceState>,
    event_tick: Option<Instant>,
    dirty_streams: Vec<(RecordingStreamIdentity, Instant)>,
    scratch_drain: Vec<RecordingFrame>,
}

impl WriterWorker {
    #[cfg(test)]
    fn new(
        config: StorageConfig,
        demand: RecordingDemand,
        catalog: Option<RecordingCatalogHandle>,
    ) -> Self {
        let health = RecordingHealthRegistry::default();
        let admission = RecordingAdmission::new(health.clone());
        Self::new_with_health(config, demand, catalog, health, admission)
    }

    fn new_with_health(
        config: StorageConfig,
        demand: RecordingDemand,
        catalog: Option<RecordingCatalogHandle>,
        health: RecordingHealthRegistry,
        admission: RecordingAdmission,
    ) -> Self {
        let long_term =
            LongTermStore::for_recording_roots(&config.long_term_path, &config.medium_term_path);
        let safety = health.storage();
        if let Some(runtime) = &config.volume_runtime {
            runtime.attach_safety_health(safety.clone());
        }
        let relocation_scan =
            relocation::Scan::new(relocation::can_scan(&config, catalog.is_some()));
        Self {
            config,
            demand,
            health,
            safety,
            catalog,
            pipelines: HashMap::new(),
            long_term,
            relocation_scan,
            finalizer: None,
            relocator: None,
            admission,
            event_recordings: None,
            event_sources: HashMap::new(),
            event_tick: None,
            dirty_streams: Vec::new(),
            scratch_drain: Vec::new(),
        }
    }

    fn run(&mut self, rx: StorageCommandReceiver) {
        if self.relocation_scan.enabled() {
            self.relocator = Some(relocation::Background::start(
                self.config.clone(),
                self.catalog.clone(),
                self.health.clone(),
            ));
        }
        let reap_interval = Duration::from_secs(300);
        let paused_retry_interval = Duration::from_secs(15);
        let mut last_reap = Instant::now();
        let safety_enabled = self.catalog.is_some() && self.config.has_safety_limits();

        if self.catalog.is_some() {
            self.enforce_storage_limit(StorageCleanupTrigger::Startup);
        } else if self.config.has_safety_limits() {
            tracing::warn!(
                "storage safety cleanup is disabled because no recording catalog is configured"
            );
        }

        loop {
            let replay_work = self.drain_event_outputs(Instant::now());
            let periodic_interval = if self.safety.recording_paused() {
                paused_retry_interval
            } else {
                reap_interval
            };
            let timeout = if self.event_recordings.is_some() {
                Some(if replay_work == 32 {
                    Duration::ZERO
                } else {
                    Duration::from_millis(25)
                })
            } else if safety_enabled {
                Some(periodic_interval)
            } else {
                None
            };
            if let Some(worker) = &self.relocator
                && worker.take_published()
                && safety_enabled
            {
                self.enforce_storage_limit(StorageCleanupTrigger::SegmentFinalized);
            }
            let cmd = if let Some(timeout) = timeout {
                match rx.recv_timeout(timeout) {
                    Ok(cmd) => Some(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(cmd) => Some(cmd),
                    Err(_) => break,
                }
            };

            let mut pending = cmd;
            while let Some(command) = pending.take() {
                match command {
                    Command::Ingest { .. } => {
                        pending = self.handle_ingest_batch(&rx, command);
                    }
                    other => {
                        if self.handle_command(other) {
                            return;
                        }
                    }
                }
            }
            self.drain_finalizations(false);

            if safety_enabled && last_reap.elapsed() >= periodic_interval {
                last_reap = Instant::now();
                self.enforce_storage_limit(StorageCleanupTrigger::Periodic);
            }
        }
    }

    fn is_private_stream(&self, source_id: &str) -> bool {
        if !self.admission.privacy_enabled.load(Ordering::Acquire) {
            return false;
        }
        self.is_private_stream_at(source_id, chrono::Utc::now())
    }

    fn is_private_stream_at(
        &self,
        source_id: &str,
        now_utc: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        self.admission
            .privacy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|privacy| {
                privacy
                    .decision(source_id, now_utc)
                    .map_or(true, |decision| decision.0)
            })
    }

    fn ingest_allows_frame(&self, identity: &RecordingStreamIdentity) -> bool {
        if !self.safety.recording_paused() {
            return true;
        }
        match self.uses_named_storage(identity) {
            Ok(true) => true,
            Ok(false) => false,
            Err(error) => {
                self.health
                    .note_failure(&identity.storage_key, &error.to_string());
                self.admission.note_writer_failure(&identity.source_id);
                false
            }
        }
    }

    fn handle_ingest_batch(
        &mut self,
        rx: &StorageCommandReceiver,
        first: Command,
    ) -> Option<Command> {
        let mut dirty_streams = std::mem::take(&mut self.dirty_streams);
        dirty_streams.clear();
        let direct_write = self.config.is_direct_write();
        let batch_now = Instant::now();
        let mut privacy_now =
            if !direct_write && self.admission.privacy_enabled.load(Ordering::Acquire) {
                Some(chrono::Utc::now())
            } else {
                None
            };
        let mut next = Some(first);
        let mut count = 0usize;
        let mut latest_received_at: Option<Instant> = None;
        while let Some(Command::Ingest {
            identity,
            frame,
            discontinuity,
        }) = next.take()
        {
            let private = if direct_write {
                self.is_private_stream(&identity.source_id)
            } else {
                if privacy_now.is_none() && self.admission.privacy_enabled.load(Ordering::Acquire) {
                    privacy_now = Some(chrono::Utc::now());
                }
                privacy_now
                    .is_some_and(|now_utc| self.is_private_stream_at(&identity.source_id, now_utc))
            };
            if private || discontinuity {
                self.finish_stream_before_gap(&identity.storage_key);
            }
            if !private {
                if direct_write {
                    self.ingest(identity, frame);
                } else {
                    let received_at = frame.received_at;
                    latest_received_at =
                        Some(latest_received_at.map_or(received_at, |prev| prev.max(received_at)));
                    if self.ingest_buffered(&identity, frame, batch_now) {
                        // ponytail: A batch touches at most a few dozen streams; linear scan avoids a HashMap and key clone.
                        if let Some(entry) = dirty_streams
                            .iter_mut()
                            .find(|(existing, _)| existing.storage_key == identity.storage_key)
                        {
                            entry.1 = entry.1.max(received_at);
                        } else {
                            dirty_streams.push((identity, received_at));
                        }
                    }
                }
            }
            count += 1;
            if count >= INGEST_COALESCE_BATCH_MAX {
                break;
            }
            match rx.try_recv() {
                Ok(cmd @ Command::Ingest { .. }) => next = Some(cmd),
                Ok(other) => {
                    next = Some(other);
                    break;
                }
                Err(_) => break,
            }
        }
        let had_dirty = !dirty_streams.is_empty();
        for (identity, received_at) in &dirty_streams {
            self.flush_dirty_stream(&identity.storage_key, &identity.source_id, *received_at);
        }
        dirty_streams.clear();
        self.dirty_streams = dirty_streams;
        if let Some(received_at) = latest_received_at {
            let cap_now = if had_dirty { Instant::now() } else { batch_now };
            self.enforce_short_term_memory_cap(cap_now.max(received_at));
        }
        next
    }

    fn handle_command(&mut self, command: Command) -> bool {
        match command {
            Command::Ingest {
                identity,
                frame,
                discontinuity,
            } => {
                let private = self.is_private_stream(&identity.source_id);
                if private || discontinuity {
                    self.finish_stream_before_gap(&identity.storage_key);
                }
                if !private {
                    self.ingest(identity, frame);
                }
            }
            Command::IngestClip { identity, frames } => {
                if !self.is_private_stream(&identity.source_id) {
                    self.handle_ingest_clip(identity, frames);
                }
            }
            Command::FlushSource {
                source,
                live_window,
                reply,
            } => {
                self.handle_flush_source(&source, live_window);
                if let Some(reply) = reply {
                    let _ = reply.try_send(());
                }
            }
            Command::FlushAll => self.flush_all(false),
            Command::Shutdown => {
                self.stop_event_recordings();
                self.flush_all(true);
                self.finalize_all();
                return true;
            }
            command => self.handle_event_command(command),
        }
        false
    }

    fn enforce_storage_limit(&self, trigger: StorageCleanupTrigger) {
        enforce_storage_limit_with(
            &self.config,
            self.catalog.as_ref(),
            &self.long_term,
            &self.safety,
            trigger,
        );
    }

    fn finish_stream_before_gap(&mut self, storage_key: &str) {
        if !self.pipelines.contains_key(storage_key) {
            return;
        }
        if !self.config.is_direct_write() {
            self.health.note_attempt(storage_key);
            match self.flush_camera(storage_key, true) {
                Ok(progress) => progress.report(&self.health, storage_key),
                Err(error) => {
                    self.health.note_failure(storage_key, &error.to_string());
                    tracing::error!(camera = storage_key, %error, "unable to flush recording before queue gap");
                }
            }
        }

        let Some(mut pipeline) = self.pipelines.remove(storage_key) else {
            return;
        };
        let Some(writer) = pipeline.medium_term.take() else {
            return;
        };
        if let Err(error) = self.finish_segment(storage_key, writer) {
            self.health.note_failure(storage_key, &error.to_string());
            tracing::error!(camera = storage_key, %error, "unable to finalize recording before queue gap");
        }
    }

    #[cfg(test)]
    fn enforce_storage_limit_with_capacity(
        &self,
        trigger: StorageCleanupTrigger,
        capacity: FilesystemCapacity,
    ) {
        if let Err(error) = try_enforce_storage_limit_with(
            &self.config,
            self.catalog.as_ref(),
            &self.long_term,
            &self.safety,
            trigger,
            Some(capacity),
        ) {
            self.safety.cleanup_failed(&error.to_string());
        }
    }

    fn ingest(&mut self, identity: RecordingStreamIdentity, frame: RecordingFrame) {
        if self.config.is_direct_write() {
            if !self.ingest_allows_frame(&identity) {
                return;
            }
            let storage_key = identity.storage_key.clone();
            self.pipeline_for(&identity);
            self.health.note_attempt(&storage_key);
            match self.direct_write(&storage_key, frame) {
                Ok(progress) => progress.report(&self.health, &storage_key),
                Err(error) => {
                    self.health.note_failure(&storage_key, &error.to_string());
                    self.admission.note_writer_failure(&identity.source_id);
                    tracing::error!(camera = storage_key, %error, "direct write failed");
                }
            }
            return;
        }

        let received_at = frame.received_at;
        let now = Instant::now();
        let flushed = self.ingest_buffered(&identity, frame, now);
        if flushed {
            self.flush_dirty_stream(&identity.storage_key, &identity.source_id, received_at);
        }
        let cap_now = if flushed { Instant::now() } else { now };
        self.enforce_short_term_memory_cap(cap_now.max(received_at));
    }

    fn pipeline_live_flush_active(&mut self, storage_key: &str, now: Instant) -> bool {
        if self.demand.is_active(storage_key) {
            return true;
        }
        let Some(pipeline) = self.pipelines.get_mut(storage_key) else {
            return false;
        };
        let Some(until) = pipeline.live_flush_until else {
            return false;
        };
        if now < until {
            return true;
        }
        pipeline.live_flush_until = None;
        false
    }

    fn handle_flush_source(&mut self, source_id: &str, live_window: Duration) {
        let now = Instant::now();
        let until = now.checked_add(live_window).unwrap_or(now);
        let mut matching_keys = Vec::new();
        for (storage_key, pipeline) in &mut self.pipelines {
            if pipeline.identity.source_id == source_id {
                pipeline.live_flush_until = Some(
                    pipeline
                        .live_flush_until
                        .map_or(until, |prev| prev.max(until)),
                );
                matching_keys.push(storage_key.clone());
            }
        }
        for storage_key in matching_keys {
            self.flush_dirty_stream(&storage_key, source_id, now);
        }
    }

    fn ingest_buffered(
        &mut self,
        identity: &RecordingStreamIdentity,
        frame: RecordingFrame,
        now: Instant,
    ) -> bool {
        if !self.ingest_allows_frame(identity) {
            return false;
        }
        let now = now.max(frame.received_at);
        let demand_active = self.demand.is_active(&identity.storage_key);
        let flush_interval = self.config.flush_interval;
        let short_term_duration = self.config.short_term_duration;
        if let Some(pipeline) = self.pipelines.get_mut(&identity.storage_key) {
            return push_buffered_frame(
                pipeline,
                frame,
                now,
                demand_active,
                flush_interval,
                short_term_duration,
            );
        }
        let pipeline = self.pipeline_for(identity);
        push_buffered_frame(
            pipeline,
            frame,
            now,
            demand_active,
            flush_interval,
            short_term_duration,
        )
    }

    fn total_short_term_bytes(&self) -> usize {
        self.pipelines
            .values()
            .map(|pipeline| pipeline.short_term.total_bytes())
            .sum()
    }

    fn enforce_short_term_memory_cap(&mut self, clock: Instant) {
        let cap = self.config.short_term_max_bytes;
        if cap == 0 || self.config.is_direct_write() {
            return;
        }
        let max_flushes = self.pipelines.len();
        for _ in 0..max_flushes {
            let total = self.total_short_term_bytes();
            if total <= cap {
                break;
            }
            let Some((storage_key, source_id)) = self
                .pipelines
                .iter()
                .filter(|(_, pipeline)| pipeline.short_term.total_bytes() > 0)
                .max_by(|(left_key, left), (right_key, right)| {
                    left.short_term
                        .total_bytes()
                        .cmp(&right.short_term.total_bytes())
                        .then_with(|| {
                            right
                                .short_term
                                .oldest_received_at()
                                .cmp(&left.short_term.oldest_received_at())
                        })
                        .then_with(|| right_key.cmp(left_key))
                })
                .map(|(key, pipeline)| (key.clone(), pipeline.identity.source_id.clone()))
            else {
                break;
            };
            self.flush_pressure_stream(&storage_key, &source_id, clock);
            if self.total_short_term_bytes() >= total {
                break;
            }
        }
    }

    fn flush_pressure_stream(&mut self, storage_key: &str, source_id: &str, clock: Instant) {
        let mut frames = std::mem::take(&mut self.scratch_drain);
        frames.clear();
        {
            let Some(pipeline) = self.pipelines.get_mut(storage_key) else {
                self.scratch_drain = frames;
                return;
            };
            pipeline
                .short_term
                .drain_completed_gops_all_into(&mut frames);
            if frames.is_empty() {
                pipeline.short_term.drain_all_into(&mut frames);
            }
        }
        if frames.is_empty() {
            self.scratch_drain = frames;
            return;
        }
        self.health.note_short_term_pressure_flush();
        self.health.note_attempt(storage_key);
        tracing::debug!(
            camera = storage_key,
            frames = frames.len(),
            cap_bytes = self.config.short_term_max_bytes,
            "flushing short-term buffer early to honor global memory cap"
        );
        let result = self.write_drained_frames(storage_key, &mut frames, true, clock);
        frames.clear();
        self.scratch_drain = frames;
        match result {
            Ok(progress) => progress.report(&self.health, storage_key),
            Err(error) => {
                self.health.note_failure(storage_key, &error.to_string());
                self.admission.note_writer_failure(source_id);
                tracing::error!(camera = storage_key, %error, "pressure flush to medium-term failed");
            }
        }
    }

    fn flush_dirty_stream(&mut self, storage_key: &str, source_id: &str, received_at: Instant) {
        if !self.pipelines.contains_key(storage_key) {
            return;
        }
        let active = self.pipeline_live_flush_active(storage_key, Instant::now());
        self.health.note_attempt(storage_key);
        match self.flush_camera_at(storage_key, active, Instant::now().max(received_at)) {
            Ok(progress) => progress.report(&self.health, storage_key),
            Err(error) => {
                self.health.note_failure(storage_key, &error.to_string());
                self.admission.note_writer_failure(source_id);
                tracing::error!(camera = storage_key, %error, "flush to medium-term failed");
            }
        }
    }

    fn direct_write(
        &mut self,
        camera_id: &str,
        frame: RecordingFrame,
    ) -> std::io::Result<WriteProgress> {
        self.write_frame_to_pipeline(camera_id, frame, false, false)
    }

    fn handle_ingest_clip(
        &mut self,
        identity: RecordingStreamIdentity,
        frames: Vec<RecordingFrame>,
    ) {
        if !self.ingest_allows_frame(&identity) {
            return;
        }
        let storage_key = identity.storage_key.clone();
        self.health.note_attempt(&storage_key);
        let mut writer: Option<MediumTermWriter> = None;
        let mut progress = WriteProgress::default();
        let mut first_error = None;
        for frame in frames {
            match self.append_clip_frame(&identity, &mut writer, frame) {
                Ok(written) => {
                    progress.accepted |= written.accepted;
                    progress.recorded_duration = progress
                        .recorded_duration
                        .saturating_add(written.recorded_duration);
                    progress.keyframe_gap |= written.keyframe_gap;
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                    break;
                }
            }
        }
        if let Some(mut active) = writer.take() {
            active.set_catalog_batching(false);
            if let Err(error) = self.finish_segment(&storage_key, active) {
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            self.health.note_failure(&storage_key, &error.to_string());
            self.admission.note_writer_failure(&identity.source_id);
            tracing::error!(camera = %storage_key, %error, "clip ingest failed");
        } else {
            progress.report(&self.health, &storage_key);
        }
    }

    fn append_clip_frame(
        &mut self,
        identity: &RecordingStreamIdentity,
        writer: &mut Option<MediumTermWriter>,
        frame: RecordingFrame,
    ) -> std::io::Result<WriteProgress> {
        if frame.is_video_keyframe()
            && let Some(active) = writer.as_mut()
        {
            active.set_catalog_batching(true);
            let activated = active.activate_for_rotation()?;
            if !activated.is_zero() {
                self.health.note_progress(&identity.storage_key, activated);
            }
            if active.needs_rotation(frame.received_at, self.config.medium_term_duration) {
                let old = writer.take().unwrap();
                self.finish_segment(&identity.storage_key, old)?;
            }
        }
        if writer.is_none() {
            if !frame.is_video_keyframe() {
                return Ok(WriteProgress::default());
            }
            let mut created = create_medium_term_writer(
                &self.config,
                self.catalog.as_ref(),
                identity,
                frame.received_at,
                self.safety.recording_paused(),
            )?;
            created.set_catalog_batching(true);
            *writer = Some(created);
        }
        let active = writer.as_mut().unwrap();
        let result = active.append_bounded(frame);
        if result.is_err() && active.is_broken() {
            *writer = None;
        }
        result
    }

    fn uses_named_storage(&self, identity: &RecordingStreamIdentity) -> anyhow::Result<bool> {
        if let Some(writer) = self
            .pipelines
            .get(&identity.storage_key)
            .and_then(|pipeline| pipeline.medium_term.as_ref())
        {
            return Ok(writer.is_named());
        }
        let Some(manager) = &self.config.volume_runtime else {
            return Ok(false);
        };
        let registry = self
            .config
            .volume_groups
            .read()
            .map_err(|_| anyhow::anyhow!("volume group registry unavailable"))?;
        let groups = registry
            .get(&identity.source_id)
            .map_or(&[][..], Vec::as_slice);
        let groups = groups.iter().map(String::as_str).collect::<Vec<_>>();
        manager.uses_named_policy(
            super::volumes::VolumeRole::Active,
            &identity.source_id,
            &groups,
        )
    }

    fn write_frame_to_pipeline(
        &mut self,
        camera_id: &str,
        frame: RecordingFrame,
        received_clock: bool,
        batch_catalog: bool,
    ) -> std::io::Result<WriteProgress> {
        if frame.is_video_keyframe()
            && let Some(pipeline) = self.pipelines.get_mut(camera_id)
            && let Some(writer) = &mut pipeline.medium_term
        {
            writer.set_catalog_batching(batch_catalog);
            // Audio codec discovery may still buffer the initial GOP.
            let activated = match writer.activate_for_rotation() {
                Ok(activated) => activated,
                Err(error) => {
                    self.clear_broken_writer(camera_id);
                    return Err(error);
                }
            };
            if !activated.is_zero() {
                self.health.note_progress(camera_id, activated);
            }
            if writer.needs_rotation(frame.received_at, self.config.medium_term_duration) {
                let old = pipeline.medium_term.take().unwrap();
                let recording_id = old.recording_id().to_owned();
                tracing::debug!(
                    camera = camera_id,
                    recording_id = %recording_id,
                    "rotating recording segment at keyframe boundary",
                );
                self.finish_segment(camera_id, old)?;
            }
        }

        let pipeline = self.pipelines.get_mut(camera_id).unwrap();
        if pipeline.medium_term.is_none() {
            if !frame.is_video_keyframe() {
                return Ok(WriteProgress::default());
            }
            let started_at = frame.received_at;
            let writer = create_medium_term_writer(
                &self.config,
                self.catalog.as_ref(),
                &pipeline.identity,
                started_at,
                self.safety.recording_paused(),
            )?;
            tracing::info!(
                camera = camera_id,
                path = %writer.active_path().display(),
                "new recording segment started",
            );
            pipeline.medium_term = Some(writer);
        }

        let result = {
            let writer = pipeline.medium_term.as_mut().unwrap();
            writer.set_catalog_batching(batch_catalog);
            if received_clock {
                writer.append_received_bounded(frame)
            } else {
                writer.append_bounded(frame)
            }
        };
        if result.is_err() {
            self.clear_broken_writer(camera_id);
        }
        result
    }

    fn clear_broken_writer(&mut self, camera_id: &str) {
        if let Some(pipeline) = self.pipelines.get_mut(camera_id)
            && pipeline
                .medium_term
                .as_ref()
                .is_some_and(MediumTermWriter::is_broken)
        {
            // ponytail: A failed ReservedFile or consumed initialization reservation cannot accept
            // further writes; clear it so the next keyframe opens a replacement segment.
            pipeline.medium_term = None;
            if let Some(mover) = &self.config.volume_mover {
                let _ = mover.scan();
            }
        }
    }

    fn flush_camera(
        &mut self,
        camera_id: &str,
        publish_all: bool,
    ) -> std::io::Result<WriteProgress> {
        self.flush_camera_at(camera_id, publish_all, Instant::now())
    }

    fn flush_camera_at(
        &mut self,
        camera_id: &str,
        publish_all: bool,
        clock: Instant,
    ) -> std::io::Result<WriteProgress> {
        let mut frames = std::mem::take(&mut self.scratch_drain);
        frames.clear();
        {
            let pipeline = self.pipelines.get_mut(camera_id).unwrap();
            if publish_all {
                pipeline.short_term.drain_all_into(&mut frames);
            } else if let Some(cutoff) = clock.checked_sub(self.config.short_term_duration) {
                if pipeline.medium_term.is_none() {
                    pipeline
                        .short_term
                        .discard_expired_leading_non_keyframes(cutoff);
                }
                pipeline
                    .short_term
                    .drain_completed_gops_before_into(cutoff, &mut frames);
                if frames.is_empty()
                    && (pipeline.medium_term.is_some()
                        || pipeline.short_term.front_is_video_keyframe())
                {
                    let fallback_age = self
                        .config
                        .short_term_duration
                        .saturating_add(self.config.flush_interval)
                        .saturating_add(SHORT_TERM_KEYFRAME_FALLBACK_GRACE);
                    if pipeline
                        .short_term
                        .oldest_received_at()
                        .is_some_and(|oldest| {
                            clock.saturating_duration_since(oldest) >= fallback_age
                        })
                    {
                        pipeline.short_term.drain_before_into(cutoff, &mut frames);
                    }
                }
            }
        }
        let result = self.write_drained_frames(camera_id, &mut frames, publish_all, clock);
        frames.clear();
        self.scratch_drain = frames;
        result
    }

    fn write_drained_frames(
        &mut self,
        camera_id: &str,
        frames: &mut Vec<RecordingFrame>,
        publish_all: bool,
        clock: Instant,
    ) -> std::io::Result<WriteProgress> {
        let had_frames = !frames.is_empty();
        // The per-frame writer skips undecodable history until its first video keyframe
        // and keeps all subsequent references, including across scheduled flushes.
        let batch_catalog = frames.len() > 1;
        let mut progress = WriteProgress::default();
        let mut first_error = None;
        for frame in frames.drain(..) {
            let written = match self.write_frame_to_pipeline(camera_id, frame, false, batch_catalog)
            {
                Ok(written) => written,
                Err(error) => {
                    // These frames have already left the buffer. Later frames can still
                    // reach an open or replacement writer after an individual write fails.
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            progress.accepted |= written.accepted;
            progress.recorded_duration = progress
                .recorded_duration
                .saturating_add(written.recorded_duration);
            progress.keyframe_gap |= written.keyframe_gap;
        }
        let has_writer = self
            .pipelines
            .get(camera_id)
            .is_some_and(|pipeline| pipeline.medium_term.is_some());
        if (publish_all
            || (had_frames && (has_writer || progress.accepted || first_error.is_some())))
            && let Some(pipeline) = self.pipelines.get_mut(camera_id)
        {
            pipeline.last_flush = clock;
        }
        if batch_catalog
            && let Some(pipeline) = self.pipelines.get_mut(camera_id)
            && let Some(writer) = &mut pipeline.medium_term
        {
            writer.set_catalog_batching(false);
            if let Err(error) = writer.flush_catalog_fragments() {
                self.clear_broken_writer(camera_id);
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            progress.report(&self.health, camera_id);
            return Err(error);
        }
        Ok(progress)
    }

    fn flush_all(&mut self, publish_all: bool) {
        let ids: Vec<String> = self.pipelines.keys().cloned().collect();
        for id in ids {
            match self.flush_camera(&id, publish_all) {
                Ok(progress) => progress.report(&self.health, &id),
                Err(error) => {
                    self.health.note_failure(&id, &error.to_string());
                    tracing::error!(camera = %id, %error, "flush failed");
                }
            }
        }
        self.drain_finalizations(publish_all);
    }

    fn finalize_all(&mut self) {
        let ids: Vec<String> = self.pipelines.keys().cloned().collect();
        for id in ids {
            if let Some(writer) = self
                .pipelines
                .get_mut(&id)
                .and_then(|p| p.medium_term.take())
                && let Err(error) = self.finish_segment(&id, writer)
            {
                tracing::error!(camera = %id, %error, "finalize failed");
            }
        }
        self.drain_finalizations(true);
    }

    fn finish_segment(&mut self, stream: &str, writer: MediumTermWriter) -> std::io::Result<()> {
        if writer.is_broken() {
            return Ok(());
        }
        let Some(prepared) = writer.prepare_finalization()? else {
            return Ok(());
        };
        self.health
            .credit_finalized_progress(stream, prepared.unreported_duration());
        let recording_id = prepared.recording_id().to_owned();
        let finalizer = self.finalizer.get_or_insert_with(|| {
            SegmentFinalizer::start(FinalizerContext {
                config: self.config.clone(),
                catalog: self.catalog.clone(),
                health: self.health.clone(),
                safety: self.safety.clone(),
                long_term: self.long_term.clone(),
                relocator_wake: self
                    .relocator
                    .as_ref()
                    .and_then(relocation::Background::waker),
            })
        });
        if let Some(tx) = &finalizer.tx {
            let dispatch = tracing::dispatcher::get_default(|dispatch| dispatch.clone());
            match tx.try_send(FinalizeCommand::Segment {
                stream: stream.to_owned(),
                recording_id: recording_id.clone(),
                prepared: Box::new(prepared),
                dispatch,
            }) {
                Ok(()) => return Ok(()),
                Err(
                    mpsc::TrySendError::Full(FinalizeCommand::Segment { prepared, .. })
                    | mpsc::TrySendError::Disconnected(FinalizeCommand::Segment { prepared, .. }),
                ) => {
                    let path = (*prepared).complete()?;
                    self.finish_relocation(stream, &path, &recording_id);
                    return Ok(());
                }
                Err(mpsc::TrySendError::Full(_) | mpsc::TrySendError::Disconnected(_)) => {
                    unreachable!("submitted FinalizeCommand::Segment");
                }
            }
        }
        let path = prepared.complete()?;
        self.finish_relocation(stream, &path, &recording_id);
        Ok(())
    }

    fn drain_finalizations(&mut self, block_pending: bool) {
        let Some(finalizer) = &self.finalizer else {
            return;
        };
        let failed = finalizer.drain(block_pending);
        if failed.is_empty() {
            return;
        }
        let now = Instant::now();
        for stream in failed {
            self.relocation_scan.fail(&stream, now);
        }
    }

    fn move_to_long_term(
        &self,
        camera_id: &str,
        path: &Path,
        recording_id: &str,
    ) -> std::io::Result<PathBuf> {
        let wake = self
            .relocator
            .as_ref()
            .and_then(relocation::Background::waker);
        let context = RelocationContext {
            config: &self.config,
            catalog: self.catalog.as_ref(),
            long_term: &self.long_term,
            safety: &self.safety,
            relocator_wake: wake.as_ref(),
        };
        move_to_long_term_with(&context, camera_id, path, recording_id)
    }

    fn pipeline_for(&mut self, identity: &RecordingStreamIdentity) -> &mut CameraPipeline {
        if !self.pipelines.contains_key(&identity.storage_key) {
            let buffer_window = self
                .config
                .short_term_duration
                .saturating_add(self.config.flush_interval);
            self.pipelines.insert(
                identity.storage_key.clone(),
                CameraPipeline {
                    identity: identity.clone(),
                    short_term: ShortTermBuffer::new(buffer_window),
                    medium_term: None,
                    last_flush: Instant::now(),
                    live_flush_until: None,
                },
            );
        }
        self.pipelines
            .get_mut(&identity.storage_key)
            .expect("inserted pipeline must exist")
    }
}

fn push_buffered_frame(
    pipeline: &mut CameraPipeline,
    frame: RecordingFrame,
    now: Instant,
    demand_active: bool,
    flush_interval: Duration,
    short_term_duration: Duration,
) -> bool {
    let live_flush_active = demand_active
        || match pipeline.live_flush_until {
            Some(until) if now < until => true,
            Some(_) => {
                pipeline.live_flush_until = None;
                false
            }
            None => false,
        };
    let _ = pipeline.short_term.push_for_recording(frame);
    if live_flush_active {
        return true;
    }
    let expired_cutoff = now.checked_sub(short_term_duration);
    if pipeline.medium_term.is_none()
        && let Some(cutoff) = expired_cutoff
    {
        // ponytail: Discard pre-keyframe expired frames in-place before waking the writer so
        // mid-GOP or keyframe-less streams never spin flush_dirty_stream and health.note_attempt.
        pipeline
            .short_term
            .discard_expired_leading_non_keyframes(cutoff);
    }
    let interval_elapsed = now.saturating_duration_since(pipeline.last_flush) >= flush_interval;
    if !interval_elapsed {
        return false;
    }
    let has_expired_gop =
        expired_cutoff.is_some_and(|cutoff| pipeline.short_term.has_complete_gop_before(cutoff));
    let keyframe_fallback_due = (pipeline.medium_term.is_some()
        || pipeline.short_term.front_is_video_keyframe())
        && pipeline
            .short_term
            .oldest_received_at()
            .is_some_and(|oldest| {
                now.saturating_duration_since(oldest)
                    >= short_term_duration
                        .saturating_add(flush_interval)
                        .saturating_add(SHORT_TERM_KEYFRAME_FALLBACK_GRACE)
            });
    has_expired_gop || keyframe_fallback_due
}

fn move_to_long_term_with(
    context: &RelocationContext<'_>,
    camera_id: &str,
    path: &Path,
    recording_id: &str,
) -> std::io::Result<PathBuf> {
    if let Some(wake) = context.relocator_wake
        && relocation::legacy_path(context.config, path)
    {
        let _ = wake.try_send(());
        return Ok(path.to_path_buf());
    }
    let destination = relocation::move_recording(
        context.config,
        context.catalog,
        camera_id,
        path,
        recording_id,
        &std::sync::atomic::AtomicBool::new(false),
    )?;
    if context.catalog.is_some() && context.config.has_safety_limits() {
        enforce_storage_limit_with(
            context.config,
            context.catalog,
            context.long_term,
            context.safety,
            StorageCleanupTrigger::SegmentFinalized,
        );
    }
    Ok(destination)
}

fn enforce_storage_limit_with(
    config: &StorageConfig,
    catalog: Option<&RecordingCatalogHandle>,
    long_term: &LongTermStore,
    safety: &StorageSafetyHealthRegistry,
    trigger: StorageCleanupTrigger,
) {
    if let Err(error) =
        try_enforce_storage_limit_with(config, catalog, long_term, safety, trigger, None)
    {
        safety.cleanup_failed(&error.to_string());
        tracing::error!(%error, ?trigger, "storage cleanup could not restore safe headroom; recording paused");
    }
}

fn cleanup_keeppeek_bytes(
    config: &StorageConfig,
    catalog: &RecordingCatalogHandle,
) -> anyhow::Result<(u64, u64)> {
    let legacy_bytes = catalog.legacy_recording_bytes()?;
    if config.volume_runtime.is_none() && config.named_volumes.is_none() {
        return Ok((legacy_bytes, legacy_bytes));
    }
    let super::catalog::locations::Reply::Usage(usage) = catalog
        .volume_location_read_only_retried(super::catalog::locations::Request::Usage, None)?
    else {
        anyhow::bail!("invalid volume usage reply");
    };
    let named_bytes = usage.iter().fold(0_u64, |total, entry| {
        total.saturating_add(entry.allocated_bytes)
    });
    Ok((legacy_bytes.saturating_add(named_bytes), legacy_bytes))
}

fn cleanup_capacity_with_legacy(
    config: &StorageConfig,
    catalog: &RecordingCatalogHandle,
    capacity: Option<FilesystemCapacity>,
) -> anyhow::Result<(FilesystemCapacity, u64)> {
    let (recording_bytes, legacy_bytes) = cleanup_keeppeek_bytes(config, catalog)?;
    let capacity = match capacity {
        Some(mut capacity) => {
            capacity.keeppeek_bytes = recording_bytes;
            capacity
        }
        None => filesystem_capacity(&config.long_term_path, recording_bytes)?,
    };
    Ok((capacity, legacy_bytes))
}

#[cfg(test)]
fn cleanup_capacity_with(
    config: &StorageConfig,
    catalog: &RecordingCatalogHandle,
    capacity: Option<FilesystemCapacity>,
) -> anyhow::Result<FilesystemCapacity> {
    cleanup_capacity_with_legacy(config, catalog, capacity).map(|(capacity, _)| capacity)
}

#[tracing::instrument(level = "trace", skip_all)]
fn try_enforce_storage_limit_with(
    config: &StorageConfig,
    catalog: Option<&RecordingCatalogHandle>,
    long_term: &LongTermStore,
    safety: &StorageSafetyHealthRegistry,
    trigger: StorageCleanupTrigger,
    capacity: Option<FilesystemCapacity>,
) -> anyhow::Result<()> {
    let catalog = catalog
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("recording catalog is unavailable for safe cleanup"))?;
    let owner = catalog.try_legacy_cleanup_owner()?;
    let injected_capacity = capacity.is_some();
    let (mut capacity, mut legacy_bytes) =
        cleanup_capacity_with_legacy(config, &catalog, capacity)?;
    let policy = config.safety_policy();
    let Some(_owner) = owner else {
        // Observe read-only capacity and pressure when retention temporarily owns cleanup.
        safety.observe(trigger, capacity, policy.evaluate(capacity));
        return Ok(());
    };
    reconcile_pending_cleanup_with(
        config,
        &catalog,
        long_term,
        safety,
        &mut capacity,
        &mut legacy_bytes,
    )?;
    let evaluation = policy.evaluate(capacity);

    safety.observe(trigger, capacity, evaluation);
    if !evaluation.cleanup_required {
        if let Some(runtime) = &config.volume_runtime {
            runtime.clear_safety_retention_target();
        }
        return Ok(());
    }

    let reason = evaluation
        .cleanup_reason
        .ok_or_else(|| anyhow::anyhow!("storage cleanup has no trigger reason"))?;
    let target_bytes = evaluation
        .cleanup_target_bytes
        .ok_or_else(|| anyhow::anyhow!("storage cleanup has no recovery target"))?;
    reclaim_legacy_headroom_with(
        config,
        &catalog,
        long_term,
        safety,
        LegacyCleanupTarget {
            trigger,
            reason,
            evaluation,
            capacity,
            legacy_bytes,
            target_bytes,
            injected_capacity,
        },
    )
}

struct LegacyCleanupTarget {
    trigger: StorageCleanupTrigger,
    reason: StorageCleanupReason,
    evaluation: StorageSafetyEvaluation,
    capacity: FilesystemCapacity,
    legacy_bytes: u64,
    target_bytes: u64,
    injected_capacity: bool,
}

fn notify_named_volume_retention(
    config: &StorageConfig,
    policy: StorageSafetyPolicy,
    target: &LegacyCleanupTarget,
) {
    let Some(runtime) = &config.volume_runtime else {
        return;
    };
    let archive_target_bytes = matches!(
        target.reason,
        StorageCleanupReason::ArchiveCap | StorageCleanupReason::Combined
    )
    .then(|| {
        policy
            .archive_max_bytes
            .saturating_sub(policy.cleanup_hysteresis_bytes)
    });
    runtime.request_safety_retention(super::volumes::runtime::SafetyRetentionTarget {
        reason: target.reason,
        recovery_free_bytes: target.evaluation.recovery_free_bytes,
        archive_target_bytes,
    });
    if let Some(mover) = &config.volume_mover {
        let _ = mover.scan();
    }
}

fn reclaim_legacy_headroom_with(
    config: &StorageConfig,
    catalog: &RecordingCatalogHandle,
    long_term: &LongTermStore,
    safety: &StorageSafetyHealthRegistry,
    mut target: LegacyCleanupTarget,
) -> anyhow::Result<()> {
    let policy = config.safety_policy();
    if config.volume_runtime.is_some()
        && target.legacy_bytes == 0
        && target.capacity.keeppeek_bytes > target.target_bytes
    {
        // Named-volume retention owns eviction. Skip recording a fake 0-byte legacy cleanup pass.
        notify_named_volume_retention(config, policy, &target);
        return Ok(());
    }
    safety.cleanup_started(target.reason);
    let mut files_removed = 0u64;
    let mut bytes_removed = 0u64;

    while target.capacity.keeppeek_bytes > target.target_bytes {
        if config.volume_runtime.is_some() && target.legacy_bytes == 0 {
            notify_named_volume_retention(config, policy, &target);
            safety.cleanup_finished(files_removed, bytes_removed);
            return Ok(());
        }
        let Some(candidate) = catalog.claim_archive_cleanup(long_term, None)? else {
            if config.volume_runtime.is_some() {
                notify_named_volume_retention(config, policy, &target);
                safety.cleanup_finished(files_removed, bytes_removed);
                return Ok(());
            }
            let held = catalog.count_retention_held_recordings().unwrap_or(0);
            safety.set_retention_block(held > 0, held);
            if held > 0 {
                anyhow::bail!(
                    "no eligible finalized recording remains to restore headroom ({held} recording(s) held by active retention policy)"
                );
            }
            anyhow::bail!("no eligible finalized recording remains to restore headroom");
        };
        safety.set_retention_block(false, 0);
        let removed =
            remove_cleanup_candidate_with(catalog, long_term, safety, &candidate, target.reason)?;
        let reclaimed = candidate.file_bytes.max(removed);
        files_removed = files_removed.saturating_add(u64::from(removed > 0));
        bytes_removed = bytes_removed.saturating_add(removed);
        target.legacy_bytes = target.legacy_bytes.saturating_sub(candidate.file_bytes);
        target.capacity.keeppeek_bytes = target.capacity.keeppeek_bytes.saturating_sub(reclaimed);
        target.capacity.available_bytes = target
            .capacity
            .available_bytes
            .saturating_add(removed)
            .min(target.capacity.total_bytes);
    }

    if !target.injected_capacity {
        target.capacity = filesystem_capacity(
            &config.long_term_path,
            cleanup_keeppeek_bytes(config, catalog)?.0,
        )?;
    }
    finish_storage_cleanup_with(
        config,
        safety,
        target.trigger,
        target.reason,
        target.capacity,
        files_removed,
        bytes_removed,
    )
}

fn finish_storage_cleanup_with(
    config: &StorageConfig,
    safety: &StorageSafetyHealthRegistry,
    trigger: StorageCleanupTrigger,
    reason: StorageCleanupReason,
    capacity: FilesystemCapacity,
    files_removed: u64,
    bytes_removed: u64,
) -> anyhow::Result<()> {
    let recovered = config.safety_policy().evaluate(capacity);
    safety.observe(trigger, capacity, recovered);
    if recovered.cleanup_required {
        anyhow::bail!("cleanup completed without restoring the configured recovery target");
    }
    safety.cleanup_finished(files_removed, bytes_removed);
    tracing::info!(
        ?trigger,
        ?reason,
        files_removed,
        bytes_removed,
        available_bytes = capacity.available_bytes,
        keeppeek_bytes = capacity.keeppeek_bytes,
        "storage cleanup restored configured headroom",
    );
    Ok(())
}

fn reconcile_pending_cleanup_with(
    config: &StorageConfig,
    catalog: &RecordingCatalogHandle,
    long_term: &LongTermStore,
    safety: &StorageSafetyHealthRegistry,
    capacity: &mut FilesystemCapacity,
    legacy_bytes: &mut u64,
) -> anyhow::Result<()> {
    if let Some(candidate) = catalog.pending_cleanup_candidate()? {
        if !long_term.contains_cleanup_path(&candidate.path, &candidate.stream_id) {
            // A previous build could claim a finalized capture before its move began.
            catalog.cancel_cleanup(&candidate.recording_id)?;
        } else if !candidate.path.exists() {
            safety.cleanup_started(StorageCleanupReason::Reconciliation);
            catalog.complete_cleanup(
                &candidate.recording_id,
                crate::storage::catalog::CatalogDeletionReason::Reconciliation,
            )?;
            capacity.keeppeek_bytes = capacity.keeppeek_bytes.saturating_sub(candidate.file_bytes);
            *legacy_bytes = legacy_bytes.saturating_sub(candidate.file_bytes);
            safety.cleanup_finished(1, candidate.file_bytes);
        } else if !candidate.retention_expiry
            && !config.safety_policy().evaluate(*capacity).cleanup_required
        {
            catalog.cancel_cleanup(&candidate.recording_id)?;
        }
    }
    Ok(())
}

fn remove_cleanup_candidate_with(
    catalog: &RecordingCatalogHandle,
    long_term: &LongTermStore,
    safety: &StorageSafetyHealthRegistry,
    candidate: &crate::storage::catalog::CatalogCleanupCandidate,
    reason: StorageCleanupReason,
) -> anyhow::Result<u64> {
    let bytes_removed = long_term.remove_catalog_recording(&candidate.path)?;
    safety.cleanup_progress(bytes_removed);
    let deletion_reason = match reason {
        StorageCleanupReason::ArchiveCap => {
            crate::storage::catalog::CatalogDeletionReason::ArchiveLimit
        }
        StorageCleanupReason::FilesystemHeadroom | StorageCleanupReason::Combined => {
            crate::storage::catalog::CatalogDeletionReason::DiskPressure
        }
        StorageCleanupReason::Reconciliation => {
            crate::storage::catalog::CatalogDeletionReason::Reconciliation
        }
    };
    catalog.complete_cleanup(&candidate.recording_id, deletion_reason)?;
    Ok(bytes_removed)
}

fn create_medium_term_writer(
    config: &StorageConfig,
    catalog: Option<&RecordingCatalogHandle>,
    identity: &RecordingStreamIdentity,
    started_at: Instant,
    legacy_paused: bool,
) -> std::io::Result<MediumTermWriter> {
    if let Some(manager) = &config.volume_runtime {
        let catalog =
            catalog.ok_or_else(|| std::io::Error::other("named writer requires a catalog"))?;
        use super::{
            catalog::locations::{Kind, Object},
            volumes::VolumeRole,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let groups = config
            .volume_groups
            .read()
            .map_err(|_| std::io::Error::other("volume group registry unavailable"))?
            .get(&identity.source_id)
            .cloned()
            .unwrap_or_default();
        let groups = groups.iter().map(String::as_str).collect::<Vec<_>>();
        if let Some(reservation) = manager
            .reserve(
                VolumeRole::Active,
                &identity.source_id,
                &groups,
                Object {
                    kind: Kind::Recording,
                    id: id.clone(),
                },
                65_536,
            )
            .map_err(std::io::Error::other)?
        {
            return MediumTermWriter::create_with_reservation(
                reservation,
                id,
                identity.clone(),
                started_at,
                config.write_buffer_bytes,
                catalog.clone(),
            );
        }
    }
    if legacy_paused {
        return Err(std::io::Error::other("legacy recording storage is paused"));
    }
    create_legacy_medium_term_writer(config, catalog, identity, started_at)
}

fn create_legacy_medium_term_writer(
    config: &StorageConfig,
    catalog: Option<&RecordingCatalogHandle>,
    identity: &RecordingStreamIdentity,
    started_at: Instant,
) -> std::io::Result<MediumTermWriter> {
    catalog.map_or_else(
        || {
            MediumTermWriter::create(
                &config.medium_term_path,
                &identity.storage_key,
                started_at,
                config.write_buffer_bytes,
            )
        },
        |catalog| {
            MediumTermWriter::create_with_catalog_identity(
                &config.medium_term_path,
                identity.clone(),
                started_at,
                config.write_buffer_bytes,
                catalog.clone(),
            )
        },
    )
}

pub struct ShortTermStats {
    pub chunks: usize,
    pub bytes: usize,
    pub duration: Duration,
}

#[cfg(test)]
mod tests {
    mod finalization;
    mod gop_recovery;
    mod metadata_rotation;
    mod named;

    use super::*;
    use crate::storage::{
        AudioCodec, AudioFrame, CatalogRecording, MediaFrame, RecordingCatalog, VideoCodec,
        VideoFrame,
        safety::{StoragePressure, StorageRecordingState},
    };
    use bytes::Bytes;
    use std::fs::File;

    #[test]
    fn optional_event_input_does_not_enlarge_legacy_channel_slots() {
        #[allow(dead_code)]
        enum LegacyCommand {
            Ingest {
                identity: RecordingStreamIdentity,
                frame: RecordingFrame,
                discontinuity: bool,
            },
            FlushAll,
            Shutdown,
        }
        let legacy = std::mem::size_of::<LegacyCommand>();
        let current = std::mem::size_of::<Command>();
        assert!(
            current <= legacy,
            "optional history enlarged every channel slot: {legacy} -> {current} bytes"
        );
    }

    pub(super) fn storage_config(name: &str) -> StorageConfig {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-output")
            .join(name);
        StorageConfig {
            archive: None,
            archive_runtime: None,
            retention: None,
            metadata: None,
            metadata_history_path: None,
            named_volumes: None,
            volume_runtime: None,
            volume_mover: None,
            volume_groups: Arc::default(),
            medium_term_path: root.clone(),
            long_term_path: root.clone(),
            recording_catalog_path: root.join("recordings.db"),
            event_thumbnail_path: root.join(".event-thumbnails"),
            event_thumbnail_max_bytes: 1_024 * 1_048_576,
            short_term_duration: Duration::from_secs(60),
            medium_term_duration: Duration::from_secs(1_800),
            flush_interval: Duration::from_secs(60),
            write_buffer_bytes: 8 * 1024,
            short_term_max_bytes: 256 * 1_048_576,
            long_term_max_bytes: 0,
            minimum_free_bytes: 0,
            maximum_used_percent: None,
            warning_free_bytes: 0,
            critical_free_bytes: 0,
            cleanup_hysteresis_bytes: 0,
            pre_recording_stream_max_bytes: 64 * 1_048_576,
            pre_recording_global_max_bytes: 256 * 1_048_576,
        }
    }

    fn insert_cleanup_recording(
        catalog: &RecordingCatalogHandle,
        id: &str,
        path: &Path,
        started_at_ms: i64,
        bytes: usize,
    ) {
        std::fs::write(path, vec![0; bytes]).unwrap();
        catalog
            .upsert_recording(CatalogRecording {
                id: id.to_owned(),
                stream_id: "front/sub".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("sub".to_owned()),
                started_at_ms,
                ended_at_ms: Some(started_at_ms + 1_000),
                path: path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: true,
            })
            .unwrap();
        catalog.update_recording_path(id, path, true).unwrap();
    }

    #[test]
    fn event_notification_and_sync_flush_drain_short_term_buffer_immediately() {
        let mut config = storage_config("event-flush-short-term-120s");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(120);
        config.flush_interval = Duration::from_secs(60);
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let catalog_handle = catalog.handle();
        let engine = StorageEngine::start_with_catalog(config, catalog_handle.clone());
        let handle = engine.handle();

        handle.configure_camera_recording(
            "front-door",
            CameraRecordingMode::EventBoost,
            Duration::from_secs(30),
        );
        let started = Instant::now();
        for offset_secs in 0..3 {
            handle.ingest_stream(
                RecordingStreamIdentity::new("front-door", "sub", "front-door"),
                key_frame(started + Duration::from_secs(offset_secs)),
            );
            handle.ingest_stream(
                RecordingStreamIdentity::new("side-door", "sub", "side-door"),
                key_frame(started + Duration::from_secs(offset_secs)),
            );
        }
        assert!(handle.flush_source_sync("idle-sync", Duration::from_secs(2)));
        assert!(
            catalog_handle
                .media_fragments_in_range("front-door/sub", 0, i64::MAX)
                .unwrap()
                .is_empty()
        );
        assert!(
            catalog_handle
                .media_fragments_in_range("side-door/sub", 0, i64::MAX)
                .unwrap()
                .is_empty()
        );

        handle.note_camera_event("front-door");
        let deadline = Instant::now() + Duration::from_secs(3);
        let front_fragments = loop {
            let fragments = catalog_handle
                .media_fragments_in_range("front-door/sub", 0, i64::MAX)
                .unwrap();
            if fragments.len() >= 2 || Instant::now() >= deadline {
                break fragments;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(
            front_fragments.len() >= 2,
            "expected note_camera_event to flush buffered GOPs immediately, got {}",
            front_fragments.len()
        );

        assert!(handle.flush_source_sync("side-door", Duration::from_secs(2)));
        let side_fragments = catalog_handle
            .media_fragments_in_range("side-door/sub", 0, i64::MAX)
            .unwrap();
        assert!(
            side_fragments.len() >= 2,
            "expected flush_source_sync to commit buffered GOPs, got {}",
            side_fragments.len()
        );

        drop(handle);
        engine.shutdown();
        drop(catalog_handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn storage_config_derives_metadata_paths_from_long_term_storage() {
        let storage = StorageConfig::from_toml(&StorageToml {
            long_term_path: Some("/archive/keeppeek".to_owned()),
            event_thumbnail_max_mb: 512,
            ..StorageToml::default()
        });

        assert_eq!(
            storage.recording_catalog_path,
            PathBuf::from("/archive/keeppeek/recordings.db")
        );
        assert_eq!(
            storage.event_thumbnail_path,
            PathBuf::from("/archive/keeppeek/.event-thumbnails")
        );
        assert_eq!(storage.event_thumbnail_max_bytes, 512 * MEBIBYTE_BYTES);
        assert_eq!(storage.long_term_max_bytes, 1_024 * GIBIBYTE_BYTES);
        assert_eq!(storage.minimum_free_bytes, 10 * GIBIBYTE_BYTES);
        assert_eq!(storage.warning_free_bytes, 20 * GIBIBYTE_BYTES);
        assert_eq!(storage.critical_free_bytes, 10 * GIBIBYTE_BYTES);
        assert_eq!(storage.cleanup_hysteresis_bytes, 5 * GIBIBYTE_BYTES);
    }

    #[test]
    fn extreme_buffer_durations_do_not_overflow_pipeline_timing() {
        let mut config = storage_config("extreme-buffer-duration");
        config.short_term_duration = Duration::MAX;
        config.flush_interval = Duration::from_secs(1);
        let mut worker =
            WriterWorker::new(config, RecordingDemand::new(DEMAND_INACTIVITY_GRACE), None);
        let identity = RecordingStreamIdentity::legacy("camera");
        worker
            .pipeline_for(&identity)
            .short_term
            .push(key_frame(Instant::now()));

        let progress = worker.flush_camera(&identity.storage_key, false).unwrap();

        assert!(!progress.accepted);
    }

    #[test]
    fn startup_cleanup_removes_only_oldest_catalog_media_to_recovery_target() {
        let mut config = storage_config("storage-safety-startup-cleanup");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".exports")).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let old = root.join("old.mp4");
        let new = root.join("new.mp4");
        let export = root.join(".exports/export.mp4");
        let unrelated = root.join("unindexed.mp4");
        insert_cleanup_recording(&handle, "old", &old, 1_000, 40);
        insert_cleanup_recording(&handle, "new", &new, 2_000, 40);
        std::fs::write(&export, vec![0; 80]).unwrap();
        std::fs::write(&unrelated, vec![0; 80]).unwrap();
        config.long_term_max_bytes = 50;
        config.cleanup_hysteresis_bytes = 10;
        let worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Startup,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 500,
                keeppeek_bytes: 0,
            },
        );

        assert!(!old.exists());
        assert!(new.exists());
        assert!(export.exists());
        assert!(unrelated.exists());
        assert_eq!(handle.stats().unwrap().recording_files, 1);
        let safety = worker.safety.snapshot();
        assert_eq!(safety.pressure, StoragePressure::Normal);
        assert_eq!(safety.recording_state, StorageRecordingState::Active);
        assert_eq!(safety.last_cleanup_files_removed, 1);
        assert_eq!(safety.last_cleanup_bytes_removed, 40);

        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capacity_cleanup_skips_unrelocated_capture_even_before_the_move_is_reserved() {
        for nested in [None, Some("capture"), Some("front")] {
            let mut config = storage_config("cleanup-unrelocated-capture");
            let fixture =
                std::env::temp_dir().join(format!("cleanup-unrelocated-{}", uuid::Uuid::new_v4()));
            let archive = fixture.join("archive");
            let medium = nested.map_or_else(
                || fixture.join("archive-capture"),
                |directory| archive.join(directory),
            );
            config.long_term_path.clone_from(&archive);
            config.medium_term_path.clone_from(&medium);
            config.recording_catalog_path = fixture.join("catalog.db");
            let relative = Path::new("front/sub/2026-08-12/12/0000000.mp4");
            let source = medium.join(relative);
            let archived = archive.join("older-archived.mp4");
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::create_dir_all(&archive).unwrap();
            let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
            let handle = catalog.handle();
            insert_cleanup_recording(&handle, "source", &source, 1_000, 40);
            insert_cleanup_recording(&handle, "archived", &archived, 2_000, 40);
            // Reproduce the orphaned claim a previous version could leave before its worker ran.
            assert_eq!(
                handle
                    .claim_cleanup_candidate()
                    .unwrap()
                    .unwrap()
                    .recording_id,
                "source"
            );
            config.long_term_max_bytes = 50;
            let mut worker = WriterWorker::new(
                config,
                RecordingDemand::new(Duration::ZERO),
                Some(handle.clone()),
            );
            assert!(worker.relocator.is_none());
            assert!(handle.next_relocation("").unwrap().is_none());
            worker.enforce_storage_limit_with_capacity(
                StorageCleanupTrigger::Periodic,
                FilesystemCapacity {
                    total_bytes: 1_000,
                    available_bytes: 500,
                    keeppeek_bytes: 0,
                },
            );
            assert!(source.exists());
            assert!(!archived.exists());
            assert!(handle.pending_cleanup_candidate().unwrap().is_none());
            assert_eq!(
                worker.safety.snapshot().recording_state,
                StorageRecordingState::Active
            );
            let relocated = relocation::move_recording(
                &worker.config,
                Some(&handle),
                "front/sub",
                &source,
                "source",
                &std::sync::atomic::AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(relocated, archive.join(relative));
            assert!(
                worker
                    .long_term
                    .contains_cleanup_path(&relocated, "front/sub")
            );
            let mut now = Instant::now();
            for _ in 0..32 {
                let Some(delay) = worker.retry_relocations(now) else {
                    break;
                };
                now += delay;
            }
            assert!(!worker.relocation_scan.take_published());
            assert!(
                worker
                    .health
                    .snapshot()
                    .streams
                    .iter()
                    .all(|entry| entry.last_error.is_none())
            );
            assert_eq!(std::fs::read(relocated).unwrap().len(), 40);
            assert!(!source.exists());
            assert_eq!(
                handle
                    .claim_archive_cleanup(&worker.long_term, None)
                    .unwrap()
                    .unwrap()
                    .recording_id,
                "source"
            );
            drop(worker);
            drop(handle);
            catalog.shutdown();
            std::fs::remove_dir_all(fixture).unwrap();
        }
    }

    #[test]
    fn cleanup_pauses_recording_when_no_eligible_media_remains() {
        let mut config = storage_config("storage-safety-protected");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let protected = root.join("protected.mp4");
        insert_cleanup_recording(&handle, "protected", &protected, 1_000, 32);
        handle.set_recording_protected("protected", true).unwrap();
        config.long_term_max_bytes = 16;
        let worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Startup,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 100,
                keeppeek_bytes: 0,
            },
        );

        assert!(protected.exists());
        let safety = worker.safety.snapshot();
        assert_eq!(safety.pressure, StoragePressure::Critical);
        assert_eq!(safety.recording_state, StorageRecordingState::Paused);
        assert!(
            safety
                .last_failure
                .as_deref()
                .is_some_and(|error| error.contains("no eligible"))
        );

        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn retention_bookmarks_skip_pinned_segments_during_capacity_cleanup_until_unpinned() {
        let mut config = storage_config("storage-safety-retention-bookmarks");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let pinned = root.join("pinned.mp4");
        let unpinned = root.join("unpinned.mp4");
        insert_cleanup_recording(&handle, "pinned", &pinned, 1_000, 32);
        insert_cleanup_recording(&handle, "unpinned", &unpinned, 2_000, 32);
        let pin = handle
            .create_retention_bookmark(
                crate::storage::catalog::retention_bookmarks::CreateRetentionBookmarkInput {
                    source_id: "front".to_owned(),
                    stream_id: None,
                    start_ms: 1_000,
                    end_ms: 1_500,
                    event_id: None,
                    label: "Keep".to_owned(),
                    note: String::new(),
                    created_by: "admin".to_owned(),
                },
            )
            .unwrap();
        assert_eq!(pin.protected_files, 1);
        assert_eq!(handle.stats().unwrap().protected_files, 1);
        config.long_term_max_bytes = 16;
        let worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Startup,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 100,
                keeppeek_bytes: 0,
            },
        );

        assert!(pinned.exists());
        assert!(!unpinned.exists());

        handle
            .delete_retention_bookmark(&pin.id, "admin", true, None)
            .unwrap();
        assert_eq!(handle.stats().unwrap().protected_files, 0);

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Startup,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 100,
                keeppeek_bytes: 0,
            },
        );
        assert!(!pinned.exists());

        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_delete_failure_is_actionable_and_capacity_recovery_resumes_recording() {
        let mut config = storage_config("storage-safety-delete-failure");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let invalid = root.join("invalid.mp4");
        std::fs::write(&invalid, vec![0; 32]).unwrap();
        handle
            .upsert_recording(CatalogRecording {
                id: "invalid".to_owned(),
                stream_id: "front/sub".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("sub".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: Some(2_000),
                path: invalid.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: true,
            })
            .unwrap();
        handle
            .update_recording_path("invalid", &invalid, true)
            .unwrap();
        std::fs::remove_file(&invalid).unwrap();
        std::fs::create_dir(&invalid).unwrap();
        config.long_term_max_bytes = 1;
        let mut worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Periodic,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 100,
                keeppeek_bytes: 0,
            },
        );
        assert_eq!(
            worker.safety.snapshot().recording_state,
            StorageRecordingState::Paused
        );

        worker.config.long_term_max_bytes = 0;
        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Periodic,
            FilesystemCapacity {
                total_bytes: 1_000,
                available_bytes: 500,
                keeppeek_bytes: 0,
            },
        );
        let recovered = worker.safety.snapshot();
        assert_eq!(recovered.pressure, StoragePressure::Normal);
        assert_eq!(recovered.recording_state, StorageRecordingState::Active);
        assert!(recovered.last_recovered_at_ms.is_some());
        assert!(handle.pending_cleanup_candidate().unwrap().is_none());

        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recording_admission_enforces_modes_and_keyframe_aligned_event_boost() {
        let admission = RecordingAdmission::default();
        let now = Instant::now();

        admission.configure("off", CameraRecordingMode::Off, Duration::from_secs(60));
        admission.configure("sub", CameraRecordingMode::Sub, Duration::from_secs(60));
        admission.configure("main", CameraRecordingMode::Main, Duration::from_secs(60));
        admission.configure("both", CameraRecordingMode::Both, Duration::from_secs(60));
        admission.configure(
            "event",
            CameraRecordingMode::EventBoost,
            Duration::from_secs(60),
        );

        assert!(matches!(
            admission.decide_at("off", "sub", true, false, now),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("off", "main", true, true, now),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("sub", "sub", true, false, now),
            AdmissionDecision::Record
        ));
        assert!(matches!(
            admission.decide_at("sub", "main", true, true, now),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("main", "main", true, false, now),
            AdmissionDecision::Record
        ));
        assert!(matches!(
            admission.decide_at("main", "sub", true, false, now),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("both", "main", true, false, now),
            AdmissionDecision::Record
        ));
        assert!(matches!(
            admission.decide_at("both", "sub", true, false, now),
            AdmissionDecision::Record
        ));
        assert!(matches!(
            admission.decide_at("event", "sub", true, false, now),
            AdmissionDecision::RecordAs("sub")
        ));
        assert!(matches!(
            admission.decide_at("event", "main", true, true, now),
            AdmissionDecision::Ignore
        ));

        admission.note_event_at("event", now);
        assert!(matches!(
            admission.decide_at("event", "main", true, false, now + Duration::from_secs(1)),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("event", "sub", true, false, now + Duration::from_secs(1)),
            AdmissionDecision::RecordAs("sub")
        ));
        assert!(matches!(
            admission.decide_at("event", "main", true, true, now + Duration::from_secs(2)),
            AdmissionDecision::RecordAs("sub")
        ));
        assert_eq!(admission.preferred_audio_stream("event"), "main");
        assert!(matches!(
            admission.decide_at("event", "sub", true, false, now + Duration::from_secs(3)),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("event", "main", false, false, now + Duration::from_secs(3)),
            AdmissionDecision::RecordAs("sub")
        ));
        admission.note_event_at("event", now + Duration::from_secs(30));
        assert!(matches!(
            admission.decide_at("event", "main", true, false, now + Duration::from_secs(89)),
            AdmissionDecision::RecordAs("sub")
        ));
        assert!(matches!(
            admission.decide_at("event", "main", true, false, now + Duration::from_secs(90)),
            AdmissionDecision::RecordAs("sub")
        ));
        admission.note_event_at("event", now + Duration::from_secs(90));
        assert!(matches!(
            admission.decide_at("event", "sub", true, true, now + Duration::from_secs(91)),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("event", "main", true, false, now + Duration::from_secs(150)),
            AdmissionDecision::RecordAs("sub")
        ));
        assert!(matches!(
            admission.decide_at("event", "sub", true, false, now + Duration::from_secs(151)),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("event", "sub", true, true, now + Duration::from_secs(152)),
            AdmissionDecision::RecordAs("sub")
        ));
        assert_eq!(admission.preferred_audio_stream("event"), "sub");
        assert!(matches!(
            admission.decide_at("event", "main", true, false, now + Duration::from_secs(153)),
            AdmissionDecision::Ignore
        ));

        admission.configure(
            "expired",
            CameraRecordingMode::EventBoost,
            Duration::from_secs(60),
        );
        admission.note_event_at("expired", now);
        assert!(matches!(
            admission.decide_at("expired", "main", true, true, now + Duration::from_secs(60)),
            AdmissionDecision::Ignore
        ));
        assert!(matches!(
            admission.decide_at("expired", "sub", true, false, now + Duration::from_secs(61)),
            AdmissionDecision::RecordAs("sub")
        ));
    }

    #[test]
    fn admission_and_enqueue_are_atomic_across_source_threads() {
        let admission = RecordingAdmission::default();
        let now = Instant::now();
        admission.configure(
            "camera",
            CameraRecordingMode::EventBoost,
            Duration::from_secs(60),
        );
        admission.note_event_at("camera", now);

        let (command_tx, command_rx) = storage_command_channel(2, usize::MAX);
        let (sub_paused_tx, sub_paused_rx) = mpsc::sync_channel(0);
        let (release_sub_tx, release_sub_rx) = mpsc::sync_channel(0);
        let sub_admission = admission.clone();
        let sub_command_tx = command_tx.clone();
        let sub_thread = std::thread::spawn(move || {
            sub_admission.ingest_with_hook_at(
                &sub_command_tx,
                RecordingStreamIdentity::new("camera", "sub", "camera"),
                inter_frame(),
                now + Duration::from_secs(1),
                || {
                    sub_paused_tx.send(()).unwrap();
                    release_sub_rx.recv().unwrap();
                },
            );
        });
        sub_paused_rx.recv().unwrap();

        let (main_started_tx, main_started_rx) = mpsc::sync_channel(0);
        let (main_admitted_tx, main_admitted_rx) = mpsc::sync_channel(1);
        let main_admission = admission;
        let main_command_tx = command_tx;
        let main_thread = std::thread::spawn(move || {
            main_started_tx.send(()).unwrap();
            main_admission.ingest_with_hook_at(
                &main_command_tx,
                RecordingStreamIdentity::new("camera", "main", "camera"),
                key_frame(now + Duration::from_secs(2)),
                now + Duration::from_secs(2),
                || main_admitted_tx.send(()).unwrap(),
            );
        });
        main_started_rx.recv().unwrap();
        let main_overtook_sub = main_admitted_rx
            .recv_timeout(Duration::from_millis(100))
            .is_ok();

        release_sub_tx.send(()).unwrap();
        sub_thread.join().unwrap();
        main_thread.join().unwrap();
        assert!(
            !main_overtook_sub,
            "main admission overtook a paused sub enqueue"
        );

        let Command::Ingest {
            identity: first_identity,
            frame: first_frame,
            ..
        } = command_rx.recv().unwrap()
        else {
            panic!("first command must ingest the admitted sub frame");
        };
        let Command::Ingest {
            identity: second_identity,
            frame: second_frame,
            ..
        } = command_rx.recv().unwrap()
        else {
            panic!("second command must ingest the switching main keyframe");
        };
        assert_eq!(first_identity.storage_key, "camera/sub");
        assert!(!first_frame.is_video_keyframe());
        assert_eq!(second_identity.storage_key, "camera/sub");
        assert!(second_frame.is_video_keyframe());
    }

    #[test]
    fn full_writer_queue_drops_until_a_keyframe_can_be_enqueued() {
        let health = RecordingHealthRegistry::default();
        let admission = RecordingAdmission::new(health.clone());
        admission.configure("camera", CameraRecordingMode::Both, Duration::from_secs(60));
        let (command_tx, command_rx) = storage_command_channel(1, usize::MAX);
        let identity = RecordingStreamIdentity::new("camera", "sub", "camera");
        let now = Instant::now();

        admission.ingest_at(&command_tx, identity.clone(), key_frame(now), now);
        admission.ingest_at(
            &command_tx,
            identity.clone(),
            inter_frame(),
            now + Duration::from_millis(1),
        );

        let snapshot = health.snapshot();
        assert_eq!(snapshot.streams.len(), 1);
        assert!(
            snapshot.streams[0]
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("queue is full"))
        );

        let Command::Ingest {
            frame,
            discontinuity,
            ..
        } = command_rx.recv().unwrap()
        else {
            panic!("first command must be the queued keyframe");
        };
        assert!(frame.is_video_keyframe());
        assert!(!discontinuity);

        admission.ingest_at(
            &command_tx,
            identity.clone(),
            inter_frame(),
            now + Duration::from_millis(2),
        );
        assert!(matches!(
            command_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        admission.ingest_at(
            &command_tx,
            identity,
            key_frame(now + Duration::from_millis(3)),
            now + Duration::from_millis(3),
        );
        let Command::Ingest {
            frame,
            discontinuity,
            ..
        } = command_rx.recv().unwrap()
        else {
            panic!("second command must be the recovery keyframe");
        };
        assert!(frame.is_video_keyframe());
        assert!(discontinuity);
    }

    #[test]
    fn storage_label_change_retires_obsolete_discontinuity_marker() {
        let admission = RecordingAdmission::default();
        admission.configure("camera", CameraRecordingMode::Both, Duration::from_secs(60));
        let (command_tx, command_rx) = storage_command_channel(1, usize::MAX);
        let old_identity = RecordingStreamIdentity::new("camera", "sub", "old-label");
        let new_identity = RecordingStreamIdentity::new("camera", "sub", "new-label");
        let now = Instant::now();

        admission.ingest_at(&command_tx, old_identity.clone(), key_frame(now), now);
        admission.ingest_at(
            &command_tx,
            old_identity,
            inter_frame(),
            now + Duration::from_millis(1),
        );
        command_rx.recv().unwrap();
        admission.ingest_at(
            &command_tx,
            new_identity,
            key_frame(now + Duration::from_millis(2)),
            now + Duration::from_millis(2),
        );

        assert!(admission.discontinuous_streams.lock().unwrap().is_empty());
    }

    #[test]
    fn writer_queue_enforces_media_byte_capacity() {
        let frame = key_frame(Instant::now());
        let (command_tx, command_rx) = storage_command_channel(1, frame.byte_len() - 1);

        let result = command_tx.try_ingest(
            RecordingStreamIdentity::new("camera", "sub", "camera"),
            frame,
            false,
        );

        assert_eq!(
            result.map_err(|(err, _)| err),
            Err(StorageEnqueueError::Full)
        );
        assert!(matches!(
            command_rx.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn writer_discontinuity_rotates_before_recovery_keyframe() {
        let mut config = storage_config("writer-queue-discontinuity");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let mut worker =
            WriterWorker::new(config, RecordingDemand::new(DEMAND_INACTIVITY_GRACE), None);
        let identity = RecordingStreamIdentity::legacy("camera");
        let now = Instant::now();
        let first = now - Duration::from_secs(10);
        worker.ingest(identity.clone(), key_frame(first));
        worker.ingest(
            identity.clone(),
            key_frame(first + Duration::from_millis(40)),
        );

        worker.finish_stream_before_gap(&identity.storage_key);

        let recovered = now - Duration::from_secs(5);
        worker.ingest(identity.clone(), key_frame(recovered));
        worker.ingest(identity, key_frame(recovered + Duration::from_millis(40)));
        worker.finalize_all();

        let recordings = LongTermStore::new(root.clone())
            .finalized_segments("camera")
            .unwrap();
        assert_eq!(recordings.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_discontinuity_before_first_queued_frame_is_safe() {
        let config = storage_config("writer-queue-first-frame-gap");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        let mut worker =
            WriterWorker::new(config, RecordingDemand::new(DEMAND_INACTIVITY_GRACE), None);

        worker.finish_stream_before_gap("camera/sub");

        assert!(worker.pipelines.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    fn inter_frame() -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at: Instant::now(),
            timestamp: None,
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H264,
                is_keyframe: false,
                width: 320,
                height: 240,
                data: vec![0; 16].into(),
            }),
        }
    }

    pub(super) fn key_frame(received_at: Instant) -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: None,
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H264,
                is_keyframe: true,
                width: 320,
                height: 240,
                data: vec![
                    0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68,
                    0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65,
                ]
                .into(),
            }),
        }
    }

    fn h265_key_frame(received_at: Instant) -> RecordingFrame {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4");
        let mut input = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (&track_id, track) = input
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(mp4::MediaType::H265))
            .unwrap();
        let decoder = track.video_decoder_config().unwrap().unwrap();
        let mp4::MediaConfig::HevcConfig(config) = track.media_config_for_description(1).unwrap()
        else {
            panic!("H.265 fixture must expose HEVC configuration");
        };
        let sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = input.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample.bytes)
            })
            .unwrap();
        let mut data = Vec::new();
        for parameter_set in [&config.vps, &config.sps, &config.pps] {
            data.extend_from_slice(&u32::try_from(parameter_set.len()).unwrap().to_be_bytes());
            data.extend_from_slice(parameter_set);
        }
        data.extend_from_slice(&sample);
        RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: None,
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H265,
                is_keyframe: true,
                width: u32::from(decoder.width),
                height: u32::from(decoder.height),
                data: Bytes::from(data),
            }),
        }
    }

    fn audio_frame(received_at: Instant) -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: None,
            frame: MediaFrame::Audio(AudioFrame {
                codec: AudioCodec::Aac,
                sample_rate: 48_000,
                raw_aac_config: None,
                duration: Duration::from_millis(20),
                data: vec![0xff, 0xf1, 0x4c, 0x40, 0, 0, 0, 0xaa].into(),
            }),
        }
    }

    #[test]
    fn event_boost_writes_sub_and_main_gops_to_one_sub_recording() {
        let mut config = storage_config("event-boost-single-recording");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let engine = StorageEngine::start(config);
        let storage = engine.handle();
        storage.configure_camera_recording(
            "camera",
            CameraRecordingMode::EventBoost,
            Duration::from_secs(60),
        );
        let started_at = Instant::now();
        for offset in [0, 40] {
            storage.ingest_stream(
                RecordingStreamIdentity::new("camera", "sub", "camera"),
                key_frame(started_at + Duration::from_millis(offset)),
            );
        }
        storage.note_camera_event("camera");
        for offset in [80, 120] {
            storage.ingest_stream(
                RecordingStreamIdentity::new("camera", "main", "camera"),
                key_frame(started_at + Duration::from_millis(offset)),
            );
        }
        engine.shutdown();

        let store = LongTermStore::new(root.clone());
        let sub_recordings = store.finalized_segments("camera/sub").unwrap();
        assert_eq!(sub_recordings.len(), 1);
        assert!(store.finalized_segments("camera/main").unwrap().is_empty());
        let reader = mp4::read_mp4(std::fs::File::open(&sub_recordings[0]).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| matches!(track.track_type(), Ok(mp4::TrackType::Video)))
            .unwrap();
        assert_eq!(video.sample_count(), 4);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn event_boost_round_trips_h264_h265_h264_with_audio_and_catalog() {
        let mut config = storage_config("event-boost-full-handoff");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let catalog_handle = catalog.handle();
        let engine = StorageEngine::start_with_catalog(config, catalog_handle.clone());
        let storage = engine.handle();
        storage.configure_camera_recording(
            "camera",
            CameraRecordingMode::EventBoost,
            Duration::from_millis(60),
        );
        let now = Instant::now();
        let ingest = |stream: &str, frame: RecordingFrame, at: Instant| {
            storage.admission.ingest_at(
                &storage.tx,
                RecordingStreamIdentity::new("camera", stream, "camera"),
                frame,
                at,
            );
        };

        ingest("sub", key_frame(now), now);
        ingest(
            "sub",
            audio_frame(now + Duration::from_millis(10)),
            now + Duration::from_millis(10),
        );
        ingest(
            "sub",
            key_frame(now + Duration::from_millis(40)),
            now + Duration::from_millis(40),
        );
        storage
            .admission
            .note_event_at("camera", now + Duration::from_millis(50));
        ingest(
            "main",
            h265_key_frame(now + Duration::from_millis(80)),
            now + Duration::from_millis(80),
        );
        ingest(
            "main",
            audio_frame(now + Duration::from_millis(90)),
            now + Duration::from_millis(90),
        );
        storage
            .admission
            .note_event_at("camera", now + Duration::from_millis(100));
        ingest(
            "main",
            h265_key_frame(now + Duration::from_millis(140)),
            now + Duration::from_millis(140),
        );
        ingest(
            "sub",
            key_frame(now + Duration::from_millis(150)),
            now + Duration::from_millis(150),
        );
        ingest(
            "main",
            h265_key_frame(now + Duration::from_millis(170)),
            now + Duration::from_millis(170),
        );
        ingest(
            "sub",
            key_frame(now + Duration::from_millis(180)),
            now + Duration::from_millis(180),
        );
        ingest(
            "sub",
            audio_frame(now + Duration::from_millis(190)),
            now + Duration::from_millis(190),
        );
        ingest(
            "sub",
            key_frame(now + Duration::from_millis(220)),
            now + Duration::from_millis(220),
        );
        engine.shutdown();

        let sub_fragments = catalog_handle
            .media_fragments_in_range("camera/sub", i64::MIN + 1, i64::MAX)
            .unwrap();
        assert_eq!(sub_fragments.len(), 7);
        assert!(
            catalog_handle
                .media_fragments_in_range("camera/main", i64::MIN + 1, i64::MAX)
                .unwrap()
                .is_empty()
        );
        let path = PathBuf::from(&sub_fragments[0].path);
        assert!(
            sub_fragments
                .iter()
                .all(|fragment| fragment.path == sub_fragments[0].path)
        );
        let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let (&video_track_id, video) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        let (&audio_track_id, audio) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Audio))
            .unwrap();
        assert_eq!(video.sample_description_count(), 2);
        assert_eq!(video.sample_count(), 7);
        assert_eq!(
            (1..=video.sample_count())
                .map(|sample_id| video.sample_description_index(sample_id).unwrap())
                .collect::<Vec<_>>(),
            vec![1, 1, 2, 2, 2, 1, 1]
        );
        assert_eq!(audio.sample_count(), 3);
        let audio_starts = (1..=audio.sample_count())
            .map(|sample_id| {
                reader
                    .read_sample(audio_track_id, sample_id)
                    .unwrap()
                    .unwrap()
                    .start_time
            })
            .collect::<Vec<_>>();
        assert!(audio_starts.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(reader.sample_count(video_track_id).unwrap(), 7);

        drop(catalog_handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_demand_drains_idle_frames_immediately() {
        const STREAM: &str = "front-door/main";
        let demand = RecordingDemand::new(Duration::ZERO);
        let mut worker = WriterWorker::new(storage_config("adaptive-demand"), demand.clone(), None);

        worker.ingest(RecordingStreamIdentity::legacy(STREAM), inter_frame());
        assert_eq!(worker.pipelines[STREAM].short_term.len(), 1);

        let guard = demand.acquire(STREAM);
        worker.ingest(RecordingStreamIdentity::legacy(STREAM), inter_frame());
        assert!(worker.pipelines[STREAM].short_term.is_empty());

        drop(guard);
        worker.ingest(RecordingStreamIdentity::legacy(STREAM), inter_frame());
        assert_eq!(worker.pipelines[STREAM].short_term.len(), 1);
    }

    #[test]
    fn direct_write_waits_for_a_server_timestamped_keyframe() {
        const STREAM: &str = "front-door/main";
        let demand = RecordingDemand::new(Duration::ZERO);
        let mut config = storage_config("direct-write-keyframe-start");
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let mut worker = WriterWorker::new(config, demand, None);

        worker.ingest(RecordingStreamIdentity::legacy(STREAM), inter_frame());

        assert!(worker.pipelines[STREAM].medium_term.is_none());
    }

    #[test]
    fn direct_write_reports_committed_session_duration() {
        const STREAM: &str = "front-door/main";
        let demand = RecordingDemand::new(Duration::ZERO);
        let mut config = storage_config("direct-write-session-duration");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let health = RecordingHealthRegistry::default();
        let admission = RecordingAdmission::new(health.clone());
        let mut worker =
            WriterWorker::new_with_health(config, demand, None, health.clone(), admission);
        let started_at = Instant::now();

        worker.ingest(
            RecordingStreamIdentity::legacy(STREAM),
            key_frame(started_at),
        );
        worker.ingest(
            RecordingStreamIdentity::legacy(STREAM),
            key_frame(started_at + Duration::from_secs(1)),
        );
        assert_eq!(health.snapshot().streams[0].recorded_duration_ms, 1_000);

        worker.ingest(
            RecordingStreamIdentity::legacy(STREAM),
            key_frame(started_at + Duration::from_secs(2)),
        );
        assert_eq!(health.snapshot().streams[0].recorded_duration_ms, 2_000);

        worker.finalize_all();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_preserves_unowned_active_files_in_both_media_roots() {
        let mut config = storage_config("unowned-active-preservation");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.medium_term_path = root.join("medium");
        std::fs::create_dir_all(&config.medium_term_path).unwrap();
        let medium_file = config.medium_term_path.join("unowned.mp4.active");
        let long_file = root.join("unrelated.active");
        std::fs::write(&medium_file, b"unowned medium media").unwrap();
        std::fs::write(&long_file, b"unowned archive data").unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let catalog_handle = catalog.handle();

        for with_catalog in [false, true] {
            let engine = if with_catalog {
                StorageEngine::start_with_catalog(config.clone(), catalog_handle.clone())
            } else {
                StorageEngine::start(config.clone())
            };
            engine.shutdown();

            assert_eq!(
                std::fs::read(&medium_file).unwrap(),
                b"unowned medium media"
            );
            assert_eq!(std::fs::read(&long_file).unwrap(), b"unowned archive data");
            assert_eq!(catalog_handle.stats().unwrap().recording_files, 0);
        }
        drop(catalog_handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_preserves_interrupted_recording_for_explicit_reconciliation() {
        let config = storage_config("stale-active-recovery");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        let active_path = root
            .join("camera")
            .join("sub")
            .join("2026-08-24")
            .join("15")
            .join("recording.mp4.active");
        std::fs::create_dir_all(active_path.parent().unwrap()).unwrap();
        std::fs::write(&active_path, b"interrupted recording").unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let catalog_handle = catalog.handle();
        catalog_handle
            .upsert_recording(CatalogRecording {
                id: "interrupted".to_owned(),
                stream_id: "camera/sub".to_owned(),
                source_id: Some("camera".to_owned()),
                logical_stream_id: Some("sub".to_owned()),
                started_at_ms: 1_000,
                ended_at_ms: None,
                path: active_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 0,
                finalized: false,
            })
            .unwrap();

        let engine = StorageEngine::start_with_catalog(config, catalog_handle.clone());
        engine.shutdown();

        assert_eq!(
            std::fs::read(&active_path).unwrap(),
            b"interrupted recording"
        );
        assert_eq!(catalog_handle.stats().unwrap().recording_files, 1);
        drop(catalog_handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn startup_preserves_active_files_behind_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let config = storage_config("stale-active-symlink-root");
        let root = config.long_term_path.clone();
        let outside = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-output/stale-active-symlink-outside");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("unrelated.mp4.active");
        std::fs::write(&victim, b"outside").unwrap();
        symlink(&outside, root.join("linked-outside")).unwrap();

        let engine = StorageEngine::start(config);
        engine.shutdown();

        assert_eq!(std::fs::read(&victim).unwrap(), b"outside");
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    fn count_insert_spans<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct InsertSpans {
            single: Arc<AtomicUsize>,
            batched: Arc<AtomicUsize>,
        }
        impl<S: tracing::Subscriber> Layer<S> for InsertSpans {
            fn on_new_span(
                &self,
                attributes: &tracing::span::Attributes<'_>,
                _: &tracing::span::Id,
                _: Context<'_, S>,
            ) {
                match attributes.metadata().name() {
                    "insert_fragment_with_keyframe" => {
                        self.single.fetch_add(1, Ordering::Relaxed);
                    }
                    "insert_fragments_with_keyframes" => {
                        self.batched.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
        }

        let single = Arc::new(AtomicUsize::new(0));
        let batched = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(InsertSpans {
            single: single.clone(),
            batched: batched.clone(),
        });
        let result = tracing::subscriber::with_default(subscriber, f);
        (
            result,
            single.load(Ordering::Relaxed),
            batched.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn demand_activation_flush_batches_buffered_fragments_across_cameras() {
        let mut config = storage_config("demand-batch-9cam");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(60);
        config.flush_interval = Duration::from_secs(60);
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let demand = RecordingDemand::new(Duration::ZERO);
        let mut worker = WriterWorker::new(config, demand.clone(), Some(handle.clone()));
        let started = Instant::now();
        let cameras: Vec<_> = (0..9)
            .map(|idx| RecordingStreamIdentity::legacy(format!("cam-{idx}/main")))
            .collect();

        for second in 0..10 {
            for identity in &cameras {
                worker.ingest(
                    identity.clone(),
                    key_frame(started + Duration::from_secs(second)),
                );
            }
        }
        for identity in &cameras {
            assert_eq!(worker.pipelines[&identity.storage_key].short_term.len(), 10);
            assert!(
                worker.pipelines[&identity.storage_key]
                    .medium_term
                    .is_none()
            );
        }

        let _viewers: Vec<_> = cameras
            .iter()
            .map(|identity| demand.acquire(&identity.storage_key))
            .collect();
        let (_, single, batched) = count_insert_spans(|| {
            for identity in &cameras {
                worker.ingest(
                    identity.clone(),
                    key_frame(started + Duration::from_secs(10)),
                );
            }
        });

        assert_eq!(single, 0);
        assert_eq!(batched, 9);
        for identity in &cameras {
            assert!(
                worker.pipelines[&identity.storage_key]
                    .short_term
                    .is_empty()
            );
            let fragments = handle
                .media_fragments_in_range(&identity.storage_key, 0, i64::MAX)
                .unwrap();
            assert_eq!(fragments.len(), 10);
        }
        worker.finalize_all();
        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn flush_camera_at_persists_committed_fragments_when_batch_hits_frame_error() {
        let mut config = storage_config("flush-camera-batch-err");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(60);
        config.flush_interval = Duration::from_secs(60);
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let demand = RecordingDemand::new(Duration::ZERO);
        let mut worker = WriterWorker::new(config, demand, Some(handle.clone()));
        let identity = RecordingStreamIdentity::legacy("camera/main");
        let started = Instant::now();
        for second in 0..3 {
            worker.ingest(
                identity.clone(),
                key_frame(started + Duration::from_secs(second)),
            );
        }
        let mut bad = key_frame(started + Duration::from_secs(3));
        let MediaFrame::Video(video) = &mut bad.frame else {
            unreachable!()
        };
        video.data = Bytes::from_static(&[0, 0, 0, 8, 0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68, 0x40]);
        worker.ingest(identity, bad);

        let (result, single, batched) = count_insert_spans(|| {
            worker.flush_camera_at("camera/main", true, started + Duration::from_secs(4))
        });
        assert_eq!(
            result.err().unwrap().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(single, 0);
        assert_eq!(batched, 1);
        assert_eq!(
            handle
                .media_fragments_in_range("camera/main", 0, i64::MAX)
                .unwrap()
                .len(),
            3
        );
        worker.finalize_all();
        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn queued_active_frames_coalesce_into_batched_catalog_inserts() {
        let mut config = storage_config("coalesce-active-batch");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(60);
        config.flush_interval = Duration::from_secs(60);
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let demand = RecordingDemand::new(Duration::ZERO);
        let identity = RecordingStreamIdentity::legacy("camera/main");
        let _viewer = demand.acquire(&identity.storage_key);
        let mut worker = WriterWorker::new(config, demand, Some(handle.clone()));
        let (tx, rx) = storage_command_channel(64, 1_048_576);
        let started = Instant::now();
        for second in 0..5 {
            tx.try_ingest(
                identity.clone(),
                key_frame(started + Duration::from_secs(second)),
                false,
            )
            .unwrap();
        }

        let first = rx.recv().unwrap();
        let (_, single, batched) = count_insert_spans(|| {
            assert!(worker.handle_ingest_batch(&rx, first).is_none());
        });

        assert_eq!(single, 0);
        assert_eq!(batched, 1);
        assert_eq!(
            handle
                .media_fragments_in_range("camera/main", 0, i64::MAX)
                .unwrap()
                .len(),
            4
        );
        worker.finalize_all();
        drop(worker);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_relocations_are_deduplicated_and_bounded() {
        let failed = Mutex::new(HashSet::new());
        let dirty = AtomicBool::new(false);
        for index in 0..FINALIZER_FAILED_STREAMS_LIMIT {
            record_failed_relocation(&failed, &dirty, format!("cam-{index}/main"));
            record_failed_relocation(&failed, &dirty, format!("cam-{index}/main"));
        }
        record_failed_relocation(&failed, &dirty, "overflow/main".to_owned());

        let guard = failed.lock().unwrap();
        assert_eq!(guard.len(), FINALIZER_FAILED_STREAMS_LIMIT);
        assert!(!guard.contains("overflow/main"));
        assert!(dirty.load(Ordering::Acquire));
    }

    #[test]
    fn cleanup_capacity_counts_named_volume_bytes_without_false_pause() {
        let (root, catalog, manager) =
            super::super::volumes::runtime::tests::fixture(8 * MEBIBYTE_BYTES).unwrap();
        let mut config = storage_config("named-safety-keeppeek-bytes");
        config.medium_term_path = root.join("legacy-medium");
        config.long_term_path = root.join("legacy-archive");
        config.recording_catalog_path = root.join("catalog.db");
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        config.long_term_max_bytes = 10;
        config.volume_runtime = Some(Arc::new(manager));

        let mut worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(catalog.handle()),
        );
        let now = Instant::now();
        let identity = RecordingStreamIdentity::legacy("camera");
        worker.ingest(identity.clone(), key_frame(now));
        worker.ingest(identity, key_frame(now + Duration::from_millis(40)));
        worker.finalize_all();

        let expected_bytes = catalog.handle().stats().unwrap().recording_bytes;
        assert!(expected_bytes > 10);
        let observed_capacity = cleanup_capacity_with(
            &worker.config,
            &catalog.handle(),
            Some(FilesystemCapacity {
                total_bytes: 1_000_000,
                available_bytes: 500_000,
                keeppeek_bytes: 0,
            }),
        )
        .unwrap();
        assert_eq!(observed_capacity.keeppeek_bytes, expected_bytes);

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Periodic,
            FilesystemCapacity {
                total_bytes: 1_000_000,
                available_bytes: 500_000,
                keeppeek_bytes: 0,
            },
        );
        let snapshot = worker.safety.snapshot();
        assert_eq!(snapshot.keeppeek_bytes, Some(expected_bytes));
        assert_eq!(snapshot.pressure, StoragePressure::Warning);
        assert_eq!(snapshot.recording_state, StorageRecordingState::Degraded);
        assert!(snapshot.last_failure.is_none());

        drop(worker);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    fn named_volume_safety_worker(
        name: &str,
        capacity_bytes: u64,
        warning_free_bytes: u64,
        critical_free_bytes: u64,
    ) -> (PathBuf, RecordingCatalog, WriterWorker) {
        let (root, catalog, manager) =
            super::super::volumes::runtime::tests::fixture(capacity_bytes).unwrap();
        let mut config = storage_config(name);
        config.medium_term_path = root.join("legacy-medium");
        config.long_term_path = root.join("legacy-archive");
        config.recording_catalog_path = root.join("catalog.db");
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        config.warning_free_bytes = warning_free_bytes;
        config.critical_free_bytes = critical_free_bytes;
        config.cleanup_hysteresis_bytes = 50_000;
        config.volume_runtime = Some(Arc::new(manager));
        let worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(catalog.handle()),
        );
        (root, catalog, worker)
    }

    #[test]
    fn named_volume_headroom_warning_skips_legacy_candidate_scan_when_legacy_bytes_zero() {
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct ClaimSpanCounter(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for ClaimSpanCounter {
            fn on_new_span(
                &self,
                attributes: &tracing::span::Attributes<'_>,
                _: &tracing::span::Id,
                _: Context<'_, S>,
            ) {
                if attributes.metadata().name() == "claim_automatic_cleanup" {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let (root, catalog, mut worker) = named_volume_safety_worker(
            "named-skip-legacy-scan",
            8 * MEBIBYTE_BYTES,
            600_000,
            100_000,
        );
        let now = Instant::now();
        let identity = RecordingStreamIdentity::new("camera", "main", "camera/main");
        worker.ingest(identity.clone(), key_frame(now));
        worker.ingest(identity, key_frame(now + Duration::from_millis(40)));
        worker.finalize_all();
        let expected_bytes = catalog.handle().stats().unwrap().recording_bytes;
        assert!(expected_bytes > 0);
        assert_eq!(catalog.handle().legacy_recording_bytes().unwrap(), 0);

        let claim_calls = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(ClaimSpanCounter(claim_calls.clone()));
        tracing::subscriber::with_default(subscriber, || {
            worker.enforce_storage_limit_with_capacity(
                StorageCleanupTrigger::Periodic,
                FilesystemCapacity {
                    total_bytes: 1_000_000,
                    available_bytes: 500_000,
                    keeppeek_bytes: 0,
                },
            );
        });

        let snapshot = worker.safety.snapshot();
        assert_eq!(snapshot.keeppeek_bytes, Some(expected_bytes));
        assert_eq!(snapshot.pressure, StoragePressure::Warning);
        assert_eq!(snapshot.recording_state, StorageRecordingState::Degraded);
        assert!(snapshot.last_failure.is_none());
        assert_eq!(claim_calls.load(Ordering::Relaxed), 0);

        drop(worker);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn named_volume_zero_keeppeek_critical_disk_pauses_recording() {
        let (root, catalog, worker) = named_volume_safety_worker(
            "named-zero-keeppeek-critical",
            8 * MEBIBYTE_BYTES,
            600_000,
            100_000,
        );
        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Periodic,
            FilesystemCapacity {
                total_bytes: 1_000_000,
                available_bytes: 50_000,
                keeppeek_bytes: 0,
            },
        );
        let snapshot = worker.safety.snapshot();
        assert_eq!(snapshot.pressure, StoragePressure::Critical);
        assert_eq!(snapshot.recording_state, StorageRecordingState::Paused);
        assert!(snapshot.last_failure.is_some());

        drop(worker);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn named_volume_headroom_cleanup_wakes_mover_and_records_removed_files() {
        let (root, catalog, mut worker) = named_volume_safety_worker(
            "named-mover-headroom",
            8 * MEBIBYTE_BYTES,
            600_000,
            100_000,
        );
        let runtime = worker
            .config
            .volume_runtime
            .as_ref()
            .unwrap()
            .as_ref()
            .clone();
        runtime.set_simulated_available_bytes(Some(500_000));
        let mover = crate::storage::volumes::runtime::worker::Worker::start(runtime).unwrap();
        worker.config.volume_mover = Some(mover.handle());

        let now = Instant::now();
        let identity = RecordingStreamIdentity::new("camera", "main", "camera/main");
        worker.ingest(identity.clone(), key_frame(now));
        worker.ingest(identity, key_frame(now + Duration::from_millis(40)));
        worker.finalize_all();
        let initial_bytes = catalog.handle().stats().unwrap().recording_bytes;
        assert!(initial_bytes > 0);

        worker.enforce_storage_limit_with_capacity(
            StorageCleanupTrigger::Periodic,
            FilesystemCapacity {
                total_bytes: 1_000_000,
                available_bytes: 500_000,
                keeppeek_bytes: 0,
            },
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if worker.safety.snapshot().last_cleanup_files_removed >= 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let snapshot = worker.safety.snapshot();
        assert_eq!(snapshot.last_cleanup_files_removed, 1);
        assert_eq!(snapshot.last_cleanup_bytes_removed, initial_bytes);
        assert_eq!(
            snapshot.last_cleanup_reason,
            Some(StorageCleanupReason::FilesystemHeadroom)
        );
        assert!(snapshot.last_cleanup_ended_at_ms.is_some());
        assert_eq!(catalog.handle().stats().unwrap().recording_bytes, 0);

        mover.shutdown().unwrap();
        drop(worker);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn startup_safety_check_observes_capacity_while_cleanup_lock_is_held() {
        let root =
            std::env::temp_dir().join(format!("keeppeek-safety-lock-{}", uuid::Uuid::new_v4()));
        let mut config = storage_config("safety-lock-observed");
        config.medium_term_path = root.join("medium");
        config.long_term_path = root.join("long");
        config.recording_catalog_path = root.join("catalog.db");
        std::fs::create_dir_all(&config.medium_term_path).unwrap();
        std::fs::create_dir_all(&config.long_term_path).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let _held_owner = handle.try_legacy_cleanup_owner().unwrap().unwrap();
        let safety = StorageSafetyHealthRegistry::default();
        let long_term =
            LongTermStore::for_recording_roots(&config.long_term_path, &config.medium_term_path);

        enforce_storage_limit_with(
            &config,
            Some(&handle),
            &long_term,
            &safety,
            StorageCleanupTrigger::Startup,
        );

        let snapshot = safety.snapshot();
        assert_eq!(snapshot.keeppeek_bytes, Some(0));
        assert!(snapshot.last_evaluation_at_ms.is_some());
        assert_eq!(
            snapshot.last_evaluation_trigger,
            Some(StorageCleanupTrigger::Startup)
        );
        drop(_held_owner);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn handle_ingest_clip_uses_dedicated_writer_without_disturbing_live_pipeline() {
        let root = std::env::temp_dir().join(format!("keeppeek-clip-{}", uuid::Uuid::new_v4()));
        let mut config = storage_config("clip-dedicated-writer");
        config.medium_term_path = root.join("medium");
        config.long_term_path = root.join("long");
        config.recording_catalog_path = root.join("catalog.db");
        std::fs::create_dir_all(&config.medium_term_path).unwrap();
        std::fs::create_dir_all(&config.long_term_path).unwrap();
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let mut worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(catalog.handle()),
        );
        let now = Instant::now();
        let identity = RecordingStreamIdentity::new("front", "main", "front/main");
        worker.ingest(identity.clone(), key_frame(now));
        worker.flush_all(true);
        let live_id = worker
            .pipelines
            .get(&identity.storage_key)
            .and_then(|pipeline| pipeline.medium_term.as_ref())
            .expect("live pipeline writer stays open")
            .recording_id()
            .to_owned();

        let clip_start = now.checked_sub(Duration::from_secs(10)).unwrap_or_else(|| {
            std::thread::sleep(Duration::from_millis(5));
            Instant::now()
        });
        worker.handle_ingest_clip(
            identity.clone(),
            vec![
                key_frame(clip_start),
                key_frame(clip_start + Duration::from_millis(40)),
            ],
        );

        let still_live_id = worker
            .pipelines
            .get(&identity.storage_key)
            .and_then(|pipeline| pipeline.medium_term.as_ref())
            .expect("live writer was not replaced by clip ingest")
            .recording_id()
            .to_owned();
        assert_eq!(still_live_id, live_id);

        worker.finalize_all();
        let stats = catalog.handle().stats().unwrap();
        assert_eq!(stats.recording_files, 2);

        drop(worker);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ingest_clip_frames_accounts_queued_bytes_backpressures_and_enforces_event_only_stream() {
        let now = Instant::now();
        let frame_bytes = key_frame(now).byte_len();
        let (tx, rx) = storage_command_channel(4, frame_bytes);
        let handle = StorageHandle {
            tx: tx.clone(),
            admission: RecordingAdmission::default(),
        };
        handle
            .configure_camera_event_recording(
                "cam1",
                CameraRecordingMode::EventOnly,
                crate::cameras::EventRecordingStream::Main,
                Duration::ZERO,
                Duration::from_secs(5),
            )
            .unwrap();
        let _config_cmd = rx.try_recv().unwrap();

        let wrong_stream = RecordingStreamIdentity::new("cam1", "sub", "cam1/sub");
        assert!(!handle.ingest_clip_frames(wrong_stream, vec![key_frame(now)]));
        assert_eq!(tx.queued_media_bytes.load(Ordering::Relaxed), 0);

        let right_stream = RecordingStreamIdentity::new("cam1", "main", "cam1/main");
        assert!(handle.ingest_clip_frames(right_stream.clone(), vec![key_frame(now)]));
        assert_eq!(tx.queued_media_bytes.load(Ordering::Relaxed), frame_bytes);

        // Second clip exceeds media_bytes_capacity -> non-blocking false without inflating bytes.
        assert!(!handle.ingest_clip_frames(right_stream, vec![key_frame(now)]));
        assert_eq!(tx.queued_media_bytes.load(Ordering::Relaxed), frame_bytes);

        let _clip_cmd = rx.try_recv().unwrap();
        assert_eq!(tx.queued_media_bytes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn allows_clip_ingest_enforces_stream_specific_continuous_modes() {
        let admission = RecordingAdmission::default();
        let main = RecordingStreamIdentity::new("cam1", "main", "cam1/main");
        let sub = RecordingStreamIdentity::new("cam1", "sub", "cam1/sub");

        admission.configure("cam1", CameraRecordingMode::Sub, Duration::from_secs(60));
        assert!(admission.allows_clip_ingest(&sub));
        assert!(!admission.allows_clip_ingest(&main));

        admission.configure("cam1", CameraRecordingMode::Main, Duration::from_secs(60));
        assert!(admission.allows_clip_ingest(&main));
        assert!(!admission.allows_clip_ingest(&sub));

        admission.configure("cam1", CameraRecordingMode::Both, Duration::from_secs(60));
        assert!(admission.allows_clip_ingest(&main));
        assert!(admission.allows_clip_ingest(&sub));

        admission.configure("cam1", CameraRecordingMode::Off, Duration::from_secs(60));
        assert!(!admission.allows_clip_ingest(&main));
        assert!(!admission.allows_clip_ingest(&sub));
    }

    fn key_frame_at_pts(received_at: Instant, timestamp: Duration) -> RecordingFrame {
        let mut frame = key_frame(received_at);
        frame.timestamp = Some(timestamp);
        frame
    }

    fn h265_key_frame_at_pts(received_at: Instant, timestamp: Duration) -> RecordingFrame {
        let mut frame = h265_key_frame(received_at);
        frame.timestamp = Some(timestamp);
        frame
    }

    #[test]
    fn event_boost_preserves_camera_timestamps_across_tcp_bursts_and_stream_switches() {
        let mut config = storage_config("event-boost-camera-timestamps");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::ZERO;
        config.flush_interval = Duration::ZERO;
        let engine = StorageEngine::start(config);
        let storage = engine.handle();
        storage.configure_camera_recording(
            "camera",
            CameraRecordingMode::EventBoost,
            Duration::from_millis(80),
        );
        let t0 = Instant::now();
        let ingest = |stream: &str, frame: RecordingFrame, now: Instant| {
            storage.admission.ingest_at(
                &storage.tx,
                RecordingStreamIdentity::new("camera", stream, "camera"),
                frame,
                now,
            );
        };

        // Two sub frames arriving in a 10 us TCP read burst with 40 ms camera PTS spacing.
        ingest("sub", key_frame_at_pts(t0, Duration::from_secs(10)), t0);
        ingest(
            "sub",
            key_frame_at_pts(
                t0 + Duration::from_micros(10),
                Duration::from_millis(10_040),
            ),
            t0 + Duration::from_micros(10),
        );

        // Trigger event boost and switch to main with a smaller, independent camera PTS clock.
        storage
            .admission
            .note_event_at("camera", t0 + Duration::from_millis(50));
        ingest(
            "main",
            h265_key_frame_at_pts(t0 + Duration::from_millis(80), Duration::from_millis(200)),
            t0 + Duration::from_millis(80),
        );
        ingest(
            "main",
            h265_key_frame_at_pts(
                t0 + Duration::from_millis(80) + Duration::from_micros(10),
                Duration::from_millis(240),
            ),
            t0 + Duration::from_millis(80) + Duration::from_micros(10),
        );

        // Expire boost and switch back to sub in another 10 us arrival burst.
        ingest(
            "sub",
            key_frame_at_pts(
                t0 + Duration::from_millis(140),
                Duration::from_millis(10_140),
            ),
            t0 + Duration::from_millis(140),
        );
        ingest(
            "sub",
            key_frame_at_pts(
                t0 + Duration::from_millis(140) + Duration::from_micros(10),
                Duration::from_millis(10_180),
            ),
            t0 + Duration::from_millis(140) + Duration::from_micros(10),
        );
        engine.shutdown();

        let store = LongTermStore::new(root.clone());
        let sub_recordings = store.finalized_segments("camera/sub").unwrap();
        assert_eq!(sub_recordings.len(), 1);
        let mut reader = mp4::read_mp4(File::open(&sub_recordings[0]).unwrap()).unwrap();
        let (&video_track_id, _) = reader
            .tracks()
            .iter()
            .find(|(_, track)| matches!(track.track_type(), Ok(mp4::TrackType::Video)))
            .unwrap();
        let start_times = (1..=reader.sample_count(video_track_id).unwrap())
            .map(|id| {
                reader
                    .read_sample(video_track_id, id)
                    .unwrap()
                    .unwrap()
                    .start_time
            })
            .collect::<Vec<_>>();
        assert_eq!(start_times.len(), 6);
        let sub_burst_1 = start_times[1] - start_times[0];
        let main_burst = start_times[3] - start_times[2];
        let sub_burst_2 = start_times[5] - start_times[4];
        assert_eq!(sub_burst_1, 3_600, "sub burst collapsed: {start_times:?}");
        assert_eq!(main_burst, 3_600, "main burst collapsed: {start_times:?}");
        assert_eq!(
            sub_burst_2, 3_600,
            "return-to-sub burst collapsed: {start_times:?}"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn scheduled_flush_after_live_drain_writes_immediately_when_short_term_expires() {
        const STREAM: &str = "front-door/main";
        let mut config = storage_config("scheduled-flush-after-live-drain");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::from_secs(120);
        config.flush_interval = Duration::from_secs(60);
        let mut worker = WriterWorker::new(config, RecordingDemand::new(Duration::ZERO), None);
        let identity = RecordingStreamIdentity::legacy(STREAM);
        let t_base = Instant::now();
        let t_oldest = t_base - Duration::from_secs(119) - Duration::from_millis(900);

        worker.ingest(identity.clone(), key_frame(t_oldest));
        worker.pipelines.get_mut(STREAM).unwrap().last_flush = t_base - Duration::from_secs(65);

        // At t_base, t_oldest is 119.9 s old (< 120 s). This check must NOT reset last_flush.
        worker.ingest(identity.clone(), key_frame(t_base));
        assert!(worker.pipelines[STREAM].medium_term.is_none());

        std::thread::sleep(Duration::from_millis(160));
        let now = Instant::now();
        worker.ingest(identity, key_frame(now));

        assert!(
            worker.pipelines[STREAM].medium_term.is_some(),
            "first expired keyframe after empty scheduled flush check was delayed for another 60s"
        );
        worker.finalize_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pre_keyframe_expired_frames_do_not_spin_flush_or_health_attempts() {
        const STREAM: &str = "front-door/main";
        let mut config = storage_config("pre-keyframe-no-spin");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        config.short_term_duration = Duration::from_secs(10);
        config.flush_interval = Duration::from_secs(60);
        let mut worker = WriterWorker::new(config, RecordingDemand::new(Duration::ZERO), None);
        let identity = RecordingStreamIdentity::legacy(STREAM);
        let t_base = Instant::now();

        let mut first_delta = inter_frame();
        first_delta.received_at = t_base - Duration::from_secs(15);
        worker.ingest(identity.clone(), first_delta);
        worker.pipelines.get_mut(STREAM).unwrap().last_flush = t_base - Duration::from_secs(65);

        for offset_ms in 1..50_u64 {
            let mut delta = inter_frame();
            delta.received_at =
                t_base - Duration::from_secs(15) + Duration::from_millis(offset_ms * 40);
            worker.ingest(identity.clone(), delta);
        }
        assert!(worker.pipelines[STREAM].medium_term.is_none());
        assert!(
            worker.health.snapshot().streams.is_empty(),
            "pre-keyframe expiry must not spin flush attempts or health updates"
        );

        let expired_kf = key_frame(t_base - Duration::from_secs(11));
        worker.ingest(identity.clone(), expired_kf);
        worker.ingest(identity, key_frame(t_base));
        assert!(worker.pipelines[STREAM].medium_term.is_some());
        assert_eq!(worker.health.snapshot().streams.len(), 1);
        worker.finalize_all();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn idle_flush_interval_batches_multiple_gops_into_one_catalog_commit() {
        const STREAM: &str = "front-door/main";
        let mut config = storage_config("idle-batch-gops");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(10);
        config.flush_interval = Duration::from_secs(10);
        config.short_term_max_bytes = 64 * 1_048_576;
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let mut worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );
        let identity = RecordingStreamIdentity::legacy(STREAM);
        let started = Instant::now();

        // Fill initial 10 s window + trigger initial flush at t = 11 s.
        for second in (0..=12).step_by(2) {
            worker.ingest(
                identity.clone(),
                key_frame(started + Duration::from_secs(second)),
            );
        }
        assert!(worker.pipelines[STREAM].medium_term.is_some());
        let initial_fragments = handle
            .media_fragments_in_range(STREAM, 0, i64::MAX)
            .unwrap()
            .len();
        assert!(initial_fragments >= 1);

        // Next 8 seconds (< flush_interval) must NOT commit single fragments one-by-one.
        let (_, single_during_wait, batched_during_wait) = count_insert_spans(|| {
            for second in (14..=20).step_by(2) {
                worker.ingest(
                    identity.clone(),
                    key_frame(started + Duration::from_secs(second)),
                );
            }
        });
        assert_eq!(single_during_wait, 0);
        assert_eq!(batched_during_wait, 0);

        // Crossing flush_interval commits the accumulated expired GOPs in one batched tx.
        let (_, single_on_flush, batched_on_flush) = count_insert_spans(|| {
            worker.ingest(identity, key_frame(started + Duration::from_secs(24)));
        });
        assert_eq!(single_on_flush, 0);
        assert_eq!(batched_on_flush, 1);
        let after_batch = handle
            .media_fragments_in_range(STREAM, 0, i64::MAX)
            .unwrap()
            .len();
        assert!(
            after_batch >= initial_fragments + 4,
            "expected multi-GOP batch commit, got {initial_fragments} -> {after_batch}"
        );

        worker.finalize_all();
        drop(worker);
        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn short_term_memory_cap_flushes_largest_idle_stream_early_without_dropping_frames() {
        let mut config = storage_config("short-term-ram-cap");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.short_term_duration = Duration::from_secs(300);
        config.flush_interval = Duration::from_secs(180);
        let frame_bytes = key_frame(Instant::now()).byte_len();
        config.short_term_max_bytes = frame_bytes * 4;
        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let mut worker = WriterWorker::new(
            config,
            RecordingDemand::new(Duration::ZERO),
            Some(handle.clone()),
        );
        let big = RecordingStreamIdentity::legacy("cam-big/main");
        let small = RecordingStreamIdentity::legacy("cam-small/main");
        let started = Instant::now();

        worker.ingest(small, key_frame(started));
        for idx in 0..5_u64 {
            worker.ingest(
                big.clone(),
                key_frame(started + Duration::from_secs(idx * 2)),
            );
        }

        assert!(
            worker.total_short_term_bytes() <= frame_bytes * 4,
            "aggregate short-term bytes {} exceeded cap {}",
            worker.total_short_term_bytes(),
            frame_bytes * 4
        );
        assert!(worker.health.short_term_pressure_flushes() >= 1);
        assert_eq!(worker.pipelines["cam-small/main"].short_term.len(), 1);
        let big_fragments = handle
            .media_fragments_in_range("cam-big/main", 0, i64::MAX)
            .unwrap();
        assert!(
            big_fragments.len() >= 3,
            "largest idle stream must flush completed GOPs to disk under RAM cap"
        );

        worker.finalize_all();
        drop(worker);
        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_headroom_cleanup_marks_blocked_by_retention_when_policies_hold_all_recordings() {
        use crate::storage::catalog::{CatalogRecording, RecordingCatalog};
        use crate::storage::retention::{Policy, Predicate, Rule};
        use crate::storage::safety::{
            FilesystemCapacity, StorageCleanupTrigger, StorageSafetyHealthRegistry,
        };

        let mut config = storage_config("legacy-retention-block");
        let root = config.long_term_path.clone();
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        config.minimum_free_bytes = 2_000;
        config.critical_free_bytes = 2_000;
        config.warning_free_bytes = 4_000;
        config.cleanup_hysteresis_bytes = 1_000;

        let catalog = RecordingCatalog::open(&config.recording_catalog_path).unwrap();
        let handle = catalog.handle();
        let long_term = LongTermStore::new(root.clone());
        let safety = StorageSafetyHealthRegistry::default();

        let rec_path = root.join("front").join("main").join("held.mp4");
        std::fs::create_dir_all(rec_path.parent().unwrap()).unwrap();
        std::fs::write(&rec_path, vec![1u8; 256]).unwrap();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        handle
            .upsert_recording(CatalogRecording {
                id: "held-1".to_owned(),
                stream_id: "front/main".to_owned(),
                source_id: Some("front".to_owned()),
                logical_stream_id: Some("main".to_owned()),
                started_at_ms: now_ms - 5_000,
                ended_at_ms: Some(now_ms - 1_000),
                path: rec_path.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 0,
                finalized: false,
            })
            .unwrap();
        handle
            .update_recording_path("held-1", &rec_path, true)
            .unwrap();

        let policy = Policy::new(vec![
            Rule::new(
                "continuous",
                i64::MAX as u64 - (now_ms as u64) - 1_000,
                Predicate::Continuous,
            )
            .unwrap(),
        ])
        .unwrap();
        handle.commit_retention("held-1", 1, &policy).unwrap();
        assert_eq!(handle.count_retention_held_recordings().unwrap(), 1);

        let err = try_enforce_storage_limit_with(
            &config,
            Some(&handle),
            &long_term,
            &safety,
            StorageCleanupTrigger::Periodic,
            Some(FilesystemCapacity {
                total_bytes: 10_000,
                available_bytes: 1_000,
                keeppeek_bytes: 256,
            }),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("held by active retention policy"),
            "{err}"
        );
        let snap = safety.snapshot();
        assert!(snap.blocked_by_retention);
        assert_eq!(snap.retention_held_files, 1);

        // Returning to Normal headroom clears blocked_by_retention.
        try_enforce_storage_limit_with(
            &config,
            Some(&handle),
            &long_term,
            &safety,
            StorageCleanupTrigger::Periodic,
            Some(FilesystemCapacity {
                total_bytes: 10_000,
                available_bytes: 8_000,
                keeppeek_bytes: 256,
            }),
        )
        .unwrap();
        let cleared = safety.snapshot();
        assert!(!cleared.blocked_by_retention);
        assert_eq!(cleared.retention_held_files, 0);

        drop(handle);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }
}
