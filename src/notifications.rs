use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod cloud;
pub mod cloud_e2ee;
pub mod cloud_limits;
pub mod cloud_protocol;
pub mod cloud_state;
mod delivery;
mod health;
mod inbox;
pub mod model;
mod orchestrator;
pub mod pushover;
mod state;
mod store;

pub use health::HealthMonitor;
pub use inbox::{AttemptRecord, ClearScope, HistoryEvent, HistoryGroup, Inbox, NotificationItem};
pub use store::{RuleRecord, RuleStoreError};

pub fn validate_configuration(path: &Path, root: &toml::Table) -> anyhow::Result<()> {
    store::validate_configuration(path, root)
}

const COMMAND_CAPACITY: usize = 256;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
struct NotificationMetrics {
    pub(super) configured_rules: AtomicU64,
    pub(super) pending_deliveries: AtomicU64,
    pub(super) candidates_accepted: AtomicU64,
    pub(super) candidates_dropped: AtomicU64,
    pub(super) notifications_created: AtomicU64,
    pub(super) notifications_replaced: AtomicU64,
    pub(super) notifications_suppressed: AtomicU64,
    pub(super) delivery_attempts: AtomicU64,
    pub(super) delivery_retries: AtomicU64,
    pub(super) delivery_successes: AtomicU64,
    pub(super) delivery_failures: AtomicU64,
}

impl NotificationMetrics {
    fn snapshot(&self) -> crate::metrics::NotificationMetricsSnapshot {
        crate::metrics::NotificationMetricsSnapshot {
            configured_rules: self.configured_rules.load(Ordering::Relaxed),
            pending_deliveries: self.pending_deliveries.load(Ordering::Relaxed),
            candidates_accepted: self.candidates_accepted.load(Ordering::Relaxed),
            candidates_dropped: self.candidates_dropped.load(Ordering::Relaxed),
            notifications_created: self.notifications_created.load(Ordering::Relaxed),
            notifications_replaced: self.notifications_replaced.load(Ordering::Relaxed),
            notifications_suppressed: self.notifications_suppressed.load(Ordering::Relaxed),
            delivery_attempts: self.delivery_attempts.load(Ordering::Relaxed),
            delivery_retries: self.delivery_retries.load(Ordering::Relaxed),
            delivery_successes: self.delivery_successes.load(Ordering::Relaxed),
            delivery_failures: self.delivery_failures.load(Ordering::Relaxed),
        }
    }
}

fn decrement_counter(counter: &AtomicU64, amount: u64) {
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
        Some(value.saturating_sub(amount))
    });
}

enum Command {
    SaveDraft {
        draft: Box<model::Rule>,
        expected_draft_revision: u64,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<RuleRecord>>,
    },
    Activate {
        rule_id: String,
        owner_id: String,
        expected_active_revision: u64,
        expected_draft_revision: u64,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<RuleRecord>>,
    },
    Delete {
        rule_id: String,
        owner_id: String,
        expected_active_revision: u64,
        expected_draft_revision: u64,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    Rules {
        owner_id: String,
        reply: SyncSender<anyhow::Result<Vec<RuleRecord>>>,
    },
    Publish {
        candidate: Box<model::Candidate>,
    },
    SetProfileSuppressedSources {
        source_ids: std::collections::BTreeSet<String>,
        revision: Option<ProfileRevisionFence>,
        active: Arc<AtomicBool>,
        reply: SyncSender<anyhow::Result<usize>>,
    },
    Test {
        rule_id: String,
        owner_id: String,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<ProcessSummary>>,
    },
    Inbox {
        principal_id: String,
        limit: usize,
        access: crate::access::CameraAccess,
        reply: SyncSender<anyhow::Result<Inbox>>,
    },
    History {
        principal_id: String,
        limit: usize,
        access: crate::access::CameraAccess,
        reply: SyncSender<anyhow::Result<Vec<HistoryGroup>>>,
    },
    MarkSeen {
        logical_id: String,
        principal_id: String,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    Acknowledge {
        logical_id: String,
        principal_id: String,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    Clear {
        logical_id: String,
        principal_id: String,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<()>>,
    },
    ClearScope {
        principal_id: String,
        scope: ClearScope,
        now_ms: i64,
        reply: SyncSender<anyhow::Result<u64>>,
    },
    ConfiguredChannelFlags {
        reply: SyncSender<(bool, bool)>,
    },
    Shutdown,
}

#[derive(Debug)]
pub struct ProfileRevisionFence {
    pub(crate) status: Arc<std::sync::RwLock<crate::profiles::RuntimeProfileStatus>>,
    pub(crate) revision: u64,
}

#[derive(Debug, Clone)]
pub struct Handle {
    tx: SyncSender<Command>,
    metrics: Arc<NotificationMetrics>,
    profile_suppression: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl Handle {
    pub fn save_draft(
        &self,
        draft: model::Rule,
        expected_draft_revision: u64,
        now_ms: i64,
    ) -> anyhow::Result<RuleRecord> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::SaveDraft {
                draft: Box::new(draft),
                expected_draft_revision,
                now_ms,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification draft write timed out: {error}"))?
    }

    pub fn activate(
        &self,
        rule_id: impl Into<String>,
        owner_id: impl Into<String>,
        expected_active_revision: u64,
        expected_draft_revision: u64,
        now_ms: i64,
    ) -> anyhow::Result<RuleRecord> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Activate {
                rule_id: rule_id.into(),
                owner_id: owner_id.into(),
                expected_active_revision,
                expected_draft_revision,
                now_ms,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification activation timed out: {error}"))?
    }

    pub fn delete(
        &self,
        rule_id: impl Into<String>,
        owner_id: impl Into<String>,
        expected_active_revision: u64,
        expected_draft_revision: u64,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Delete {
                rule_id: rule_id.into(),
                owner_id: owner_id.into(),
                expected_active_revision,
                expected_draft_revision,
                now_ms,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification rule deletion timed out: {error}"))?
    }

    pub fn rules(&self, owner_id: impl Into<String>) -> anyhow::Result<Vec<RuleRecord>> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Rules {
                owner_id: owner_id.into(),
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification rule listing timed out: {error}"))?
    }

    /// Returns whether active enabled notification rules use Pushover or Webhook channels.
    pub fn configured_channel_flags(&self) -> (bool, bool) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .try_send(Command::ConfiguredChannelFlags { reply: reply_tx })
            .is_err()
        {
            return (false, false);
        }
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .unwrap_or((false, false))
    }

    pub fn publish(&self, candidate: model::Candidate) {
        match self.tx.try_send(Command::Publish {
            candidate: Box::new(candidate),
        }) {
            Ok(()) => {
                self.metrics
                    .candidates_accepted
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::TrySendError::Full(_)) => {
                self.metrics
                    .candidates_dropped
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    event = "notification_candidate_dropped",
                    reason = "queue_full",
                    "notification candidate dropped because the evaluation queue is full"
                );
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.metrics
                    .candidates_dropped
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    event = "notification_candidate_dropped",
                    reason = "runtime_stopped",
                    "notification candidate dropped because the runtime stopped"
                );
            }
        }
    }

    /// Enqueues a candidate synchronously, applying channel backpressure instead of dropping.
    pub fn publish_blocking(&self, candidate: model::Candidate) -> anyhow::Result<()> {
        self.tx
            .send(Command::Publish {
                candidate: Box::new(candidate),
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        self.metrics
            .candidates_accepted
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Returns `(candidates_accepted, candidates_dropped)` counters for diagnostics and benchmarks.
    pub fn candidate_counts(&self) -> (u64, u64) {
        (
            self.metrics.candidates_accepted.load(Ordering::Relaxed),
            self.metrics.candidates_dropped.load(Ordering::Relaxed),
        )
    }

    /// Applies profile suppression, canceling the request if it waits too long in the queue.
    /// A request already executing in the notification worker may finish after the timeout.
    pub fn set_profile_suppressed_sources(
        &self,
        source_ids: std::collections::BTreeSet<String>,
        revision: Option<ProfileRevisionFence>,
    ) -> anyhow::Result<usize> {
        self.set_profile_suppressed_sources_with_timeout(source_ids, revision, COMMAND_TIMEOUT)
    }

    fn set_profile_suppressed_sources_with_timeout(
        &self,
        source_ids: std::collections::BTreeSet<String>,
        revision: Option<ProfileRevisionFence>,
        timeout: Duration,
    ) -> anyhow::Result<usize> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let active = Arc::new(AtomicBool::new(true));
        {
            let mut latest = self
                .profile_suppression
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.tx
                .try_send(Command::SetProfileSuppressedSources {
                    source_ids,
                    revision,
                    active: active.clone(),
                    reply: reply_tx,
                })
                .map_err(|error| match error {
                    mpsc::TrySendError::Full(_) => {
                        anyhow::anyhow!("notification profile update queue is full")
                    }
                    mpsc::TrySendError::Disconnected(_) => {
                        anyhow::anyhow!("notification runtime is no longer running")
                    }
                })?;
            if let Some(previous) = latest.replace(active.clone()) {
                previous.store(false, Ordering::Release);
            }
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(error) => {
                active.store(false, Ordering::Release);
                Err(anyhow::anyhow!(
                    "runtime profile notification update timed out: {error}"
                ))
            }
        }
    }

    pub(crate) fn metric_snapshot(&self) -> crate::metrics::NotificationMetricsSnapshot {
        self.metrics.snapshot()
    }

    pub fn test_rule(
        &self,
        rule_id: impl Into<String>,
        owner_id: impl Into<String>,
        now_ms: i64,
    ) -> anyhow::Result<ProcessSummary> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Test {
                rule_id: rule_id.into(),
                owner_id: owner_id.into(),
                now_ms,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification test timed out: {error}"))?
    }

    pub fn inbox(
        &self,
        principal_id: impl Into<String>,
        limit: usize,
        access: crate::access::CameraAccess,
    ) -> anyhow::Result<Inbox> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::Inbox {
                principal_id: principal_id.into(),
                limit,
                access,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification inbox query timed out: {error}"))?
    }

    pub fn inbox_unrestricted(
        &self,
        principal_id: impl Into<String>,
        limit: usize,
    ) -> anyhow::Result<Inbox> {
        self.inbox(
            principal_id,
            limit,
            crate::access::CameraAccess::unrestricted(),
        )
    }

    pub fn history(
        &self,
        principal_id: impl Into<String>,
        limit: usize,
        access: crate::access::CameraAccess,
    ) -> anyhow::Result<Vec<HistoryGroup>> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::History {
                principal_id: principal_id.into(),
                limit,
                access,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification history query timed out: {error}"))?
    }

    pub fn mark_seen(
        &self,
        logical_id: impl Into<String>,
        principal_id: impl Into<String>,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        self.receipt_command(logical_id, principal_id, now_ms, |fields| {
            Command::MarkSeen {
                logical_id: fields.0,
                principal_id: fields.1,
                now_ms: fields.2,
                reply: fields.3,
            }
        })
    }

    pub fn acknowledge(
        &self,
        logical_id: impl Into<String>,
        principal_id: impl Into<String>,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        self.receipt_command(logical_id, principal_id, now_ms, |fields| {
            Command::Acknowledge {
                logical_id: fields.0,
                principal_id: fields.1,
                now_ms: fields.2,
                reply: fields.3,
            }
        })
    }

    pub fn clear(
        &self,
        logical_id: impl Into<String>,
        principal_id: impl Into<String>,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        self.receipt_command(logical_id, principal_id, now_ms, |fields| Command::Clear {
            logical_id: fields.0,
            principal_id: fields.1,
            now_ms: fields.2,
            reply: fields.3,
        })
    }

    pub fn clear_scope(
        &self,
        principal_id: impl Into<String>,
        scope: ClearScope,
        now_ms: i64,
    ) -> anyhow::Result<u64> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Command::ClearScope {
                principal_id: principal_id.into(),
                scope,
                now_ms,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification scoped clear timed out: {error}"))?
    }

    fn receipt_command(
        &self,
        logical_id: impl Into<String>,
        principal_id: impl Into<String>,
        now_ms: i64,
        command: impl FnOnce((String, String, i64, SyncSender<anyhow::Result<()>>)) -> Command,
    ) -> anyhow::Result<()> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(command((
                logical_id.into(),
                principal_id.into(),
                now_ms,
                reply_tx,
            )))
            .map_err(|_| anyhow::anyhow!("notification runtime is no longer running"))?;
        reply_rx
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|error| anyhow::anyhow!("notification receipt update timed out: {error}"))?
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessSummary {
    pub matched: u32,
    pub created: u32,
    pub replaced: u32,
    pub suppressed: u32,
    pub queued_attempts: u32,
}

pub struct Runtime {
    handle: Handle,
    thread: Option<std::thread::JoinHandle<()>>,
    deliveries: Option<delivery::Workers>,
    cloud_worker: Option<cloud::CloudSignalWorker>,
}

impl Runtime {
    #[cfg(test)]
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_with_config_update(path, Arc::new(Mutex::new(())), None)
    }

    pub fn open_with_cloud(path: &Path, cloud: cloud::CloudSignalRuntime) -> anyhow::Result<Self> {
        Self::open_with_config_update_and_cloud(path, Arc::new(Mutex::new(())), None, Some(cloud))
    }

    #[cfg(test)]
    pub(crate) fn open_with_config_update(
        path: &Path,
        config_update: Arc<Mutex<()>>,
        events: Option<crate::storage::EventStore>,
    ) -> anyhow::Result<Self> {
        Self::open_with_config_update_and_cloud(path, config_update, events, None)
    }

    pub(crate) fn open_with_config_update_and_cloud(
        path: &Path,
        config_update: Arc<Mutex<()>>,
        events: Option<crate::storage::EventStore>,
        cloud: Option<cloud::CloudSignalRuntime>,
    ) -> anyhow::Result<Self> {
        let mut store = store::Store::open_with_config_update(path, config_update)?;
        let cloud_worker = if let Some(cloud_runtime) = cloud {
            store.attach_cloud(cloud_runtime.clone());
            Some(cloud::CloudSignalWorker::start(cloud_runtime)?)
        } else {
            None
        };
        let deliveries = delivery::Workers::start(store.clone(), events)?;
        let (tx, rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let profile_suppression = Arc::new(Mutex::new(None));
        let handle = Handle {
            tx,
            metrics: store.metrics.clone(),
            profile_suppression: profile_suppression.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("notifications".to_owned())
            .spawn(move || run(store, rx, profile_suppression))?;
        Ok(Self {
            handle,
            thread: Some(thread),
            deliveries: Some(deliveries),
            cloud_worker,
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(cloud_worker) = self.cloud_worker.take() {
            cloud_worker.shutdown();
        }
        if let Some(deliveries) = self.deliveries.take() {
            deliveries.shutdown();
        }
        let _ = self.handle.tx.send(Command::Shutdown);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("notification runtime thread panicked");
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn run(
    store: store::Store,
    rx: Receiver<Command>,
    profile_suppression: Arc<Mutex<Option<Arc<AtomicBool>>>>,
) {
    while let Ok(command) = rx.recv() {
        match command {
            Command::SaveDraft {
                draft,
                expected_draft_revision,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.save_draft(*draft, expected_draft_revision, now_ms));
            }
            Command::Activate {
                rule_id,
                owner_id,
                expected_active_revision,
                expected_draft_revision,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.activate(
                    &rule_id,
                    &owner_id,
                    expected_active_revision,
                    expected_draft_revision,
                    now_ms,
                ));
            }
            Command::Delete {
                rule_id,
                owner_id,
                expected_active_revision,
                expected_draft_revision,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.delete(
                    &rule_id,
                    &owner_id,
                    expected_active_revision,
                    expected_draft_revision,
                    now_ms,
                ));
            }
            Command::Rules { owner_id, reply } => {
                let _ = reply.send(store.rules(&owner_id));
            }
            Command::Publish { candidate } => {
                if let Err(error) = store.process(*candidate) {
                    tracing::warn!(
                        event = "notification_candidate_evaluation_failed",
                        error = %error,
                        "notification candidate evaluation failed"
                    );
                }
            }
            Command::SetProfileSuppressedSources {
                source_ids,
                revision,
                active,
                reply,
            } => {
                let _ = reply.send(apply_profile_suppression(
                    &store,
                    source_ids,
                    revision.as_ref(),
                    &active,
                    &profile_suppression,
                ));
            }
            Command::Test {
                rule_id,
                owner_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.test_rule(&rule_id, &owner_id, now_ms));
            }
            Command::Inbox {
                principal_id,
                limit,
                access,
                reply,
            } => {
                let _ = reply.send(store.inbox_with_access(&principal_id, limit, &access));
            }
            Command::History {
                principal_id,
                limit,
                access,
                reply,
            } => {
                let _ = reply.send(store.history_with_access(&principal_id, limit, &access));
            }
            Command::MarkSeen {
                logical_id,
                principal_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.mark_seen(&logical_id, &principal_id, now_ms));
            }
            Command::Acknowledge {
                logical_id,
                principal_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.acknowledge(&logical_id, &principal_id, now_ms));
            }
            Command::Clear {
                logical_id,
                principal_id,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.clear(&logical_id, &principal_id, now_ms));
            }
            Command::ClearScope {
                principal_id,
                scope,
                now_ms,
                reply,
            } => {
                let _ = reply.send(store.clear_scope(&principal_id, &scope, now_ms));
            }
            Command::ConfiguredChannelFlags { reply } => {
                let _ = reply.send(store.configured_channel_flags());
            }
            Command::Shutdown => break,
        }
    }
}

fn apply_profile_suppression(
    store: &store::Store,
    source_ids: std::collections::BTreeSet<String>,
    revision: Option<&ProfileRevisionFence>,
    active: &Arc<AtomicBool>,
    profile_suppression: &Mutex<Option<Arc<AtomicBool>>>,
) -> anyhow::Result<usize> {
    // ponytail: the single worker may finish an update already executing when cancellation arrives.
    let latest = profile_suppression
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let accepted = latest
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, active))
        && active.load(Ordering::Acquire);
    drop(latest);
    anyhow::ensure!(accepted, "notification profile update was superseded");
    store.set_profile_suppressed_sources(source_ids, revision)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LogicalId(String);

impl LogicalId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Event,
    Outage,
    Storage,
    Recording,
    Test,
}

impl Lifecycle {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Outage => "outage",
            Self::Storage => "storage",
            Self::Recording => "recording",
            Self::Test => "test",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Preliminary,
    Enriched,
    Recovery,
}

#[derive(Debug, Clone)]
pub struct Transition {
    pub source_id: String,
    pub identity: String,
    pub lifecycle: Lifecycle,
    pub event_kind: Option<String>,
    pub group_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CooldownScope {
    Event,
    CameraEventKind,
    Group,
    Rule,
    Outage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cooldown {
    pub scope: CooldownScope,
    pub duration_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RulePolicy {
    pub rule_id: String,
    pub cooldowns: Vec<Cooldown>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CooldownKey {
    rule_id: String,
    scope: CooldownScope,
    value: String,
}

fn logical_id(rule: &RulePolicy, transition: &Transition) -> LogicalId {
    let mut hash = Sha256::new();
    for value in [
        rule.rule_id.as_str(),
        transition.source_id.as_str(),
        transition.identity.as_str(),
        transition.lifecycle.as_str(),
    ] {
        hash.update(value.len().to_be_bytes());
        hash.update(value.as_bytes());
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hash.finalize();
    let mut encoded = String::with_capacity("notification-".len() + digest.len() * 2);
    encoded.push_str("notification-");
    for byte in digest {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    LogicalId(encoded)
}

fn cooldown_keys(rule: &RulePolicy, transition: &Transition) -> Vec<(CooldownKey, u64)> {
    let mut keys = Vec::with_capacity(rule.cooldowns.len().max(transition.group_ids.len()));
    for cooldown in &rule.cooldowns {
        match cooldown.scope {
            CooldownScope::Event if transition.lifecycle == Lifecycle::Event => keys.push((
                CooldownKey {
                    rule_id: rule.rule_id.clone(),
                    scope: CooldownScope::Event,
                    value: format!("{}:{}", transition.source_id, transition.identity),
                },
                cooldown.duration_ms,
            )),
            CooldownScope::CameraEventKind => keys.push((
                CooldownKey {
                    rule_id: rule.rule_id.clone(),
                    scope: CooldownScope::CameraEventKind,
                    value: format!(
                        "{}:{}",
                        transition.source_id,
                        transition.event_kind.as_deref().unwrap_or("")
                    ),
                },
                cooldown.duration_ms,
            )),
            CooldownScope::Group => {
                keys.extend(transition.group_ids.iter().map(|group_id| {
                    (
                        CooldownKey {
                            rule_id: rule.rule_id.clone(),
                            scope: CooldownScope::Group,
                            value: group_id.clone(),
                        },
                        cooldown.duration_ms,
                    )
                }));
            }
            CooldownScope::Rule => keys.push((
                CooldownKey {
                    rule_id: rule.rule_id.clone(),
                    scope: CooldownScope::Rule,
                    value: rule.rule_id.clone(),
                },
                cooldown.duration_ms,
            )),
            CooldownScope::Outage if transition.lifecycle == Lifecycle::Outage => keys.push((
                CooldownKey {
                    rule_id: rule.rule_id.clone(),
                    scope: CooldownScope::Outage,
                    value: format!("{}:{}", transition.source_id, transition.identity),
                },
                cooldown.duration_ms,
            )),
            CooldownScope::Event | CooldownScope::Outage => {}
        }
    }
    keys
}

#[cfg(test)]
mod profile_suppression_tests {
    use std::{collections::BTreeSet, sync::mpsc};

    use super::{Handle, run, store::Store};

    #[test]
    fn timed_out_profile_suppression_is_not_applied_when_worker_resumes() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-notification-profile-timeout-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let store = Store::open(&path).unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let profile_suppression = std::sync::Arc::new(std::sync::Mutex::new(None));
        let handle = Handle {
            tx,
            metrics: store.metrics.clone(),
            profile_suppression: profile_suppression.clone(),
        };
        let caller = std::thread::spawn(move || {
            handle.set_profile_suppressed_sources_with_timeout(
                BTreeSet::from(["front-door".to_owned()]),
                None,
                std::time::Duration::from_millis(50),
            )
        });
        assert!(caller.join().unwrap().is_err());

        let worker = std::thread::spawn({
            let store = store.clone();
            move || run(store, rx, profile_suppression)
        });
        worker.join().unwrap();
        assert!(store.profile_suppressed_sources.read().unwrap().is_empty());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn newer_profile_suppression_skips_older_queued_request() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-notification-profile-supersession-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let store = Store::open(&path).unwrap();
        let (tx, rx) = mpsc::sync_channel(2);
        let profile_suppression = std::sync::Arc::new(std::sync::Mutex::new(None));
        let handle = Handle {
            tx: tx.clone(),
            metrics: store.metrics.clone(),
            profile_suppression: profile_suppression.clone(),
        };
        let older = std::thread::spawn({
            let handle = handle.clone();
            move || handle.set_profile_suppressed_sources(BTreeSet::from(["old".to_owned()]), None)
        });
        let old_command = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
        let newer = std::thread::spawn(move || {
            handle.set_profile_suppressed_sources(BTreeSet::from(["new".to_owned()]), None)
        });
        let new_command = rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
        tx.send(old_command).unwrap();
        tx.send(new_command).unwrap();
        drop(tx);
        let worker = std::thread::spawn({
            let store = store.clone();
            move || run(store, rx, profile_suppression)
        });
        assert!(older.join().unwrap().is_err());
        assert!(newer.join().unwrap().is_ok());
        worker.join().unwrap();
        assert_eq!(
            *store.profile_suppressed_sources.read().unwrap(),
            BTreeSet::from(["new".to_owned()])
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[cfg(test)]
mod performance {
    use std::{collections::BTreeSet, hint::black_box, time::Instant};

    use hdrhistogram::Histogram;

    use super::{
        Handle, Lifecycle, Runtime, Stage,
        model::{Candidate, Severity, Trigger},
    };

    const ITERATIONS: usize = 20_000;
    const PUBLISH_P95_BUDGET_NS: u64 = 100_000;

    #[test]
    #[ignore = "run with cargo test --release --lib notification_profile_suppression_latency -- --ignored --nocapture"]
    fn notification_profile_suppression_latency() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-notification-profile-benchmark-{}",
            uuid::Uuid::new_v4()
        ));
        let path = directory.join("config.toml");
        let runtime = Runtime::open(&path).unwrap();
        let handle = runtime.handle();
        let mut samples_ns = Vec::with_capacity(100);
        for index in 0..100 {
            let source_ids = if index % 2 == 0 {
                BTreeSet::from(["front-door".to_owned()])
            } else {
                BTreeSet::new()
            };
            let started = Instant::now();
            assert_eq!(
                handle
                    .set_profile_suppressed_sources(source_ids, None)
                    .unwrap(),
                0
            );
            samples_ns.push(elapsed_ns(started));
        }
        samples_ns.sort_unstable();
        println!(
            "notification_profile_suppression_latency iterations=100 p50_ns={} p95_ns={} max_ns={}",
            samples_ns[49], samples_ns[94], samples_ns[99]
        );
        runtime.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    #[ignore = "run with cargo test --release --lib notification_publish_latency -- --ignored --nocapture"]
    fn notification_publish_latency() {
        let (tx, rx) = std::sync::mpsc::sync_channel(ITERATIONS);
        let handle = Handle {
            tx,
            metrics: std::sync::Arc::new(super::NotificationMetrics::default()),
            profile_suppression: std::sync::Arc::new(std::sync::Mutex::new(None)),
        };
        let drain = std::thread::spawn(move || while rx.recv().is_ok() {});
        let candidate = Candidate {
            trigger: Trigger::EventCreated,
            source_id: "front-door".to_owned(),
            source_name: Some("Front Door".to_owned()),
            source_identity: "event-1".to_owned(),
            lifecycle: Lifecycle::Event,
            event_kind: Some("person".to_owned()),
            payload: None,
            group_ids: Vec::new(),
            zone: None,
            confidence: Some(0.9),
            attachment_path: None,
            canonical_attachment: None,
            icon_key: Some("person".to_owned()),
            image_available: false,
            duration_ms: None,
            severity: Severity::Info,
            reviewed: None,
            bookmarked: None,
            privacy_active: false,
            revision: 1,
            stage: Stage::Preliminary,
            occurred_at_ms: 1_000,
            deep_link: "/events?camera=front-door&event=event-1".to_owned(),
        };
        let mut baseline = Histogram::<u64>::new(3).unwrap();
        let mut publish = Histogram::<u64>::new(3).unwrap();
        for _ in 0..ITERATIONS {
            let started = Instant::now();
            black_box(candidate.clone());
            baseline.record(elapsed_ns(started)).unwrap();

            let started = Instant::now();
            handle.publish(candidate.clone());
            publish.record(elapsed_ns(started)).unwrap();
        }
        let publish_p95_ns = publish.value_at_quantile(0.95);
        println!(
            "notification_publish_latency iterations={ITERATIONS} baseline_p50_ns={} baseline_p95_ns={} publish_p50_ns={} publish_p95_ns={} delta_p95_ns={} budget_p95_ns={PUBLISH_P95_BUDGET_NS}",
            baseline.value_at_quantile(0.5),
            baseline.value_at_quantile(0.95),
            publish.value_at_quantile(0.5),
            publish_p95_ns,
            publish_p95_ns.saturating_sub(baseline.value_at_quantile(0.95)),
        );
        assert!(publish_p95_ns <= PUBLISH_P95_BUDGET_NS);
        drop(handle);
        drain.join().unwrap();
    }

    fn elapsed_ns(started: Instant) -> u64 {
        u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}
