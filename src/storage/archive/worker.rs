//! Runs one bounded archive transfer outside camera ingest and writer completion.

use super::{
    filesystem::FilesystemArchiveTarget,
    settings::Settings,
    target::{ArchiveTarget, ObjectId, Work},
};
use crate::storage::catalog::{
    RecordingCatalogHandle,
    archive::{Admission, Binding, Job, Reply, Request},
};
use crate::storage::volumes::root::Root;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

mod cleanup;
#[cfg(test)]
mod tests;
mod transfer;

const PAGE_SIZE: u16 = 64;
const SCAN_INTERVAL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct Health {
    pub available: bool,
    pub message: Option<&'static str>,
    pub probe_pending: bool,
}

#[derive(Debug)]
struct Active {
    id: String,
    cancelled: Arc<AtomicBool>,
}

#[derive(Debug)]
struct Shared {
    stopped: AtomicBool,
    health: Mutex<Health>,
    active: Mutex<Option<Active>>,
}

#[derive(Debug)]
enum Command {
    Wake,
    Probe { deadline: Instant },
}

#[derive(Clone)]
pub struct Handle {
    pub(super) settings: Arc<Settings>,
    pub(super) catalog: RecordingCatalogHandle,
    sender: SyncSender<Command>,
    shared: Arc<Shared>,
}

pub struct Worker {
    handle: Handle,
    thread: Option<JoinHandle<()>>,
}

struct Context {
    settings: Arc<Settings>,
    catalog: RecordingCatalogHandle,
    shared: Arc<Shared>,
    saved_configuration: Option<(std::path::PathBuf, Arc<Mutex<()>>)>,
}

struct Scan {
    after: String,
    candidates_after: String,
    pending: VecDeque<Job>,
    jobs_active: bool,
    candidates_active: bool,
    legacy_active: bool,
    include_failed: bool,
    rescan: bool,
    bound: bool,
    next_periodic: Instant,
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArchiveHandle")
            .field("health", &self.health())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ArchiveWorker")
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

impl Handle {
    pub(crate) fn ensure_recovery_binding(&self, next: Option<&Settings>) -> anyhow::Result<()> {
        self.catalog.ensure_archive_recovery_binding(next)
    }

    pub(crate) fn deletion_policy(
        &self,
    ) -> anyhow::Result<crate::storage::catalog::archive::deletion::Policy> {
        self.enabled()?;
        crate::storage::catalog::archive::deletion::Policy::from_settings(&self.settings)
    }

    pub(crate) fn deletion(
        &self,
        request: crate::storage::catalog::archive::deletion::Request,
    ) -> anyhow::Result<crate::storage::catalog::archive::deletion::Plan> {
        self.enabled()?;
        let Reply::Deletion(plan) = self.catalog.archive(Request::Deletion(request))? else {
            anyhow::bail!("invalid archive deletion reply")
        };
        if plan.confirmed {
            self.scan()?;
        }
        Ok(*plan)
    }

    pub(crate) fn target_id(&self) -> &str {
        &self.settings.target_id
    }

    pub(crate) fn enqueue(
        &self,
        recording_id: &str,
        kind: &str,
        job_id: &str,
    ) -> anyhow::Result<Job> {
        self.enabled()?;
        ObjectId::parse(job_id)?;
        anyhow::ensure!(
            !recording_id.is_empty() && recording_id.len() <= 256,
            "invalid archive source ID"
        );
        let job = admit(&self.settings, &self.catalog, recording_id, kind, job_id)?;
        self.scan()?;
        Ok(job)
    }

    pub(crate) fn get(&self, job_id: &str) -> anyhow::Result<Job> {
        ObjectId::parse(job_id)?;
        self.catalog.archive_job(job_id)
    }

    pub(crate) fn enqueue_export(
        &self,
        artifact_id: &str,
        archive_job_id: &str,
        original_export_job_id: &str,
        metadata_json: &str,
    ) -> anyhow::Result<Job> {
        self.enabled()?;
        ObjectId::parse(archive_job_id)?;
        let mut admission = admission(&self.settings, artifact_id, "export", archive_job_id);
        admission.export_job_id = Some(original_export_job_id.into());
        admission.export_metadata = Some(metadata_json.into());
        let job = enqueue_admission(&self.catalog, admission)?;
        self.scan()?;
        Ok(job)
    }

    pub(crate) fn list(&self, after: &str, limit: u16) -> anyhow::Result<Vec<Job>> {
        let Reply::Jobs(jobs) = self.catalog.archive(Request::List {
            after: after.into(),
            limit,
        })?
        else {
            anyhow::bail!("invalid archive list reply");
        };
        Ok(jobs)
    }

    pub(crate) fn retry(&self, job_id: &str) -> anyhow::Result<Job> {
        self.enabled()?;
        ObjectId::parse(job_id)?;
        self.catalog.archive(Request::Retry(job_id.into()))?;
        self.scan()?;
        self.get(job_id)
    }

    pub(crate) fn restore(&self, job_id: &str) -> anyhow::Result<Job> {
        self.request_action(job_id, "restore")
    }

    pub(crate) fn evict(&self, job_id: &str) -> anyhow::Result<Job> {
        self.request_action(job_id, "evict")
    }

    fn request_action(&self, job_id: &str, action: &str) -> anyhow::Result<Job> {
        self.enabled()?;
        ObjectId::parse(job_id)?;
        self.catalog.archive(Request::Action {
            id: job_id.into(),
            action: action.into(),
        })?;
        self.scan()?;
        self.get(job_id)
    }

    pub(crate) fn cancel(&self, job_id: &str) -> anyhow::Result<Job> {
        ObjectId::parse(job_id)?;
        self.catalog.archive(Request::Cancel(job_id.into()))?;
        let _ = self.shared.signal_active_cancel(job_id)?;
        self.scan()?;
        self.get(job_id)
    }

    pub fn scan(&self) -> anyhow::Result<()> {
        send_wake(&self.sender)
    }

    pub fn request_probe(&self) -> anyhow::Result<()> {
        self.settings.validate()?;
        self.shared
            .try_begin_probe(&self.sender, Instant::now() + PROBE_TIMEOUT)
    }

    pub fn health(&self) -> Health {
        self.shared.health.lock().map_or(
            Health {
                available: false,
                message: Some("Archive health is unavailable"),
                probe_pending: false,
            },
            |health| health.clone(),
        )
    }

    fn enabled(&self) -> anyhow::Result<()> {
        self.settings.validate()?;
        anyhow::ensure!(self.settings.enabled, "archive is disabled");
        anyhow::ensure!(
            !self.shared.stopped.load(Ordering::Acquire),
            "archive worker stopped"
        );
        Ok(())
    }
}

impl Shared {
    const fn new_initial() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            health: Mutex::new(Health {
                available: false,
                message: Some("Archive target is preparing"),
                probe_pending: false,
            }),
            active: Mutex::new(None),
        }
    }

    fn signal_active_cancel(&self, job_id: &str) -> anyhow::Result<bool> {
        let active = self
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("archive cancellation unavailable"))?;
        if let Some(active) = active.as_ref()
            && active.id == job_id
        {
            active.cancelled.store(true, Ordering::Release);
            return Ok(true);
        }
        Ok(false)
    }

    fn try_begin_probe(
        &self,
        sender: &SyncSender<Command>,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let mut health = self
            .health
            .lock()
            .map_err(|_| anyhow::anyhow!("archive health is unavailable"))?;
        anyhow::ensure!(!health.probe_pending, "archive probe is already pending");
        sender
            .try_send(Command::Probe { deadline })
            .map_err(|_| anyhow::anyhow!("archive worker is busy or unavailable"))?;
        health.probe_pending = true;
        Ok(())
    }

    fn finish_probe(&self, succeeded: bool, scan: &mut Scan, now: Instant) {
        if !succeeded {
            if let Ok(mut health) = self.health.lock() {
                health.available = false;
                health.message = Some("Archive probe failed; check the target and retry");
            }
        } else {
            // Revisit earlier outage failures even if another transfer restored health.
            scan.next_periodic = now;
        }
        if let Ok(mut health) = self.health.lock() {
            health.probe_pending = false;
        }
        scan.wake_at(now);
    }
}

fn send_wake(sender: &SyncSender<Command>) -> anyhow::Result<()> {
    match sender.try_send(Command::Wake) {
        Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
        Err(TrySendError::Disconnected(_)) => {
            anyhow::bail!("archive worker stopped; job remains journaled")
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FailureAction {
    DeletionFailure {
        operation: String,
        unprotected_primary: bool,
    },
    LegacyCheckTarget,
    CleanupFailed,
    Fail,
    ActionFailed,
}

fn classify_failure(job: &Job, unprotected_primary: bool) -> FailureAction {
    if let Some(work) = job.pending_deletion() {
        return FailureAction::DeletionFailure {
            operation: work.operation.clone(),
            unprotected_primary,
        };
    }
    if job.state == "ready"
        && job.action.is_empty()
        && job.kind != "probe"
        && job.verified_ms.is_none()
    {
        FailureAction::LegacyCheckTarget
    } else if job.cancelled {
        FailureAction::CleanupFailed
    } else if job.action.is_empty() {
        FailureAction::Fail
    } else {
        FailureAction::ActionFailed
    }
}

fn should_process_job(job: &Job, maximum_attempts: u32, include_failed: bool) -> bool {
    let attempts = job.pending_deletion().map_or_else(
        || {
            if job.action.is_empty() {
                job.attempts
            } else {
                job.action_attempts
            }
        },
        |intent| intent.attempts,
    );
    let probe_cleanup = job.kind == "probe" && matches!(job.state.as_str(), "ready" | "deleted");
    let failed = job.state == "failed"
        || ((!job.action.is_empty() || job.cancelled || job.pending_deletion().is_some())
            && job.error.is_some());
    (attempts < maximum_attempts || probe_cleanup || job.cancelled) && (!failed || include_failed)
}

impl Worker {
    #[cfg(test)]
    pub fn start(settings: Settings, catalog: RecordingCatalogHandle) -> anyhow::Result<Self> {
        Self::start_inner(settings, catalog, None)
    }

    pub(crate) fn start_with_saved_configuration(
        settings: Settings,
        catalog: RecordingCatalogHandle,
        path: std::path::PathBuf,
        lock: Arc<Mutex<()>>,
    ) -> anyhow::Result<Self> {
        Self::start_inner(settings, catalog, Some((path, lock)))
    }

    fn start_inner(
        settings: Settings,
        catalog: RecordingCatalogHandle,
        saved_configuration: Option<(std::path::PathBuf, Arc<Mutex<()>>)>,
    ) -> anyhow::Result<Self> {
        let settings = Arc::new(settings);
        let shared = Arc::new(Shared::new_initial());
        let (sender, receiver) = mpsc::sync_channel(1);
        let context = Context {
            settings: settings.clone(),
            catalog: catalog.clone(),
            shared: shared.clone(),
            saved_configuration,
        };
        let thread = thread::Builder::new()
            .name("archive-worker".into())
            .spawn(move || run(context, receiver))?;
        Ok(Self {
            handle: Handle {
                settings,
                catalog,
                sender,
                shared,
            },
            thread: Some(thread),
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    pub fn shutdown(mut self) -> anyhow::Result<()> {
        self.stop()
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.handle.shared.stopped.store(true, Ordering::Release);
        let _ = self.handle.scan();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("archive worker panicked"))?;
        }
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if self.stop().is_err() {
            tracing::error!("archive worker shutdown failed");
        }
    }
}

impl Context {
    fn health(&self, available: bool, message: Option<&'static str>) {
        if let Ok(mut health) = self.shared.health.lock() {
            health.available = available;
            health.message = message;
        }
    }

    fn bind(&self) -> anyhow::Result<()> {
        self.settings.validate()?;
        let root = Root::open(&self.settings.root)?;
        self.catalog.archive(Request::Bind(Binding {
            id: self.settings.target_id.clone(),
            root: self.settings.root.clone(),
            identity: root.identity().clone(),
        }))?;
        Ok(())
    }

    fn process(&self, job: Job, deadline: Instant) -> anyhow::Result<()> {
        let cancelled = Arc::new(AtomicBool::new(false));
        *self
            .shared
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("archive cancellation unavailable"))? = Some(Active {
            id: job.id.clone(),
            cancelled: cancelled.clone(),
        });
        let cancellation =
            || self.shared.stopped.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire);
        let work = Work {
            deadline,
            cancelled: &cancellation,
        };
        let result = self.attempt(&job, &work);
        if let Ok(mut active) = self.shared.active.lock() {
            *active = None;
        }
        if result.is_err() && !cancellation() {
            let unprotected_primary = result.as_ref().is_err_and(|error| {
                error.is::<crate::storage::volumes::root::ArchiveSurvivorUnprotected>()
            });
            let request = match classify_failure(&job, unprotected_primary) {
                FailureAction::DeletionFailure {
                    operation,
                    unprotected_primary,
                } => {
                    use crate::storage::catalog::archive::deletion::Request as Deletion;
                    Request::Deletion(Deletion::RecordFailure {
                        job: job.id.clone(),
                        operation,
                        unprotected_primary,
                    })
                }
                FailureAction::LegacyCheckTarget => {
                    if FilesystemArchiveTarget::open(&job.binding.root, &job.binding.identity)
                        .is_err()
                    {
                        self.health(
                            false,
                            Some("Archive target is unavailable; check its configuration"),
                        );
                        return result;
                    }
                    // The target is reachable and this row now has durable backoff. Other
                    // unverified copies may proceed on the next bounded scheduling pass.
                    self.catalog.archive(Request::Deletion(
                        crate::storage::catalog::archive::deletion::Request::LegacyFailed(job.id),
                    ))?;
                    return Ok(());
                }
                FailureAction::CleanupFailed => Request::CleanupFailed(job.id.clone()),
                FailureAction::Fail => Request::Fail(job.id.clone()),
                FailureAction::ActionFailed => Request::ActionFailed { id: job.id.clone() },
            };
            if self.catalog.archive(request).is_err() {
                tracing::warn!(
                    job_id = job.id,
                    "archive failure state could not be committed; journal retained"
                );
            }
            if !unprotected_primary {
                self.health(
                    false,
                    Some("Archive operation failed; check the target and retry"),
                );
            }
        }
        result
    }

    fn claim_deletion(&self, job: &Job) -> anyhow::Result<()> {
        use crate::storage::catalog::archive::deletion::{Policy, Request as Deletion};
        let _lock = self
            .saved_configuration
            .as_ref()
            .map(|(_, lock)| {
                lock.lock()
                    .map_err(|_| anyhow::anyhow!("archive configuration lock unavailable"))
            })
            .transpose()?;
        let policy = if let Some((path, _)) = &self.saved_configuration {
            let config = crate::config::load_config(path)?;
            let saved = config
                .storage
                .archive
                .as_ref()
                .filter(|settings| settings.enabled)
                .ok_or_else(|| anyhow::anyhow!("archive is disabled in saved configuration"))?;
            crate::backup::check_staged_archive_deletion(path, saved)?;
            Policy::from_settings(saved)?
        } else {
            Policy::from_settings(&self.settings)?
        };
        self.catalog.archive(Request::Deletion(Deletion::Claim {
            job: job.id.clone(),
            operation: job
                .pending_deletion()
                .ok_or_else(|| anyhow::anyhow!("archive deletion is not pending"))?
                .operation
                .clone(),
            policy,
        }))?;
        Ok(())
    }

    fn attempt(&self, job: &Job, work: &Work<'_>) -> anyhow::Result<()> {
        work.check()?;
        anyhow::ensure!(
            job.binding.id == self.settings.target_id && job.binding.root == self.settings.root,
            "archive job target is no longer configured"
        );
        if job.pending_deletion().is_some() {
            super::operations::remove_replica(&self.catalog, job, work, || {
                self.claim_deletion(job)
            })?;
        } else if job.cancelled {
            return cleanup::execute(&self.catalog, job, work);
        } else if !job.action.is_empty() {
            let Reply::Job(Some(started)) = self.catalog.archive(Request::StartAction {
                id: job.id.clone(),
                maximum_attempts: self.settings.maximum_attempts,
            })?
            else {
                anyhow::bail!("invalid archive action reply");
            };
            let outcome = super::operations::execute(&self.catalog, &started, work)?;
            self.catalog
                .archive(Request::ActionComplete { id: job.id.clone() })?;
            if outcome == super::operations::Outcome::Unchanged {
                return Ok(());
            }
        } else if job.kind == "probe" {
            let outcome =
                transfer::probe(&self.catalog, job, self.settings.maximum_attempts, work)?;
            if outcome == transfer::ProbeOutcome::Unchanged {
                return Ok(());
            }
        } else if job.state == "ready" && job.verified_ms.is_none() {
            super::operations::reverify_legacy(&self.catalog, job, work)?;
        } else {
            // An offline target must not exhaust the transfer retry budget.
            drop(FilesystemArchiveTarget::open(
                &job.binding.root,
                &job.binding.identity,
            )?);
            work.check()?;
            let Reply::Job(Some(started)) = self.catalog.archive(Request::Start {
                id: job.id.clone(),
                maximum_attempts: self.settings.maximum_attempts,
            })?
            else {
                anyhow::bail!("invalid archive start reply");
            };
            transfer::copy(&self.catalog, &started, work)?;
            if self.settings.evict_after_archive && job.kind == "recording" {
                self.catalog.archive(Request::Action {
                    id: job.id.clone(),
                    action: "evict".into(),
                })?;
            }
        }
        self.health(true, None);
        Ok(())
    }

    fn probe(&self, deadline: Instant) -> anyhow::Result<()> {
        anyhow::ensure!(Instant::now() < deadline, "archive probe deadline expired");
        self.bind()?;
        let mut job = admit(
            &self.settings,
            &self.catalog,
            &format!("probe:{}", self.settings.target_id),
            "probe",
            &ObjectId::random().to_string(),
        )?;
        if job.state == "failed" {
            self.catalog.archive(Request::Retry(job.id.clone()))?;
            job = self.catalog.archive_job(&job.id)?;
        }
        self.process(job, deadline)
    }
}

fn admit(
    settings: &Settings,
    catalog: &RecordingCatalogHandle,
    recording_id: &str,
    kind: &str,
    job_id: &str,
) -> anyhow::Result<Job> {
    enqueue_admission(catalog, admission(settings, recording_id, kind, job_id))
}

fn admission(settings: &Settings, recording_id: &str, kind: &str, job_id: &str) -> Admission {
    Admission {
        job_id: job_id.into(),
        recording_id: recording_id.into(),
        kind: kind.into(),
        target: settings.target_id.clone(),
        object_limit: settings.maximum_object_bytes,
        count_limit: settings.maximum_pending_count,
        bytes_limit: settings.maximum_pending_bytes,
        export_job_id: None,
        export_metadata: None,
    }
}

fn enqueue_admission(
    catalog: &RecordingCatalogHandle,
    admission: Admission,
) -> anyhow::Result<Job> {
    let Reply::Job(Some(job)) = catalog.archive(Request::Enqueue(admission))? else {
        anyhow::bail!("invalid archive admission reply");
    };
    Ok(*job)
}

fn run(context: Context, receiver: Receiver<Command>) {
    let mut scan = Scan::new();
    let configured = context.settings.validate().is_ok();
    // Run until shutdown, handling one command and one job or catalog page per turn.
    while !context.shared.stopped.load(Ordering::Acquire) {
        if let Ok(command) = receiver.try_recv() {
            dispatch(&context, &mut scan, command);
        }
        if !scan.active() && Instant::now() >= scan.next_periodic {
            scan.begin(true);
        }
        let worked = if context.settings.enabled && configured {
            scan.turn(&context).unwrap_or_else(|_| {
                context.health(
                    false,
                    Some("Archive target is unavailable; check its configuration"),
                );
                scan.defer();
                false
            })
        } else {
            context.health(
                false,
                Some(if configured {
                    "Archive is disabled"
                } else {
                    "Archive configuration is invalid"
                }),
            );
            false
        };
        if !worked {
            match receiver.recv_timeout(Duration::from_millis(250)) {
                Ok(command) => dispatch(&context, &mut scan, command),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn dispatch(context: &Context, scan: &mut Scan, command: Command) {
    match command {
        Command::Wake => scan.wake(),
        Command::Probe { deadline } => {
            let succeeded = context.probe(deadline).is_ok();
            context.shared.finish_probe(succeeded, scan, Instant::now());
        }
    }
}

impl Scan {
    fn new() -> Self {
        Self::new_at(Instant::now())
    }

    fn new_at(now: Instant) -> Self {
        Self {
            after: String::new(),
            candidates_after: String::new(),
            pending: VecDeque::new(),
            jobs_active: true,
            candidates_active: true,
            legacy_active: true,
            include_failed: false,
            rescan: false,
            bound: false,
            next_periodic: now + SCAN_INTERVAL,
        }
    }

    fn active(&self) -> bool {
        self.jobs_active || self.candidates_active || self.legacy_active || !self.pending.is_empty()
    }

    fn begin(&mut self, periodic: bool) {
        self.begin_at(periodic, Instant::now());
    }

    fn begin_at(&mut self, periodic: bool, now: Instant) {
        self.after.clear();
        self.candidates_after.clear();
        self.pending.clear();
        self.jobs_active = true;
        self.candidates_active = true;
        self.legacy_active = true;
        self.include_failed = periodic;
        self.rescan = false;
        self.bound = false;
        if periodic {
            self.next_periodic = now + SCAN_INTERVAL;
        }
    }

    fn wake(&mut self) {
        self.wake_at(Instant::now());
    }

    fn wake_at(&mut self, now: Instant) {
        if self.active() {
            self.rescan = true;
        } else {
            self.begin_at(now >= self.next_periodic, now);
        }
    }

    fn defer(&mut self) {
        self.defer_at(Instant::now());
    }

    fn defer_at(&mut self, now: Instant) {
        self.pending.clear();
        self.jobs_active = false;
        self.candidates_active = false;
        self.rescan = false;
        self.bound = false;
        self.legacy_active = false;
        self.next_periodic = now + SCAN_INTERVAL;
    }

    fn turn(&mut self, context: &Context) -> anyhow::Result<bool> {
        if !self.active() {
            if self.rescan {
                self.begin(Instant::now() >= self.next_periodic);
            } else {
                return Ok(false);
            }
        }
        if !self.bound {
            if context.bind().is_err() {
                context.health(
                    false,
                    Some("Archive target is unavailable; check its configuration"),
                );
            }
            self.bound = true;
        }
        if let Some(job) = self.pending.pop_front() {
            if should_process_job(&job, context.settings.maximum_attempts, self.include_failed) {
                let retiring = job.pending_deletion().is_some();
                let result = context.process(
                    job,
                    Instant::now() + Duration::from_secs(context.settings.operation_timeout_secs),
                );
                // Give each durable deletion checkpoint a fresh, bounded turn so other work
                // progresses between turns. Only failures consume the retry count.
                self.rescan |= retiring && result.is_ok();
            }
            return Ok(true);
        }
        if self.jobs_active {
            let Reply::Jobs(jobs) = context.catalog.archive(Request::Pending {
                after: self.after.clone(),
                limit: PAGE_SIZE,
            })?
            else {
                anyhow::bail!("invalid archive pending reply");
            };
            self.jobs_active = !jobs.is_empty();
            if let Some(last) = jobs.last() {
                self.after.clone_from(&last.id);
            }
            self.pending = jobs.into();
            return Ok(true);
        }
        if self.candidates_active {
            return self.candidates(context);
        }
        // One historical read per pass. Recheck new submissions and admit current recordings
        // before spending another potentially long operation deadline on legacy media.
        if self.legacy_active {
            self.legacy_active = false;
            use crate::storage::catalog::archive::deletion::Request as Deletion;
            let Reply::Job(job) =
                context
                    .catalog
                    .archive(Request::Deletion(Deletion::NextLegacy {
                        target: context.settings.target_id.clone(),
                        maximum_attempts: context.settings.maximum_attempts,
                        include_unrequested: context.settings.retention_days.is_some(),
                    }))?
            else {
                anyhow::bail!("invalid archive reverification reply")
            };
            if let Some(job) = job {
                let deadline =
                    Instant::now() + Duration::from_secs(context.settings.operation_timeout_secs);
                self.rescan |= context.process(*job, deadline).is_ok();
            }
            return Ok(true);
        }
        if self.rescan {
            self.begin(Instant::now() >= self.next_periodic);
        }
        Ok(self.active())
    }

    fn candidates(&mut self, context: &Context) -> anyhow::Result<bool> {
        if !context.settings.automatic {
            self.candidates_active = false;
            return Ok(true);
        }
        let now =
            i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)?;
        let age = i64::try_from(
            context
                .settings
                .minimum_age_secs
                .checked_mul(1000)
                .ok_or_else(|| anyhow::anyhow!("archive age overflow"))?,
        )?;
        let Reply::Candidates(candidates) = context.catalog.archive(Request::Candidates {
            after: self.candidates_after.clone(),
            before_ms: now.saturating_sub(age),
            limit: PAGE_SIZE,
        })?
        else {
            anyhow::bail!("invalid archive candidate reply");
        };
        self.candidates_active = candidates.len() == usize::from(PAGE_SIZE);
        if let Some((last, _)) = candidates.last() {
            self.candidates_after.clone_from(last);
        }
        let mut admitted = false;
        for (id, source) in candidates {
            if context.settings.source_ids.is_empty()
                || source.is_some_and(|source| context.settings.source_ids.contains(&source))
            {
                match admit(
                    &context.settings,
                    &context.catalog,
                    &id,
                    "recording",
                    &ObjectId::random().to_string(),
                ) {
                    Ok(_) => admitted = true,
                    Err(_) => context.health(
                        false,
                        Some(
                            "Archive admission failed; check queue limits and source availability",
                        ),
                    ),
                }
            }
        }
        if admitted {
            self.jobs_active = true;
            self.after.clear();
        }
        Ok(true)
    }
}

#[cfg(test)]
mod state_machine_tests {
    use super::*;
    use crate::storage::{catalog::archive::deletion::WorkItem, volumes::root::Identity};
    use std::path::PathBuf;

    fn stub_job() -> Job {
        let identity = Identity {
            filesystem: "fs-1".into(),
            directory: "dir-1".into(),
        };
        Job {
            id: "00000000-0000-0000-0000-000000000001".into(),
            recording_id: "rec-1".into(),
            kind: "recording".into(),
            binding: Binding {
                id: "local-archive".into(),
                root: PathBuf::from("archive"),
                identity: identity.clone(),
            },
            object_id: "00000000-0000-0000-0000-000000000002".into(),
            source_path: "primary/rec-1.mp4".into(),
            source_root: PathBuf::from("primary"),
            source_root_identity: identity,
            source_relative_key: "rec-1.mp4".into(),
            source_identity: "id-1".into(),
            source_operation: "op-1".into(),
            bytes: 128,
            digest: [0_u8; 32],
            chunk_hashes: Vec::new(),
            stage: None,
            version: None,
            state: "queued".into(),
            attempts: 0,
            cancelled: false,
            local_evicted: 0,
            error: None,
            action: String::new(),
            action_attempts: 0,
            source_retirement_operation: None,
            restore_operation: None,
            restore_stage: None,
            probe_acknowledged: false,
            cleanup_version: None,
            cleanup_digest: None,
            cleanup_key: None,
            cleanup_complete: false,
            cleanup_acknowledged: false,
            export_job_id: None,
            export_metadata: None,
            deletion: None,
            verified_ms: None,
        }
    }

    #[test]
    fn probe_request_pending_and_completion_transitions() {
        let shared = Shared::new_initial();
        let (sender, receiver) = mpsc::sync_channel(1);
        let t0 = Instant::now();
        let deadline = t0 + PROBE_TIMEOUT;

        shared.try_begin_probe(&sender, deadline).unwrap();
        assert!(shared.health.lock().unwrap().probe_pending);
        assert!(matches!(
            receiver.try_recv(),
            Ok(Command::Probe { deadline: observed }) if observed == deadline
        ));

        // Second probe while pending fails without enqueueing another command.
        let duplicate = shared.try_begin_probe(&sender, deadline).unwrap_err();
        assert!(duplicate.to_string().contains("already pending"));
        assert!(receiver.try_recv().is_err());

        // Failure transitions health unavailable, clears probe_pending, and wakes an idle scan.
        let mut scan = Scan::new_at(t0);
        scan.defer_at(t0);
        shared.finish_probe(false, &mut scan, t0 + Duration::from_secs(5));
        {
            let health = shared.health.lock().unwrap();
            assert!(!health.available);
            assert!(!health.probe_pending);
            assert_eq!(
                health.message,
                Some("Archive probe failed; check the target and retry")
            );
        }
        assert!(scan.active());
        assert!(!scan.include_failed);

        // Full channel rejects probe without leaking probe_pending = true.
        send_wake(&sender).unwrap();
        assert!(shared.try_begin_probe(&sender, deadline).is_err());
        assert!(!shared.health.lock().unwrap().probe_pending);
        assert!(matches!(receiver.try_recv(), Ok(Command::Wake)));

        // Successful probe clears probe_pending and triggers periodic retry scan.
        scan.defer_at(t0 + Duration::from_secs(10));
        shared.try_begin_probe(&sender, deadline).unwrap();
        let _ = receiver.try_recv().unwrap();
        let t_ok = t0 + Duration::from_secs(11);
        shared.finish_probe(true, &mut scan, t_ok);
        assert!(!shared.health.lock().unwrap().probe_pending);
        assert!(scan.active());
        assert!(scan.include_failed);
        assert_eq!(scan.next_periodic, t_ok + SCAN_INTERVAL);

        // Disconnected worker rejects probe cleanly and reports stopped on wake.
        drop(receiver);
        assert!(shared.try_begin_probe(&sender, deadline).is_err());
        assert!(!shared.health.lock().unwrap().probe_pending);
        assert!(send_wake(&sender).is_err());
    }

    #[test]
    fn active_job_cancellation_and_work_deadline_transitions() {
        let shared = Shared::new_initial();
        assert!(!shared.signal_active_cancel("job-1").unwrap());

        let job_cancelled = Arc::new(AtomicBool::new(false));
        *shared.active.lock().unwrap() = Some(Active {
            id: "job-1".into(),
            cancelled: Arc::clone(&job_cancelled),
        });
        assert!(!shared.signal_active_cancel("job-other").unwrap());
        assert!(!job_cancelled.load(Ordering::Acquire));
        assert!(shared.signal_active_cancel("job-1").unwrap());
        assert!(job_cancelled.load(Ordering::Acquire));

        let future = Instant::now() + Duration::from_secs(60);
        let past = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();

        let active_work = Work {
            deadline: future,
            cancelled: &|| false,
        };
        assert!(active_work.check().is_ok());

        let cancelled_work = Work {
            deadline: future,
            cancelled: &|| {
                shared.stopped.load(Ordering::Acquire) || job_cancelled.load(Ordering::Acquire)
            },
        };
        assert!(
            cancelled_work
                .check()
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );

        job_cancelled.store(false, Ordering::Release);
        assert!(cancelled_work.check().is_ok());
        shared.stopped.store(true, Ordering::Release);
        assert!(
            cancelled_work
                .check()
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );

        let expired_work = Work {
            deadline: past,
            cancelled: &|| false,
        };
        assert!(
            expired_work
                .check()
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
    }

    #[test]
    fn scan_state_machine_wake_defer_and_periodic_rollover_transitions() {
        let t0 = Instant::now();
        let mut scan = Scan::new_at(t0);
        assert!(scan.active());
        assert!(!scan.include_failed);
        assert_eq!(scan.next_periodic, t0 + SCAN_INTERVAL);

        // Wake while active records rescan without discarding in-progress cursors.
        scan.after = "cursor-1".into();
        scan.candidates_after = "cand-1".into();
        scan.wake_at(t0 + Duration::from_secs(1));
        assert!(scan.rescan);
        assert_eq!(scan.after, "cursor-1");
        assert_eq!(scan.candidates_after, "cand-1");

        // Defer clears pending work and schedules the next periodic scan.
        scan.pending.push_back(stub_job());
        scan.bound = true;
        let t1 = t0 + Duration::from_secs(5);
        scan.defer_at(t1);
        assert!(!scan.active());
        assert!(scan.pending.is_empty());
        assert!(!scan.bound);
        assert!(!scan.rescan);
        assert_eq!(scan.next_periodic, t1 + SCAN_INTERVAL);

        // Wake before next_periodic runs a non-periodic pass and preserves next_periodic.
        let t2 = t1 + Duration::from_secs(10);
        scan.wake_at(t2);
        assert!(scan.active());
        assert!(!scan.include_failed);
        assert!(scan.after.is_empty());
        assert!(scan.candidates_after.is_empty());
        assert_eq!(scan.next_periodic, t1 + SCAN_INTERVAL);

        // Wake at or after next_periodic runs a periodic pass including failures.
        scan.defer_at(t2);
        let t3 = t2 + SCAN_INTERVAL;
        scan.wake_at(t3);
        assert!(scan.active());
        assert!(scan.include_failed);
        assert_eq!(scan.next_periodic, t3 + SCAN_INTERVAL);
    }

    #[test]
    fn job_scheduling_eligibility_and_failure_classification_transitions() {
        let mut job = stub_job();
        assert!(should_process_job(&job, 3, false));
        job.attempts = 3;
        assert!(!should_process_job(&job, 3, true));

        // Failed transfers wait for periodic scan and respect maximum_attempts.
        job.state = "failed".into();
        job.attempts = 2;
        assert!(!should_process_job(&job, 3, false));
        assert!(should_process_job(&job, 3, true));
        assert_eq!(classify_failure(&job, false), FailureAction::Fail);

        // Action jobs track action_attempts and fail on error presence.
        let mut action_job = stub_job();
        action_job.state = "ready".into();
        action_job.action = "evict".into();
        action_job.attempts = 3;
        action_job.action_attempts = 1;
        assert!(should_process_job(&action_job, 3, false));
        action_job.error = Some("reader active".into());
        assert!(!should_process_job(&action_job, 3, false));
        assert!(should_process_job(&action_job, 3, true));
        action_job.action_attempts = 3;
        assert!(!should_process_job(&action_job, 3, true));
        assert_eq!(
            classify_failure(&action_job, false),
            FailureAction::ActionFailed
        );

        // Probe cleanup and cancelled jobs bypass attempt exhaustion.
        let mut probe_job = stub_job();
        probe_job.kind = "probe".into();
        probe_job.state = "ready".into();
        probe_job.attempts = 10;
        assert!(should_process_job(&probe_job, 3, false));

        let mut cancelled_job = stub_job();
        cancelled_job.attempts = 10;
        cancelled_job.cancelled = true;
        assert!(should_process_job(&cancelled_job, 3, false));
        cancelled_job.error = Some("cleanup failed".into());
        assert!(!should_process_job(&cancelled_job, 3, false));
        assert!(should_process_job(&cancelled_job, 3, true));
        assert_eq!(
            classify_failure(&cancelled_job, false),
            FailureAction::CleanupFailed
        );

        // Pending deletions use deletion intent attempts and preserve unprotected_primary flag.
        let mut deletion_job = stub_job();
        deletion_job.state = "ready".into();
        deletion_job.attempts = 10;
        deletion_job.deletion = Some(WorkItem {
            operation: "del-op".into(),
            phase: "queued".into(),
            attempts: 1,
        });
        assert!(should_process_job(&deletion_job, 3, false));
        assert_eq!(
            classify_failure(&deletion_job, true),
            FailureAction::DeletionFailure {
                operation: "del-op".into(),
                unprotected_primary: true,
            }
        );

        // Unverified legacy ready copy routes to LegacyCheckTarget.
        let mut legacy_job = stub_job();
        legacy_job.state = "ready".into();
        legacy_job.verified_ms = None;
        assert_eq!(
            classify_failure(&legacy_job, false),
            FailureAction::LegacyCheckTarget
        );
    }
}
