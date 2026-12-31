//! Background runtime auto-update coordinator for supervised `keeppeek` core processes.
//!
//! Runs on a dedicated low-overhead thread inside [`crate::supervisor::SupervisorHandle`],
//! sleeping on a condition variable when `Manual` or between periodic checks. Enforces bounded
//! error backoff, Ed25519 signature verification, runner-protocol compatibility checks, quarantine
//! avoidance, and cooperative cancellation on supervisor shutdown.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tracing::{info, warn};

use crate::control::{
    SupervisorUpdateState, UpdatePolicy, UpdatePolicyMode, load_update_policy_from_config,
};
use crate::fetch::{
    ChannelCheckOptions, ChannelCheckReport, FetchError, HttpClient, ReleaseTransport,
    RemoteUpdateOptions, check_remote_channel_with_transport, fetch_and_stage_with_transport,
    is_running_build_up_to_date,
};
use crate::manifest::ComponentKind;
use crate::slots::{CachedUpdateCheck, DEFAULT_MAX_BOOT_ATTEMPTS, LaunchPolicy, SlotStore};
use crate::supervisor::{
    AutoUpdateConfig, ComponentPhase, ComponentSnapshot, SharedWorkerState, StatusPublisher,
    SupervisorError,
};
use crate::version::{ReleaseVersion, SlotId, UpdateChannel};

const MAX_PENDING_UPDATE_COMMANDS: usize = 8;
const BACKOFF_MULTIPLIER: u32 = 3;
const UPDATE_IN_PROGRESS_RETRY_MSG: &str = "update in progress, retry";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRuntimeSnapshot {
    pub policy: UpdatePolicy,
    pub state: SupervisorUpdateState,
    pub last_error: Option<String>,
    pub last_check: Option<CachedUpdateCheck>,
}

#[derive(Debug, Clone)]
enum UpdateCommand {
    ReloadPolicy {
        request_id: String,
    },
    ApplyUpdate {
        channel: UpdateChannel,
        request_id: Option<String>,
    },
}

pub struct SharedUpdateState {
    runtime: Mutex<UpdateRuntimeSnapshot>,
    commands: Mutex<VecDeque<UpdateCommand>>,
    wake: Condvar,
    stop_requested: AtomicBool,
    publisher: Mutex<Option<Arc<StatusPublisher>>>,
}

impl SharedUpdateState {
    pub fn new(
        policy: UpdatePolicy,
        initial_state: SupervisorUpdateState,
        last_check: Option<CachedUpdateCheck>,
    ) -> Self {
        Self {
            runtime: Mutex::new(UpdateRuntimeSnapshot {
                policy,
                state: initial_state,
                last_error: None,
                last_check,
            }),
            commands: Mutex::new(VecDeque::with_capacity(MAX_PENDING_UPDATE_COMMANDS)),
            wake: Condvar::new(),
            stop_requested: AtomicBool::new(false),
            publisher: Mutex::new(None),
        }
    }

    pub fn attach_publisher(&self, publisher: Arc<StatusPublisher>) {
        let mut guard = self
            .publisher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(publisher);
    }

    pub fn snapshot(&self) -> UpdateRuntimeSnapshot {
        self.runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn update(&self, mutate: impl FnOnce(&mut UpdateRuntimeSnapshot)) {
        {
            let mut guard = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            mutate(&mut guard);
        }
        let publisher = self
            .publisher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(publisher) = publisher {
            publisher.publish();
        }
    }

    pub fn enqueue_reload_policy(&self, request_id: String) {
        self.enqueue_command(UpdateCommand::ReloadPolicy { request_id });
    }

    pub fn enqueue_apply_update(&self, channel: UpdateChannel, request_id: Option<String>) {
        self.enqueue_command(UpdateCommand::ApplyUpdate {
            channel,
            request_id,
        });
    }

    pub fn mark_apply_succeeded(&self) {
        self.update(|runtime| {
            let busy_rejection = runtime.state == SupervisorUpdateState::Error
                && runtime.last_error.as_deref() == Some(UPDATE_IN_PROGRESS_RETRY_MSG);
            if matches!(
                runtime.state,
                SupervisorUpdateState::Applying | SupervisorUpdateState::Staged
            ) || busy_rejection
            {
                runtime.state = SupervisorUpdateState::Idle;
                runtime.last_error = None;
            }
        });
    }

    pub fn mark_apply_failed(&self, detail: String) {
        self.update(|runtime| {
            if matches!(
                runtime.state,
                SupervisorUpdateState::Applying | SupervisorUpdateState::Staged
            ) {
                runtime.state = SupervisorUpdateState::Error;
                runtime.last_error = Some(detail);
            }
        });
    }

    pub fn signal_stop(&self) {
        let _guard = self
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.stop_requested.store(true, Ordering::Release);
        self.wake.notify_all();
    }

    fn enqueue_command(&self, command: UpdateCommand) {
        let mut queue = self
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.len() >= MAX_PENDING_UPDATE_COMMANDS {
            let _ = queue.pop_front();
        }
        queue.push_back(command);
        self.wake.notify_all();
    }

    fn pop_or_wait(&self, deadline: Option<Instant>) -> Option<UpdateCommand> {
        let mut queue = self
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if self.stop_requested.load(Ordering::Acquire) {
                return None;
            }
            if let Some(command) = queue.pop_front() {
                return Some(command);
            }
            match deadline {
                Some(target) => {
                    let now = Instant::now();
                    if now >= target {
                        return None;
                    }
                    let wait_for = target.saturating_duration_since(now);
                    let (next_queue, _) = self
                        .wake
                        .wait_timeout(queue, wait_for)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    queue = next_queue;
                }
                None => {
                    queue = self
                        .wake
                        .wait(queue)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
    }
}

pub struct AutoUpdateHandle {
    shared: Arc<SharedUpdateState>,
    join_handle: Option<JoinHandle<()>>,
}

impl AutoUpdateHandle {
    pub fn request_stop(&self) {
        self.shared.signal_stop();
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

pub struct UpdaterSpawnArgs {
    pub store: SlotStore,
    pub config: AutoUpdateConfig,
    pub launch_policy: LaunchPolicy,
    pub fallback_sha256: Option<String>,
    pub core_shared: Arc<SharedWorkerState>,
    pub update_shared: Arc<SharedUpdateState>,
}

pub fn spawn_auto_updater(args: UpdaterSpawnArgs) -> Result<AutoUpdateHandle, SupervisorError> {
    let shared = Arc::clone(&args.update_shared);
    let join_handle = thread::Builder::new()
        .name("supervisor-updater".to_owned())
        .spawn(move || run_auto_update_loop(args))
        .map_err(SupervisorError::ThreadSpawn)?;
    Ok(AutoUpdateHandle {
        shared,
        join_handle: Some(join_handle),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyBehavior {
    CheckOnly,
    AutoStageAndApply,
    ExplicitApply,
}

struct RunningIdentity {
    version: ReleaseVersion,
    build_seq: Option<u64>,
    commit_sha: Option<String>,
    sha256_hex: Option<String>,
}

struct CoordinatorContext {
    store: SlotStore,
    config: AutoUpdateConfig,
    launch_policy: LaunchPolicy,
    fallback_sha256: Option<String>,
    core_shared: Arc<SharedWorkerState>,
    update_shared: Arc<SharedUpdateState>,
    production_client: HttpClient,
}

impl CoordinatorContext {
    fn transport(&self) -> &dyn ReleaseTransport {
        self.config
            .backend
            .custom_transport()
            .unwrap_or(&self.production_client)
    }

    fn reload_policy_from_disk(&self) -> UpdatePolicy {
        let policy = match self.config.config_path.as_deref() {
            Some(path) => match load_update_policy_from_config(path) {
                Ok(parsed) => parsed,
                Err(error) => {
                    warn!(
                        path = %path.display(),
                        %error,
                        "unable to reload [updates] policy from config.toml; keeping prior policy"
                    );
                    return self.update_shared.snapshot().policy;
                }
            },
            None => self.config.default_policy,
        };
        self.update_shared.update(|runtime| {
            runtime.policy = policy;
        });
        policy
    }

    fn trusted_keys_for(&self, channel: UpdateChannel) -> Vec<crate::manifest::TrustedSigningKey> {
        match channel {
            UpdateChannel::Release => self.launch_policy.release_keys.clone(),
            UpdateChannel::Main => self.launch_policy.main_keys.clone(),
            UpdateChannel::Local => Vec::new(),
        }
    }
}

fn run_auto_update_loop(args: UpdaterSpawnArgs) {
    let ctx = CoordinatorContext {
        store: args.store,
        config: args.config,
        launch_policy: args.launch_policy,
        fallback_sha256: args.fallback_sha256,
        core_shared: args.core_shared,
        update_shared: args.update_shared,
        production_client: HttpClient::github_production(),
    };
    let initial_policy = ctx.update_shared.snapshot().policy;
    let mut next_periodic = schedule_initial_check(initial_policy.mode, &ctx.config);
    let mut consecutive_errors: u32 = 0;
    let mut backoff_until: Option<Instant> = None;

    // Runs until supervisor stop is requested. Each iteration handles one command or periodic check.
    while !ctx.update_shared.stop_requested.load(Ordering::Acquire) {
        if let Some(command) = ctx.update_shared.pop_or_wait(next_periodic) {
            handle_command(
                &ctx,
                command,
                &mut next_periodic,
                &mut consecutive_errors,
                &mut backoff_until,
            );
            continue;
        }
        if ctx.update_shared.stop_requested.load(Ordering::Acquire) {
            break;
        }
        run_periodic_tick(
            &ctx,
            &mut next_periodic,
            &mut consecutive_errors,
            &mut backoff_until,
        );
    }
}

fn handle_command(
    ctx: &CoordinatorContext,
    command: UpdateCommand,
    next_periodic: &mut Option<Instant>,
    consecutive_errors: &mut u32,
    backoff_until: &mut Option<Instant>,
) {
    match command {
        UpdateCommand::ReloadPolicy { request_id } => {
            let prev_mode = ctx.update_shared.snapshot().policy.mode;
            let policy = ctx.reload_policy_from_disk();
            let core_snap = ctx.core_shared.snapshot();
            let channel = policy.effective_remote_channel(core_snap.running_slot.as_ref());
            ctx.core_shared.complete_control_without_restart(request_id);
            *next_periodic = schedule_after_policy_reload(
                &ctx.config,
                prev_mode,
                policy.mode,
                channel,
                *next_periodic,
                *backoff_until,
            );
        }
        UpdateCommand::ApplyUpdate {
            channel,
            request_id,
        } => {
            let prev_mode = ctx.update_shared.snapshot().policy.mode;
            let policy = ctx.reload_policy_from_disk();
            let core_snap = ctx.core_shared.snapshot();
            let effective_channel =
                policy.effective_remote_channel(core_snap.running_slot.as_ref());
            if is_phase_busy_for_update(core_snap.phase) || has_probation_pending(&ctx.store) {
                record_update_error(ctx, UPDATE_IN_PROGRESS_RETRY_MSG.to_owned(), request_id);
                *next_periodic = schedule_after_policy_reload(
                    &ctx.config,
                    prev_mode,
                    policy.mode,
                    effective_channel,
                    *next_periodic,
                    *backoff_until,
                );
                return;
            }
            let outcome =
                execute_update_cycle(ctx, channel, ApplyBehavior::ExplicitApply, request_id);
            update_backoff_after_cycle(
                ctx,
                outcome,
                next_periodic,
                consecutive_errors,
                backoff_until,
            );
        }
    }
}

fn run_periodic_tick(
    ctx: &CoordinatorContext,
    next_periodic: &mut Option<Instant>,
    consecutive_errors: &mut u32,
    backoff_until: &mut Option<Instant>,
) {
    let policy = ctx.reload_policy_from_disk();
    if policy.mode == UpdatePolicyMode::Manual {
        *next_periodic = schedule_manual_policy_poll(&ctx.config);
        return;
    }
    let core_snap = ctx.core_shared.snapshot();
    let effective_channel = policy.effective_remote_channel(core_snap.running_slot.as_ref());
    if (is_phase_busy_for_update(core_snap.phase) || has_probation_pending(&ctx.store))
        && policy.mode == UpdatePolicyMode::Auto
    {
        *next_periodic = Some(
            Instant::now()
                + ctx
                    .config
                    .check_interval_for_channel(effective_channel)
                    .min(Duration::from_secs(30)),
        );
        return;
    }
    let Some(channel) = effective_channel else {
        *next_periodic = Some(Instant::now() + ctx.config.check_interval_for_channel(None));
        return;
    };
    let behavior = match policy.mode {
        UpdatePolicyMode::Manual => return,
        UpdatePolicyMode::Notify => ApplyBehavior::CheckOnly,
        UpdatePolicyMode::Auto => ApplyBehavior::AutoStageAndApply,
    };
    let outcome = execute_update_cycle(ctx, channel, behavior, None);
    update_backoff_after_cycle(
        ctx,
        outcome,
        next_periodic,
        consecutive_errors,
        backoff_until,
    );
}

fn update_backoff_after_cycle(
    ctx: &CoordinatorContext,
    result: Result<(), ()>,
    next_periodic: &mut Option<Instant>,
    consecutive_errors: &mut u32,
    backoff_until: &mut Option<Instant>,
) {
    let policy = ctx.update_shared.snapshot().policy;
    let mode = policy.mode;
    match result {
        Ok(()) => {
            *consecutive_errors = 0;
            *backoff_until = None;
            *next_periodic = if mode == UpdatePolicyMode::Manual {
                schedule_manual_policy_poll(&ctx.config)
            } else {
                let core_snap = ctx.core_shared.snapshot();
                let channel = policy.effective_remote_channel(core_snap.running_slot.as_ref());
                Some(Instant::now() + ctx.config.check_interval_for_channel(channel))
            };
        }
        Err(()) => {
            *consecutive_errors = consecutive_errors.saturating_add(1);
            let delay = compute_error_backoff(
                ctx.config.error_backoff_initial,
                ctx.config.error_backoff_max,
                *consecutive_errors,
            );
            let target = Instant::now() + delay;
            *backoff_until = Some(target);
            *next_periodic = if mode == UpdatePolicyMode::Manual {
                schedule_manual_policy_poll(&ctx.config)
            } else {
                Some(target)
            };
        }
    }
}

fn execute_update_cycle(
    ctx: &CoordinatorContext,
    channel: UpdateChannel,
    behavior: ApplyBehavior,
    request_id: Option<String>,
) -> Result<(), ()> {
    if !channel.is_remote() {
        record_update_error(
            ctx,
            format!("channel `{channel}` does not support remote updates"),
            request_id,
        );
        return Ok(());
    }
    ctx.update_shared.update(|runtime| {
        runtime.state = SupervisorUpdateState::Checking;
    });
    let now_unix_secs = current_unix_secs();
    let check_options = ChannelCheckOptions {
        component: ComponentKind::Core,
        channel,
        source: ctx.config.core_source.clone(),
        platform: ctx.launch_policy.expected_platform.clone(),
        supervisor_version: ctx.config.supervisor_version,
        runner_protocol_version: ctx.config.runner_protocol_version,
        trusted_keys: ctx.trusted_keys_for(channel),
        now_unix_secs,
    };
    let report =
        match check_remote_channel_with_transport(ctx.transport(), &ctx.store, &check_options) {
            Ok(report) => report,
            Err(error) => {
                warn!(channel = channel.as_str(), %error, "background update check failed");
                record_update_error(ctx, error.to_string(), request_id);
                return Err(());
            }
        };
    let cached = report
        .to_cached_check_with_runner_protocol(now_unix_secs, ctx.config.runner_protocol_version);
    ctx.update_shared.update(|runtime| {
        runtime.last_check = Some(cached);
    });
    if behavior == ApplyBehavior::CheckOnly {
        ctx.update_shared.update(|runtime| {
            runtime.state = SupervisorUpdateState::Idle;
            runtime.last_error = None;
        });
        complete_optional_control(ctx, request_id);
        return Ok(());
    }
    stage_and_apply_if_needed(ctx, channel, behavior, &report, now_unix_secs, request_id)
}

fn stage_and_apply_if_needed(
    ctx: &CoordinatorContext,
    channel: UpdateChannel,
    behavior: ApplyBehavior,
    report: &ChannelCheckReport,
    now_unix_secs: u64,
    request_id: Option<String>,
) -> Result<(), ()> {
    if let Some(reason) = report.breaking_runner_reason.as_ref() {
        info!(
            channel = channel.as_str(),
            reason = reason.as_str(),
            "remote update requires fresh installer"
        );
        if behavior == ApplyBehavior::ExplicitApply {
            record_update_error(ctx, reason.clone(), request_id);
        } else {
            ctx.update_shared.update(|runtime| {
                runtime.state = SupervisorUpdateState::Idle;
                runtime.last_error = None;
            });
        }
        return Ok(());
    }
    let core_snap = ctx.core_shared.snapshot();
    let running = resolve_running_identity(
        &ctx.store,
        &core_snap,
        ctx.fallback_sha256.as_deref(),
        ctx.config.supervisor_version,
    );
    let compatible_only = ChannelCheckReport {
        requires_fresh_install: report.breaking_runner_reason.is_some(),
        ..report.clone()
    };
    if is_running_build_up_to_date(
        running.version,
        running.build_seq,
        running.commit_sha.as_deref(),
        running.sha256_hex.as_deref(),
        &compatible_only,
    ) {
        ctx.update_shared.update(|runtime| {
            runtime.state = SupervisorUpdateState::Idle;
            runtime.last_error = None;
        });
        complete_optional_control(ctx, request_id);
        return Ok(());
    }
    if !report.signed_manifest_available {
        let detail = format!("channel `{channel}` does not have a valid signed Manifest v2");
        if behavior == ApplyBehavior::ExplicitApply {
            record_update_error(ctx, detail, request_id);
        } else {
            ctx.update_shared.update(|runtime| {
                runtime.state = SupervisorUpdateState::Idle;
                runtime.last_error = None;
            });
        }
        return Ok(());
    }
    if let Some(candidate_slot) = candidate_slot_from_report(channel, report)
        && let Ok(state) = ctx.store.load_state()
        && state.core.quarantined.contains(&candidate_slot)
    {
        let detail = format!(
            "remote build {candidate_slot} is quarantined after a failed boot; waiting for a newer build"
        );
        record_update_error(ctx, detail, request_id);
        return Ok(());
    }
    download_stage_and_trigger_swap(ctx, channel, now_unix_secs, request_id)
}

fn download_stage_and_trigger_swap(
    ctx: &CoordinatorContext,
    channel: UpdateChannel,
    now_unix_secs: u64,
    request_id: Option<String>,
) -> Result<(), ()> {
    ctx.update_shared.update(|runtime| {
        runtime.state = SupervisorUpdateState::Downloading;
        runtime.last_error = None;
    });
    let options = RemoteUpdateOptions {
        component: ComponentKind::Core,
        channel,
        source: ctx.config.core_source.clone(),
        platform: ctx.launch_policy.expected_platform.clone(),
        supervisor_version: ctx.config.supervisor_version,
        runner_protocol_version: ctx.config.runner_protocol_version,
        trusted_keys: ctx.trusted_keys_for(channel),
        allow_unsigned_sha256: false,
        allow_breaking: false,
        now_unix_secs,
        max_boot_attempts: DEFAULT_MAX_BOOT_ATTEMPTS,
    };
    let outcome = match fetch_and_stage_with_transport(
        ctx.transport(),
        &ctx.store,
        &options,
        Some(&ctx.update_shared.stop_requested),
    ) {
        Ok(outcome) => outcome,
        Err(FetchError::Cancelled) => {
            ctx.update_shared.update(|runtime| {
                runtime.state = SupervisorUpdateState::Idle;
            });
            complete_optional_control(ctx, request_id);
            return Ok(());
        }
        Err(error) => {
            warn!(channel = channel.as_str(), %error, "background update download/staging failed");
            record_update_error(ctx, error.to_string(), request_id);
            return Err(());
        }
    };
    let cached = outcome
        .check
        .to_cached_check_with_runner_protocol(now_unix_secs, ctx.config.runner_protocol_version);
    let has_pending = outcome
        .staged
        .as_ref()
        .is_some_and(|staged| staged.state.core.pending.is_some());
    ctx.update_shared.update(|runtime| {
        runtime.last_check = Some(cached);
        runtime.state = if has_pending {
            SupervisorUpdateState::Applying
        } else {
            SupervisorUpdateState::Idle
        };
        runtime.last_error = None;
    });
    if has_pending {
        info!(
            channel = channel.as_str(),
            slot = ?outcome.staged.as_ref().map(|item| &item.slot_id),
            "staged verified remote update; signaling core worker cutover"
        );
        ctx.core_shared.signal_apply_pending(request_id);
    } else {
        complete_optional_control(ctx, request_id);
    }
    Ok(())
}

fn record_update_error(ctx: &CoordinatorContext, detail: String, request_id: Option<String>) {
    ctx.update_shared.update(|runtime| {
        runtime.state = SupervisorUpdateState::Error;
        runtime.last_error = Some(detail);
    });
    complete_optional_control(ctx, request_id);
}

fn complete_optional_control(ctx: &CoordinatorContext, request_id: Option<String>) {
    if let Some(id) = request_id {
        ctx.core_shared.complete_control_without_restart(id);
    }
}

fn resolve_running_identity(
    store: &SlotStore,
    core_snap: &ComponentSnapshot,
    fallback_sha256: Option<&str>,
    supervisor_version: ReleaseVersion,
) -> RunningIdentity {
    if let Some(slot_id) = core_snap
        .running_slot
        .as_ref()
        .or(core_snap.active_slot.as_ref())
    {
        if let Some(prov) = store.read_slot_provenance(ComponentKind::Core, slot_id) {
            return RunningIdentity {
                version: prov.version,
                build_seq: prov.build_seq,
                commit_sha: prov.commit_sha,
                sha256_hex: Some(prov.sha256_hex),
            };
        }
        return RunningIdentity {
            version: slot_id.version(),
            build_seq: slot_id.build_seq(),
            commit_sha: None,
            sha256_hex: Some(slot_id.digest_prefix().to_owned()),
        };
    }
    RunningIdentity {
        version: core_snap.running_version.unwrap_or(supervisor_version),
        build_seq: None,
        commit_sha: None,
        sha256_hex: fallback_sha256.map(str::to_owned),
    }
}

fn candidate_slot_from_report(
    channel: UpdateChannel,
    report: &ChannelCheckReport,
) -> Option<SlotId> {
    let version = report.compatible_version?;
    let sha = report.compatible_sha256_hex.as_deref()?;
    let build_seq = (channel == UpdateChannel::Main).then_some(report.compatible_build_seq?);
    SlotId::new(channel, version, build_seq, sha).ok()
}

const fn is_phase_busy_for_update(phase: ComponentPhase) -> bool {
    matches!(
        phase,
        ComponentPhase::Starting
            | ComponentPhase::Probation
            | ComponentPhase::Restarting
            | ComponentPhase::RollingBack
    )
}

fn has_probation_pending(store: &SlotStore) -> bool {
    store
        .load_state()
        .ok()
        .and_then(|state| state.core.pending)
        .is_some_and(|pending| pending.boot_attempts > 0)
}

fn schedule_manual_policy_poll(config: &AutoUpdateConfig) -> Option<Instant> {
    config.config_path.as_ref().map(|_| {
        Instant::now()
            + config
                .manual_policy_poll_interval
                .max(Duration::from_millis(10))
    })
}

fn schedule_initial_check(mode: UpdatePolicyMode, config: &AutoUpdateConfig) -> Option<Instant> {
    match mode {
        UpdatePolicyMode::Manual => schedule_manual_policy_poll(config),
        UpdatePolicyMode::Notify | UpdatePolicyMode::Auto => {
            Some(Instant::now() + config.startup_delay)
        }
    }
}

fn schedule_after_policy_reload(
    config: &AutoUpdateConfig,
    prev_mode: UpdatePolicyMode,
    next_mode: UpdatePolicyMode,
    channel: Option<UpdateChannel>,
    current_deadline: Option<Instant>,
    backoff_until: Option<Instant>,
) -> Option<Instant> {
    let now = Instant::now();
    match next_mode {
        UpdatePolicyMode::Manual => schedule_manual_policy_poll(config),
        UpdatePolicyMode::Auto => Some(backoff_until.filter(|&until| until > now).unwrap_or(now)),
        UpdatePolicyMode::Notify => {
            if prev_mode == UpdatePolicyMode::Manual {
                Some(backoff_until.filter(|&until| until > now).unwrap_or(now))
            } else {
                let max_deadline = now + config.check_interval_for_channel(channel);
                Some(current_deadline.map_or(max_deadline, |deadline| deadline.min(max_deadline)))
            }
        }
    }
}

pub fn compute_error_backoff(
    initial: Duration,
    max: Duration,
    consecutive_errors: u32,
) -> Duration {
    let initial = initial.max(Duration::from_millis(1));
    let max = max.max(initial);
    let exponent = consecutive_errors.saturating_sub(1).min(8);
    let factor = BACKOFF_MULTIPLIER.saturating_pow(exponent);
    initial.saturating_mul(factor).min(max)
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub fn load_initial_policy(config: &AutoUpdateConfig) -> UpdatePolicy {
    config
        .config_path
        .as_deref()
        .map_or(
            config.default_policy,
            |path| match load_update_policy_from_config(path) {
                Ok(policy) => policy,
                Err(error) => {
                    warn!(
                        path = %path.display(),
                        %error,
                        "unable to read [updates] policy from config.toml; failing closed to default policy"
                    );
                    config.default_policy
                }
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_interval_for_channel_uses_five_minutes_for_main_and_one_hour_for_release() {
        let mut config = AutoUpdateConfig::default();
        assert_eq!(
            config.check_interval_for_channel(Some(UpdateChannel::Main)),
            Duration::from_secs(5 * 60)
        );
        assert_eq!(
            config.check_interval_for_channel(Some(UpdateChannel::Release)),
            Duration::from_secs(3_600)
        );
        assert_eq!(
            config.check_interval_for_channel(None),
            Duration::from_secs(3_600)
        );

        config.check_interval = Duration::from_millis(40);
        assert_eq!(
            config.check_interval_for_channel(Some(UpdateChannel::Main)),
            Duration::from_millis(40)
        );
    }

    #[test]
    fn schedule_after_policy_reload_caps_notify_deadline_for_main_channel() {
        let config = AutoUpdateConfig::default();
        let before = Instant::now();
        let far_deadline = before + Duration::from_secs(50 * 60);
        let next = schedule_after_policy_reload(
            &config,
            UpdatePolicyMode::Notify,
            UpdatePolicyMode::Notify,
            Some(UpdateChannel::Main),
            Some(far_deadline),
            None,
        )
        .expect("notify reload must schedule a deadline");
        let after = Instant::now();
        assert!(next <= after + Duration::from_secs(5 * 60));
        assert!(next >= before + Duration::from_secs(5 * 60));
    }
}
