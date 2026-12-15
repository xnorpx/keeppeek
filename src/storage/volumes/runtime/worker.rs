//! Runs bounded durable move jobs outside the recording writer.

use super::Manager;
use crate::storage::catalog::locations::{Reply, Request, moves::Page};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const QUEUE_CAPACITY: usize = 64;
const SCAN_LIMIT: usize = 4_096;
const PRIORITY_BURST_MAX: usize = 16;
const SCAN_INTERVAL: Duration = Duration::from_secs(60);
const FAILURE_BACKOFF_BASE: Duration = Duration::from_secs(1);
const UNINDEXED_BACKOFF_MAX: Duration = Duration::from_secs(3_600);

#[cfg(test)]
mod archive_tests;

#[derive(Clone)]
pub struct Handle {
    sender: SyncSender<()>,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MoveHandle")
    }
}

impl Handle {
    /// Wakes the journal scan after a recording finalizes its durable archive request.
    ///
    /// # Errors
    /// Returns an error if the worker stopped. Queued work stays in the catalog.
    pub fn scan(&self) -> anyhow::Result<()> {
        match self.sender.try_send(()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                tracing::debug!("move wakeup queue full; journal scan will recover it");
            }
            Err(TrySendError::Disconnected(_)) => {
                anyhow::bail!("move worker stopped; admitted job remains journaled")
            }
        }
        Ok(())
    }
}

pub struct Worker {
    handle: Handle,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MoveWorker")
    }
}

impl Worker {
    /// Starts one worker thread without holding a queue sender, so it cannot keep the queue alive.
    ///
    /// # Errors
    /// Returns an error if the operating system refuses the thread.
    pub fn start(manager: Manager) -> anyhow::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancellation = Arc::clone(&cancelled);
        let thread = thread::Builder::new()
            .name("volume-mover".into())
            .spawn(move || run(manager, receiver, &cancellation))?;
        Ok(Self {
            handle: Handle { sender },
            cancelled,
            thread: Some(thread),
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Cancels work and joins the actual worker before its catalog can close.
    ///
    /// # Errors
    /// Returns an error if the worker panicked.
    pub fn shutdown(mut self) -> anyhow::Result<()> {
        self.stop()
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.cancelled.store(true, Ordering::Release);
        if let Some(worker) = self.thread.take() {
            worker
                .join()
                .map_err(|_| anyhow::anyhow!("volume move worker panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            tracing::error!(%error, "volume move worker shutdown failed");
        }
    }
}

struct SafetyCleanupTracker {
    files_removed: u64,
    bytes_removed: u64,
    active: bool,
}

impl SafetyCleanupTracker {
    const fn new() -> Self {
        Self {
            files_removed: 0,
            bytes_removed: 0,
            active: false,
        }
    }

    fn record(
        &mut self,
        manager: &Manager,
        event: Option<(crate::storage::safety::StorageCleanupReason, u64)>,
    ) {
        let Some((reason, bytes)) = event else {
            return;
        };
        let Some(safety) = manager.safety_health() else {
            return;
        };
        if !self.active {
            safety.cleanup_started(reason);
            self.active = true;
            self.files_removed = 0;
            self.bytes_removed = 0;
        }
        self.files_removed = self.files_removed.saturating_add(1);
        self.bytes_removed = self.bytes_removed.saturating_add(bytes);
        safety.cleanup_progress(bytes);
    }

    fn finish(&mut self, manager: &Manager) {
        if !self.active {
            return;
        }
        if let Some(safety) = manager.safety_health() {
            safety.cleanup_finished(self.files_removed, self.bytes_removed);
        }
        self.active = false;
        self.files_removed = 0;
        self.bytes_removed = 0;
    }
}

fn run(manager: Manager, receiver: Receiver<()>, cancelled: &AtomicBool) {
    let mut scan = Scan::new();
    let mut cleanup = SafetyCleanupTracker::new();
    // Run until shutdown, handling one wakeup and one journal item per turn.
    while !cancelled.load(Ordering::Acquire) {
        let mut worked = false;
        if receiver.try_recv().is_ok()
            || manager.inner.rescan_requested.swap(false, Ordering::AcqRel)
        {
            scan.wake();
            scan.enqueue_priority(manager.take_priority_operations(), Instant::now());
        }
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        match scan.next(&manager) {
            Ok(Some(id)) => {
                let now = Instant::now();
                if scan.is_backed_off(&id, now) {
                    continue;
                }
                let first_failure = !scan.has_logged_failure(&id);
                let result = run_job(&manager, &id, cancelled, first_failure);
                cleanup.record(&manager, result.cleanup_event);
                scan.record_outcome(&id, result.outcome, Instant::now());
                if let Some(follow_up) = result.follow_up {
                    scan.enqueue_priority(vec![follow_up], Instant::now());
                } else {
                    cleanup.finish(&manager);
                }
                worked = true;
            }
            Ok(None) => cleanup.finish(&manager),
            Err(error) => {
                cleanup.finish(&manager);
                scan.defer();
                tracing::warn!(%error, "volume move journal scan failed");
            }
        }
        if !worked {
            match receiver.recv_timeout(scan.idle_wait(Instant::now())) {
                Ok(()) => scan.wake(),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    cleanup.finish(&manager);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobOutcome {
    Completed,
    Deferred,
    Failed,
    Unindexed,
    Unrecoverable,
}

#[derive(Debug, PartialEq, Eq)]
struct RunOutcome {
    outcome: JobOutcome,
    follow_up: Option<String>,
    cleanup_event: Option<(crate::storage::safety::StorageCleanupReason, u64)>,
}

impl RunOutcome {
    const fn simple(outcome: JobOutcome) -> Self {
        Self {
            outcome,
            follow_up: None,
            cleanup_event: None,
        }
    }
}

#[cfg(test)]
fn process(manager: &Manager, id: &str, cancelled: &AtomicBool) {
    let _ = run_job(manager, id, cancelled, true);
}

fn run_job(
    manager: &Manager,
    id: &str,
    cancelled: &AtomicBool,
    warn_on_failure: bool,
) -> RunOutcome {
    if cancelled.load(Ordering::Acquire) {
        return RunOutcome::simple(JobOutcome::Deferred);
    }
    if matches!(
        manager.inner.catalog.reader_leases().is_move_active(id),
        Ok(true)
    ) {
        return RunOutcome::simple(JobOutcome::Deferred);
    }
    match execute(manager, id, cancelled) {
        Ok(result) => result,
        Err(error) => {
            if cancelled.load(Ordering::Acquire)
                || error.is::<crate::storage::catalog::readers::MoveWorkerActive>()
            {
                return RunOutcome::simple(JobOutcome::Deferred);
            }
            if error.is::<super::recording_recovery::UnindexedRecordingBytes>() {
                if warn_on_failure {
                    tracing::warn!(
                        job_id = id,
                        %error,
                        "volume move attempt failed; backing off further unindexed recovery checks"
                    );
                } else {
                    tracing::debug!(
                        job_id = id,
                        %error,
                        "volume move attempt failed; unindexed recovery still backed off"
                    );
                }
                return RunOutcome::simple(JobOutcome::Unindexed);
            }
            if error.is::<super::recording_recovery::UnrecoverableRecording>() {
                if warn_on_failure {
                    tracing::warn!(
                        job_id = id,
                        %error,
                        "volume move recovery mismatch; backing off further recovery checks"
                    );
                } else {
                    tracing::debug!(
                        job_id = id,
                        %error,
                        "volume move recovery mismatch; recovery still backed off"
                    );
                }
                return RunOutcome::simple(JobOutcome::Unrecoverable);
            }
            if warn_on_failure {
                tracing::warn!(job_id = id, %error, "volume move attempt failed; journal retained for next scan");
            } else {
                tracing::debug!(job_id = id, %error, "volume move attempt failed; retry backed off");
            }
            RunOutcome::simple(JobOutcome::Failed)
        }
    }
}

fn execute(manager: &Manager, id: &str, cancelled: &AtomicBool) -> anyhow::Result<RunOutcome> {
    if manager.recover_pending_recording(id)? || manager.recover_pending_image(id)? {
        return Ok(RunOutcome::simple(JobOutcome::Completed));
    }
    match manager.step_recording_retirement(id)? {
        super::recording_retention::RetirementStep::Completed {
            follow_up,
            reason,
            bytes_removed,
        } => {
            let safety_reason = (bytes_removed > 0)
                .then(|| {
                    use crate::storage::{
                        catalog::locations::recordings::Reason, safety::StorageCleanupReason,
                    };
                    match reason {
                        Reason::DiskPressure => Some(StorageCleanupReason::FilesystemHeadroom),
                        Reason::Capacity => Some(
                            manager
                                .safety_retention_target()
                                .map_or(StorageCleanupReason::ArchiveCap, |target| target.reason),
                        ),
                        Reason::Expiry => None,
                    }
                })
                .flatten();
            return Ok(RunOutcome {
                outcome: JobOutcome::Completed,
                follow_up,
                cleanup_event: safety_reason.map(|cleanup| (cleanup, bytes_removed)),
            });
        }
        super::recording_retention::RetirementStep::Deferred => {
            return Ok(RunOutcome::simple(JobOutcome::Deferred));
        }
        super::recording_retention::RetirementStep::NotFound => {}
    }
    if manager.finish_export_retirement(id)? || manager.retire_unused_image(id)? {
        return Ok(RunOutcome::simple(JobOutcome::Completed));
    }
    match manager.admit_archive(id)? {
        super::archive::ArchiveStep::Completed => {
            return Ok(RunOutcome::simple(JobOutcome::Completed));
        }
        super::archive::ArchiveStep::NotPending | super::archive::ArchiveStep::Admitted => {}
    }
    let Reply::OptionalMove(job) = manager
        .inner
        .catalog
        .volume_location_read_only_retried(Request::FindMove(id.to_owned()), None)?
    else {
        anyhow::bail!("invalid move journal reply");
    };
    let Some(job) = job else {
        return Ok(RunOutcome::simple(JobOutcome::Completed));
    };
    if job.cancellation_requested {
        manager.finish_cancelled_move(id)?;
        return Ok(RunOutcome::simple(JobOutcome::Completed));
    }
    match job.phase.as_str() {
        "reserved" | "verified" | "file_published" => {
            manager.resume_move(id, || cancelled.load(Ordering::Acquire))?;
            if !cancelled.load(Ordering::Acquire) {
                manager.retire_move(id)?;
            }
        }
        "published" | "retiring" | "complete" => {
            manager.retire_move(id)?;
        }
        "cancelled" => {}
        _ => anyhow::bail!("unknown move phase"),
    }
    Ok(RunOutcome::simple(JobOutcome::Completed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureKind {
    Transient,
    Unindexed,
    Unrecoverable,
}

#[derive(Clone, Copy, Debug)]
struct FailureState {
    attempts: u32,
    retry_after: Instant,
    kind: FailureKind,
    warned: bool,
}

struct Scan {
    after: Option<String>,
    priority_pending: VecDeque<String>,
    priority_burst: usize,
    pending: VecDeque<String>,
    seen: usize,
    next: Instant,
    active: bool,
    rescan_after_pass: bool,
    failures: HashMap<String, FailureState>,
    pass_seen: HashSet<String>,
}

impl Scan {
    fn new() -> Self {
        Self {
            after: None,
            priority_pending: VecDeque::new(),
            priority_burst: 0,
            pending: VecDeque::new(),
            seen: 0,
            next: Instant::now(),
            active: false,
            rescan_after_pass: false,
            failures: HashMap::new(),
            pass_seen: HashSet::new(),
        }
    }

    fn wake(&mut self) {
        self.rescan_after_pass |= self.active || self.after.is_some();
        self.next = Instant::now();
    }

    fn enqueue_priority(&mut self, operations: Vec<String>, now: Instant) {
        for operation in operations {
            if self.priority_pending.len() >= super::recording_retention::PRIORITY_OPERATIONS_MAX {
                break;
            }
            if !self.is_backed_off(&operation, now)
                && !self
                    .priority_pending
                    .iter()
                    .any(|existing| existing == &operation)
            {
                self.priority_pending.push_front(operation);
            }
        }
    }

    fn defer(&mut self) {
        self.active = false;
        self.pending.clear();
        self.next = Instant::now() + SCAN_INTERVAL;
        if let Some(earliest_retry) = self
            .failures
            .values()
            .filter_map(|state| {
                (state.attempts > 0 && state.kind == FailureKind::Transient)
                    .then_some(state.retry_after)
            })
            .min()
        {
            self.next = self.next.min(earliest_retry);
        }
    }

    fn is_backed_off(&self, id: &str, now: Instant) -> bool {
        self.failures
            .get(id)
            .is_some_and(|state| now < state.retry_after)
    }

    fn has_logged_failure(&self, id: &str) -> bool {
        self.failures.get(id).is_some_and(|state| state.warned)
    }

    #[cfg(test)]
    fn has_logged_unindexed(&self, id: &str) -> bool {
        self.failures
            .get(id)
            .is_some_and(|state| state.kind == FailureKind::Unindexed && state.warned)
    }

    fn record_outcome(&mut self, id: &str, outcome: JobOutcome, now: Instant) {
        let kind = match outcome {
            JobOutcome::Completed | JobOutcome::Deferred => {
                // ponytail: Deferred jobs hold an active lease; keep periodic SCAN_INTERVAL
                // cadence instead of 1 Hz scans, and clear backoff so lease-release wakes act now.
                self.failures.remove(id);
                return;
            }
            JobOutcome::Failed => FailureKind::Transient,
            JobOutcome::Unindexed => FailureKind::Unindexed,
            JobOutcome::Unrecoverable => FailureKind::Unrecoverable,
        };
        if self.failures.len() >= SCAN_LIMIT && !self.failures.contains_key(id) {
            return;
        }
        let prev = self.failures.get(id).copied();
        let attempts = match prev {
            Some(state) if state.kind == kind => state.attempts.saturating_add(1),
            _ => 1,
        };
        let delay = match kind {
            FailureKind::Unindexed | FailureKind::Unrecoverable => {
                let shift = attempts.saturating_sub(1).min(6);
                SCAN_INTERVAL
                    .saturating_mul(1 << shift)
                    .min(UNINDEXED_BACKOFF_MAX)
            }
            FailureKind::Transient => {
                let shift = attempts.saturating_sub(1).min(12);
                FAILURE_BACKOFF_BASE
                    .saturating_mul(1 << shift)
                    .min(UNINDEXED_BACKOFF_MAX)
            }
        };
        self.failures.insert(
            id.to_owned(),
            FailureState {
                attempts,
                retry_after: now + delay,
                kind,
                warned: true,
            },
        );
    }

    fn idle_wait(&self, now: Instant) -> Duration {
        const IDLE_POLL_MAX: Duration = Duration::from_millis(250);
        if self.active || self.next <= now {
            return IDLE_POLL_MAX;
        }
        self.next.saturating_duration_since(now).min(IDLE_POLL_MAX)
    }

    fn start_pass(&mut self, manager: &Manager) -> anyhow::Result<bool> {
        if Instant::now() < self.next {
            return Ok(false);
        }
        manager.recover_roots()?;
        self.priority_burst = 0;
        let mut priority = manager.take_priority_operations();
        priority.extend(manager.collect_priority_retirements());
        self.enqueue_priority(priority, Instant::now());
        self.seen = 0;
        if self.after.is_none() {
            self.pass_seen.clear();
        }
        self.active = true;
        Ok(true)
    }

    fn next(&mut self, manager: &Manager) -> anyhow::Result<Option<String>> {
        if !self.active && !self.start_pass(manager)? {
            return Ok(None);
        }
        if self.priority_burst < PRIORITY_BURST_MAX
            && let Some(id) = self.priority_pending.pop_front()
        {
            self.priority_burst += 1;
            return Ok(Some(id));
        }
        if let Some(id) = self.pending.pop_front() {
            self.priority_burst = 0;
            return Ok(Some(id));
        }
        if self.seen >= SCAN_LIMIT {
            self.defer();
            return Ok(None);
        }
        let Reply::PendingMoves(jobs) = manager.inner.catalog.volume_location_read_only_retried(
            Request::PendingMoves(Page {
                after: self.after.clone(),
                limit: QUEUE_CAPACITY as u16,
                include_terminal: false,
            }),
            None,
        )?
        else {
            anyhow::bail!("invalid move scan reply");
        };
        anyhow::ensure!(
            jobs.len() <= QUEUE_CAPACITY,
            "move scan exceeded its page budget"
        );
        if jobs.is_empty() {
            self.after = None;
            self.failures.retain(|id, _| self.pass_seen.contains(id));
            self.pass_seen.clear();
            self.defer();
            // ponytail: Coalesce wakes without restarting a pass or starving later jobs.
            if std::mem::take(&mut self.rescan_after_pass) || !self.priority_pending.is_empty() {
                self.next = Instant::now();
            }
            return Ok(None);
        }
        self.after = jobs.last().cloned();
        self.seen += jobs.len();
        for id in &jobs {
            if self.pass_seen.len() < SCAN_LIMIT {
                self.pass_seen.insert(id.clone());
            }
        }
        self.pending.extend(jobs);
        self.priority_burst = 0;
        Ok(self.pending.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::super::movement_tests::fixture;
    use super::*;

    #[test]
    fn wake_during_a_pass_revisits_work_before_periodic_delay() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let mut scan = Scan::new();
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id.clone()));
        // The job stays pending, and a wake signals a state change behind the cursor.
        scan.wake();
        assert_eq!(scan.next(&fixture.manager)?, None);
        assert_eq!(scan.after, None);
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id));
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn failed_pass_retains_source_and_a_later_pass_completes() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let mut configuration = fixture.manager.inner.configuration.clone();
        configuration.volumes[1].state = crate::storage::volumes::VolumeState::ReadOnly;
        let unavailable = Manager::new(configuration.clone(), fixture.catalog.handle())?;
        let cancelled = AtomicBool::new(false);
        process(&unavailable, &fixture.job_id, &cancelled);
        assert!(fixture.source_path.exists());
        assert!(!fixture.destination.path.exists());
        let Reply::Move(job) = fixture
            .catalog
            .handle()
            .volume_location(Request::Move(fixture.job_id.clone()))?
        else {
            anyhow::bail!("pending move disappeared");
        };
        assert_eq!(job.phase, "reserved");
        assert_eq!(
            fixture
                .catalog
                .handle()
                .volume_location(Request::Lookup(fixture.source.object.clone()))?,
            Reply::Location(Some(fixture.source.clone()))
        );
        configuration.volumes[1].state = crate::storage::volumes::VolumeState::Enabled;
        let available = Manager::new(configuration, fixture.catalog.handle())?;
        process(&available, &fixture.job_id, &cancelled);
        let Reply::Location(Some(location)) = fixture
            .catalog
            .handle()
            .volume_location(Request::Lookup(fixture.source.object.clone()))?
        else {
            anyhow::bail!("published location disappeared");
        };
        assert_eq!(location.volume, "secondary");
        assert_eq!(location.digest, fixture.source.digest);
        assert!(fixture.destination.path.exists());
        assert!(!fixture.source_path.exists());
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn journal_scan_recovers_jobs_without_any_queue_wakeup() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let mut scan = Scan::new();
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id));
        assert_eq!(scan.next(&fixture.manager)?, None);
        assert!(!scan.active);
        assert!(scan.next > Instant::now());
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn scan_budget_resumes_after_its_cursor_before_wrapping() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let mut scan = Scan::new();
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id.clone()));
        scan.seen = SCAN_LIMIT;
        assert_eq!(scan.next(&fixture.manager)?, None);
        assert_eq!(scan.after, Some(fixture.job_id.clone()));
        scan.next = Instant::now();
        assert_eq!(scan.next(&fixture.manager)?, None);
        assert_eq!(scan.after, None);
        scan.next = Instant::now();
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id));
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn startup_worker_publishes_durable_job_and_joins_before_catalog_shutdown() -> anyhow::Result<()>
    {
        let fixture = fixture()?;
        let worker = Worker::start(fixture.manager.clone())?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let Reply::Location(Some(location)) = fixture
                .catalog
                .handle()
                .volume_location(Request::Lookup(fixture.source.object.clone()))?
            else {
                anyhow::bail!("recording location disappeared");
            };
            if location.volume == "secondary" {
                break;
            }
            anyhow::ensure!(Instant::now() < deadline, "background move did not publish");
            thread::sleep(Duration::from_millis(10));
        }
        let stopped = Arc::clone(&worker.cancelled);
        worker.shutdown()?;
        assert!(stopped.load(Ordering::Acquire));
        let _lease = fixture
            .catalog
            .handle()
            .claim_volume_move(&fixture.job_id)?;
        assert!(fixture.destination.path.exists());
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn cancelled_job_is_not_started_by_the_background_worker() -> anyhow::Result<()> {
        let fixture = fixture()?;
        fixture
            .catalog
            .handle()
            .volume_location(Request::AdvanceMove(
                crate::storage::catalog::locations::moves::Step::Cancel(fixture.job_id.clone()),
            ))?;
        execute(&fixture.manager, &fixture.job_id, &AtomicBool::new(false))?;
        assert!(!fixture.destination.path.exists());
        assert!(!fixture.destination.path.with_extension("tmp").exists());
        assert!(fixture.source_path.exists());
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn process_skips_actively_leased_operation_without_warning_or_catalog_churn()
    -> anyhow::Result<()> {
        use std::sync::atomic::AtomicUsize;
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct Warnings(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for Warnings {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if *event.metadata().level() == tracing::Level::WARN {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let fixture = fixture()?;
        let _lease = fixture
            .catalog
            .handle()
            .claim_volume_move(&fixture.job_id)?;
        let warnings = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
        let cancelled = AtomicBool::new(false);
        tracing::subscriber::with_default(subscriber, || {
            process(&fixture.manager, &fixture.job_id, &cancelled);
        });
        assert_eq!(warnings.load(Ordering::Relaxed), 0);
        assert!(!fixture.destination.path.exists());
        let direct = execute(&fixture.manager, &fixture.job_id, &cancelled).unwrap_err();
        assert!(direct.is::<crate::storage::catalog::readers::MoveWorkerActive>());
        fixture.catalog.shutdown();
        // Calling process while lease remains active does not query the stopped catalog or warn.
        let warnings_after_stop = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(Warnings(warnings_after_stop.clone()));
        tracing::subscriber::with_default(subscriber, || {
            process(&fixture.manager, &fixture.job_id, &cancelled);
        });
        assert_eq!(warnings_after_stop.load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    fn execute_skips_non_pending_id_without_move_row_cleanly() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let missing_id = uuid::Uuid::new_v4().to_string();
        execute(&fixture.manager, &missing_id, &AtomicBool::new(false))?;
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn scan_failure_backoff_skips_immediate_retries_and_resets_on_completion() {
        let mut scan = Scan::new();
        let now = Instant::now();
        assert!(!scan.is_backed_off("job-1", now));

        scan.record_outcome("job-1", JobOutcome::Failed, now);
        assert!(scan.is_backed_off("job-1", now + Duration::from_millis(500)));
        assert!(!scan.is_backed_off("job-1", now + FAILURE_BACKOFF_BASE));

        scan.record_outcome("job-1", JobOutcome::Failed, now + FAILURE_BACKOFF_BASE);
        assert!(scan.is_backed_off(
            "job-1",
            now + FAILURE_BACKOFF_BASE + Duration::from_millis(1_500),
        ));
        assert!(!scan.is_backed_off("job-1", now + FAILURE_BACKOFF_BASE * 3));

        scan.record_outcome(
            "job-1",
            JobOutcome::Completed,
            now + FAILURE_BACKOFF_BASE * 3,
        );
        assert!(!scan.is_backed_off("job-1", now + FAILURE_BACKOFF_BASE * 3));
    }

    #[test]
    fn deferred_active_lease_keeps_scan_idle_interval_without_growing_failures() {
        let mut scan = Scan::new();
        let now = Instant::now();
        for index in 0..=SCAN_LIMIT {
            let id = format!("active-recording-{index}");
            scan.record_outcome(&id, JobOutcome::Deferred, now);
            assert!(!scan.is_backed_off(&id, now));
        }
        assert!(scan.failures.is_empty());

        let before_defer = Instant::now();
        scan.defer();
        assert!(
            scan.next >= before_defer + SCAN_INTERVAL - Duration::from_millis(50),
            "deferred active leases must not shorten periodic scan interval: {:?}",
            scan.next.saturating_duration_since(before_defer)
        );
    }

    #[test]
    fn unindexed_backoff_caps_at_one_hour_persists_across_wake_and_warns_once() -> anyhow::Result<()>
    {
        use std::sync::atomic::AtomicUsize;
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct Warnings(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for Warnings {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if *event.metadata().level() == tracing::Level::WARN {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let mut scan = Scan::new();
        let now = Instant::now();
        assert!(!scan.has_logged_unindexed("unindexed-1"));
        scan.record_outcome("unindexed-1", JobOutcome::Unindexed, now);
        assert!(scan.has_logged_unindexed("unindexed-1"));
        assert!(scan.is_backed_off("unindexed-1", now + Duration::from_secs(30)));
        assert!(!scan.is_backed_off("unindexed-1", now + SCAN_INTERVAL));

        // New-recording wakes must not discard unindexed recovery backoff.
        scan.wake();
        assert!(scan.is_backed_off("unindexed-1", now + Duration::from_secs(30)));

        // Unindexed backoff remains bounded by UNINDEXED_BACKOFF_MAX (1h).
        for step in 1..10 {
            scan.record_outcome(
                "unindexed-1",
                JobOutcome::Unindexed,
                now + Duration::from_secs(step * 10),
            );
        }
        assert!(scan.is_backed_off("unindexed-1", now + UNINDEXED_BACKOFF_MAX));
        assert!(!scan.is_backed_off(
            "unindexed-1",
            now + Duration::from_secs(90) + UNINDEXED_BACKOFF_MAX + Duration::from_secs(1)
        ));

        let before_defer = Instant::now();
        scan.defer();
        assert!(
            scan.next >= before_defer + SCAN_INTERVAL - Duration::from_millis(50),
            "unindexed backoff must keep periodic scan cadence: {:?}",
            scan.next.saturating_duration_since(before_defer)
        );

        // Check that WARN fires on the first Unindexed failure and is suppressed afterward.
        let fixture = super::super::movement_tests::fixture()?;
        let object = crate::storage::catalog::locations::Object {
            kind: crate::storage::catalog::locations::Kind::Recording,
            id: uuid::Uuid::new_v4().to_string(),
        };
        let reservation = fixture
            .manager
            .reserve(
                crate::storage::volumes::VolumeRole::Active,
                "camera",
                &[],
                object,
                64,
            )?
            .unwrap();
        let operation = reservation.operation.clone();
        let mut writer = reservation.open()?;
        std::io::Write::write_all(&mut writer, b"unindexed payload without fragment index")?;
        drop(writer);

        let warnings = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
        let cancelled = AtomicBool::new(false);
        let mut live_scan = Scan::new();
        tracing::subscriber::with_default(subscriber, || {
            let first = run_job(
                &fixture.manager,
                &operation,
                &cancelled,
                !live_scan.has_logged_unindexed(&operation),
            );
            assert_eq!(first.outcome, JobOutcome::Unindexed);
            live_scan.record_outcome(&operation, first.outcome, Instant::now());

            let second = run_job(
                &fixture.manager,
                &operation,
                &cancelled,
                !live_scan.has_logged_unindexed(&operation),
            );
            assert_eq!(second.outcome, JobOutcome::Unindexed);
        });
        assert_eq!(warnings.load(Ordering::Relaxed), 1);

        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn unrecoverable_recovery_mismatch_backs_off_up_to_one_hour_and_warns_once()
    -> anyhow::Result<()> {
        use crate::storage::{
            MediaFrame, RecordingFrame, RecordingStreamIdentity, VideoCodec, VideoFrame,
            medium_term::MediumTermWriter,
        };
        use bytes::Bytes;
        use std::sync::atomic::AtomicUsize;
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct Warnings(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for Warnings {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if *event.metadata().level() == tracing::Level::WARN {
                    self.0.fetch_add(1, Ordering::Relaxed);
                }
            }
        }

        let (root, catalog, manager) = super::super::tests::fixture(2 * 1_048_576)?;
        let object = crate::storage::catalog::locations::Object {
            kind: crate::storage::catalog::locations::Kind::Recording,
            id: uuid::Uuid::new_v4().to_string(),
        };
        let reservation = manager
            .reserve(
                crate::storage::volumes::VolumeRole::Active,
                "camera",
                &[],
                object.clone(),
                1,
            )?
            .unwrap();
        let operation = reservation.operation.clone();
        let path = reservation.path().to_path_buf();
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_reservation(
            reservation,
            object.id,
            RecordingStreamIdentity::legacy("camera/main"),
            start,
            1,
            catalog.handle(),
        )?;
        for seconds in 0..3 {
            let timestamp = Duration::from_secs(seconds);
            writer.append_one(RecordingFrame {
                source_rtp: None,
                received_at: start + timestamp,
                timestamp: Some(timestamp),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: true,
                    width: 320,
                    height: 240,
                    data: Bytes::from_static(&[
                        0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4,
                        0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65,
                    ]),
                }),
            })?;
        }
        drop(writer);

        // Overwrite bytes with zeros to force deterministic validate_index/container mismatch.
        let len = usize::try_from(std::fs::metadata(&path)?.len())?;
        std::fs::write(&path, vec![0_u8; len])?;

        let warnings = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(Warnings(warnings.clone()));
        let cancelled = AtomicBool::new(false);
        let mut scan = Scan::new();
        let now = Instant::now();
        tracing::subscriber::with_default(subscriber, || {
            let first = run_job(
                &manager,
                &operation,
                &cancelled,
                !scan.has_logged_failure(&operation),
            );
            assert_eq!(first.outcome, JobOutcome::Unrecoverable);
            scan.record_outcome(&operation, first.outcome, now);
            assert!(scan.has_logged_failure(&operation));
            assert!(scan.is_backed_off(&operation, now + Duration::from_secs(30)));

            let second = run_job(
                &manager,
                &operation,
                &cancelled,
                !scan.has_logged_failure(&operation),
            );
            assert_eq!(second.outcome, JobOutcome::Unrecoverable);
            scan.record_outcome(&operation, second.outcome, now + SCAN_INTERVAL);
        });
        assert_eq!(warnings.load(Ordering::Relaxed), 1);

        // Escalates exponentially up to UNINDEXED_BACKOFF_MAX (1h) and survives wake().
        for step in 2..10 {
            scan.record_outcome(
                &operation,
                JobOutcome::Unrecoverable,
                now + Duration::from_secs(step * 100),
            );
        }
        scan.wake();
        assert!(scan.is_backed_off(&operation, now + UNINDEXED_BACKOFF_MAX));
        scan.defer();
        assert!(scan.next >= Instant::now() + SCAN_INTERVAL - Duration::from_millis(50));

        drop(manager);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
        Ok(())
    }

    #[test]
    fn priority_retirements_yield_to_normal_journal_work_after_burst_limit() -> anyhow::Result<()> {
        let fixture = fixture()?;
        let mut scan = Scan::new();
        let now = Instant::now();
        let priority_ops: Vec<String> = (0..=PRIORITY_BURST_MAX)
            .map(|index| format!("prio-{index}"))
            .collect();
        scan.enqueue_priority(priority_ops, now);
        for step in 0..PRIORITY_BURST_MAX {
            let next = scan.next(&fixture.manager)?.expect("priority job");
            assert!(next.starts_with("prio-"), "step {step} got {next}");
        }
        assert_eq!(scan.next(&fixture.manager)?, Some(fixture.job_id));
        assert!(
            scan.next(&fixture.manager)?
                .is_some_and(|op| op.starts_with("prio-"))
        );
        fixture.catalog.shutdown();
        Ok(())
    }

    #[test]
    fn reader_lease_blocked_retirement_defers_without_rescan_spin() -> anyhow::Result<()> {
        use crate::storage::catalog::locations::recordings::Reason;
        let (root, catalog, manager) = crate::storage::volumes::runtime::tests::fixture(64)?;
        let (object, _) = super::super::recording_retention_tests::recording_with_bytes(
            &manager, &catalog, 1_000, true, 32,
        )?;
        let (_fragments, reader) =
            catalog
                .handle()
                .leased_media_fragments_in_range("camera/main", 1_000, 1_100)?;
        let crate::storage::catalog::locations::Reply::RecordingRetirement(Some(job)) = catalog
            .handle()
            .volume_location(Request::RecordingRetention(
                crate::storage::catalog::locations::recordings::Action::Begin {
                    volume: "primary".into(),
                    reason: Reason::Capacity,
                },
            ))?
        else {
            anyhow::bail!("expected pending retirement");
        };
        assert_eq!(job.location.object.id, object.id);

        let mut scan = Scan::new();
        let first = scan.next(&manager)?;
        assert_eq!(first, Some(job.operation.clone()));
        let cancelled = AtomicBool::new(false);
        let result = run_job(&manager, &job.operation, &cancelled, true);
        assert_eq!(result.outcome, JobOutcome::Deferred);
        assert_eq!(result.follow_up, None);
        scan.record_outcome(&job.operation, result.outcome, Instant::now());
        assert!(!manager.inner.rescan_requested.load(Ordering::Acquire));
        assert!(manager.take_priority_operations().is_empty());
        assert_eq!(scan.next(&manager)?, None);
        assert!(scan.idle_wait(Instant::now()) > Duration::ZERO);

        drop(reader);
        drop(manager);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
        Ok(())
    }
}
