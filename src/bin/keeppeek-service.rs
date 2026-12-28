#[cfg(windows)]
rallocator::rallocator!(backend = dynamic, default = snmalloc);

#[cfg(windows)]
fn main() -> windows_service::Result<()> {
    service::run()
}

#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("keeppeek-service is only available on Windows")
}

#[cfg(windows)]
mod service {
    use std::ffi::OsString;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use keeppeek::{
        config::{self, ServiceBootstrapConfig},
        logging::{LoggingService, initialize_service_logging},
        notifications::cloud as cloud_alerts,
    };
    use keeppeek_supervisor::degraded::{
        DegradedHttpServer, DegradedReason, DegradedReport, DegradedServerConfig, SlotSummary,
        TextRedactor, current_utc_timestamp, load_lenient_secrets_and_access_key,
        local_probe_addr_for_bind, read_sanitized_log_tail, resolve_degraded_bind_addr,
        resolve_host_port, scrub_diagnostic_text,
    };
    use keeppeek_supervisor::manifest::ComponentKind;
    use keeppeek_supervisor::slots::SlotStore;
    use keeppeek_supervisor::supervisor::{
        ComponentPhase, RollbackCallback, SupervisorConfig, SupervisorHandle,
    };
    use tracing::{error, info};
    use tracing_subscriber::prelude::*;
    use windows_service::{
        Result, define_windows_service,
        service::{
            ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
            ServiceType,
        },
        service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
        service_dispatcher,
    };

    const SERVICE_NAME: &str = "KeepPeekService";
    const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;
    const STARTUP_WAIT_TIMEOUT_MS: u64 = 90_000;
    const SCM_CHECKPOINT_INTERVAL_MS: u64 = 2_000;
    const SCM_WAIT_HINT_SECS: u64 = 30;
    const BOOT_ERROR_FILE_NAME: &str = "keeppeek-service-boot.err";
    const MAX_BOOT_ERROR_FILE_BYTES: u64 = 64 * 1024;

    pub fn run() -> Result<()> {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)
    }

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(_arguments: Vec<OsString>) {
        let stopping = Arc::new(AtomicBool::new(false));
        let Ok(status_handle) = register_handler(&stopping) else {
            return;
        };
        if set_status(
            &status_handle,
            ServiceState::StartPending,
            ServiceControlAccept::empty(),
            0,
            1,
            Duration::from_secs(SCM_WAIT_HINT_SECS),
        )
        .is_err()
        {
            return;
        }
        let exit_code = run_supervised_service(&status_handle, &stopping);
        stop_service(&status_handle, exit_code);
    }

    fn register_handler(stopping: &Arc<AtomicBool>) -> Result<ServiceStatusHandle> {
        let signal_stopping = Arc::clone(stopping);
        service_control_handler::register(SERVICE_NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                signal_stopping.store(true, Ordering::Release);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })
    }

    fn run_supervised_service(status_handle: &ServiceStatusHandle, stopping: &AtomicBool) -> u32 {
        let bootstrap = config::load_service_bootstrap();
        let supervisor_root = supervisor_root_for_config(&bootstrap.config_path);
        let log_file_path = service_log_file_path(&bootstrap.config_path);

        let logging =
            match initialize_service_logging(&bootstrap.config_path, bootstrap.logging_service) {
                Ok(logging) => logging,
                Err(error) => {
                    let detail = format!("unable to initialize KeepPeek service logging: {error}");
                    write_fallback_boot_error(&bootstrap.config_path, &detail);
                    return run_early_degraded_mode(
                        status_handle,
                        stopping,
                        &bootstrap,
                        &supervisor_root,
                        &log_file_path,
                        None,
                        DegradedReason::LoggingError,
                        &detail,
                    );
                }
            };
        let redactor: TextRedactor = make_logging_redactor(&logging);

        if let Some(config_error) = bootstrap.config_error.as_deref() {
            error!(detail = %config_error, "KeepPeek config.toml failed to parse");
            write_fallback_boot_error(&bootstrap.config_path, config_error);
            return run_early_degraded_mode(
                status_handle,
                stopping,
                &bootstrap,
                &supervisor_root,
                &log_file_path,
                Some(redactor),
                DegradedReason::ConfigError,
                config_error,
            );
        }

        let current_exe = std::env::current_exe().ok();
        let allow_local = std::env::args_os().any(|arg| arg == "--allow-local");
        let allow_unsigned_main = std::env::args_os().any(|arg| arg == "--allow-unsigned-main");
        let supervisor_config = build_service_supervisor_config(
            &bootstrap,
            &supervisor_root,
            &log_file_path,
            current_exe.as_deref(),
            allow_local,
            allow_unsigned_main,
            Some(Arc::clone(&redactor)),
        );
        info!(
            root = %supervisor_config.root.display(),
            config_path = %bootstrap.config_path.display(),
            fallback = ?supervisor_config.core.fallback_binary,
            allow_local,
            allow_unsigned_main,
            "starting KeepPeek thin SCM supervisor"
        );
        let mut supervisor = match SupervisorHandle::start(supervisor_config) {
            Ok(handle) => handle,
            Err(error) => {
                let detail = format!("unable to start KeepPeek child supervisor: {error}");
                error!(%error, "unable to start KeepPeek child supervisor");
                write_fallback_boot_error(&bootstrap.config_path, &detail);
                return run_early_degraded_mode(
                    status_handle,
                    stopping,
                    &bootstrap,
                    &supervisor_root,
                    &log_file_path,
                    Some(redactor),
                    DegradedReason::SupervisorStartError,
                    &detail,
                );
            }
        };
        drive_started_supervisor(
            status_handle,
            &mut supervisor,
            stopping,
            &bootstrap.config_path,
        )
    }

    fn drive_started_supervisor(
        status_handle: &ServiceStatusHandle,
        supervisor: &mut SupervisorHandle,
        stopping: &AtomicBool,
        config_path: &Path,
    ) -> u32 {
        let initial_degraded = match wait_for_initial_readiness(status_handle, supervisor, stopping)
        {
            StartupOutcome::Ready => false,
            StartupOutcome::Degraded => true,
            StartupOutcome::Stopped => {
                stop_supervisor_with_checkpoints(status_handle, supervisor, 0);
                return 0;
            }
        };
        if let Err(error) = set_status(
            status_handle,
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            0,
            0,
            Duration::default(),
        ) {
            error!(%error, "unable to report KeepPeek service running");
            stop_supervisor_with_checkpoints(status_handle, supervisor, 1);
            return 1;
        }
        monitor_running_service(supervisor, stopping, initial_degraded, config_path);
        stop_supervisor_with_checkpoints(status_handle, supervisor, 0);
        0
    }

    enum StartupOutcome {
        Ready,
        Degraded,
        Stopped,
    }

    fn wait_for_initial_readiness(
        status_handle: &ServiceStatusHandle,
        supervisor: &SupervisorHandle,
        stopping: &AtomicBool,
    ) -> StartupOutcome {
        let deadline = Instant::now() + Duration::from_millis(STARTUP_WAIT_TIMEOUT_MS);
        let mut checkpoint: u32 = 2;
        let mut observed_non_stopped = false;
        while !stopping.load(Ordering::Acquire) {
            let core = supervisor.snapshot().core;
            match core.phase {
                ComponentPhase::Running => return StartupOutcome::Ready,
                ComponentPhase::Failed => {
                    error!(
                        detail = ?core.last_error,
                        "KeepPeek child failed during startup; continuing in degraded diagnostic mode"
                    );
                    return StartupOutcome::Degraded;
                }
                ComponentPhase::Stopped if observed_non_stopped => return StartupOutcome::Stopped,
                ComponentPhase::Stopped => {}
                _ => observed_non_stopped = true,
            }
            if Instant::now() >= deadline {
                error!(
                    "KeepPeek child did not reach running state within startup timeout; \
                     reporting service running while supervisor continues recovery"
                );
                return StartupOutcome::Degraded;
            }
            let _ = set_status(
                status_handle,
                ServiceState::StartPending,
                ServiceControlAccept::empty(),
                0,
                checkpoint,
                Duration::from_secs(SCM_WAIT_HINT_SECS),
            );
            checkpoint = checkpoint.saturating_add(1);
            let _ = supervisor.wait_until_running(ComponentKind::Core, SCM_CHECKPOINT_INTERVAL_MS);
        }
        StartupOutcome::Stopped
    }

    fn monitor_running_service(
        supervisor: &SupervisorHandle,
        stopping: &AtomicBool,
        initially_degraded: bool,
        config_path: &Path,
    ) {
        let mut in_degraded = false;
        let mut notify_initial_degraded = initially_degraded;
        while !stopping.load(Ordering::Acquire) {
            let core = supervisor.snapshot().core;
            match core.phase {
                ComponentPhase::Failed if !in_degraded || notify_initial_degraded => {
                    notify_initial_degraded = false;
                    in_degraded = true;
                    error!(
                        detail = ?core.last_error,
                        "supervised KeepPeek child entered degraded diagnostic mode"
                    );
                    let summary = core
                        .last_error
                        .unwrap_or_else(|| "KeepPeek entered degraded mode".to_owned());
                    spawn_direct_keeppeek_plus_alert(
                        config_path.to_path_buf(),
                        None,
                        "KeepPeek Service Degraded".to_owned(),
                        summary,
                        format!(
                            "degraded-{}",
                            keeppeek_supervisor::control::current_unix_time_ms()
                        ),
                    );
                }
                ComponentPhase::Running if in_degraded => {
                    info!("supervised KeepPeek child recovered from degraded mode");
                    in_degraded = false;
                }
                ComponentPhase::Stopped => return,
                _ => {}
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "early degraded mode forwards explicit host startup state without single-use structs"
    )]
    fn run_early_degraded_mode(
        status_handle: &ServiceStatusHandle,
        stopping: &AtomicBool,
        bootstrap: &ServiceBootstrapConfig,
        supervisor_root: &Path,
        log_file_path: &Path,
        redactor: Option<TextRedactor>,
        reason: DegradedReason,
        detail: &str,
    ) -> u32 {
        let mut server = start_early_degraded_server(
            bootstrap,
            supervisor_root,
            log_file_path,
            redactor.as_ref(),
            reason,
            detail,
        );
        spawn_direct_keeppeek_plus_alert(
            bootstrap.config_path.clone(),
            None,
            "KeepPeek Service Degraded".to_owned(),
            format!("{}: {detail}", reason.headline()),
            format!("degraded-{}", reason.as_str()),
        );
        if set_status(
            status_handle,
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            0,
            0,
            Duration::default(),
        )
        .is_err()
        {
            if let Some(active) = server.as_mut() {
                active.stop();
            }
            return 1;
        }
        while !stopping.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = set_status(
            status_handle,
            ServiceState::StopPending,
            ServiceControlAccept::empty(),
            0,
            1,
            Duration::from_secs(SCM_WAIT_HINT_SECS),
        );
        if let Some(active) = server.as_mut() {
            active.stop();
        }
        0
    }

    fn start_early_degraded_server(
        bootstrap: &ServiceBootstrapConfig,
        supervisor_root: &Path,
        log_file_path: &Path,
        redactor: Option<&TextRedactor>,
        reason: DegradedReason,
        detail: &str,
    ) -> Option<DegradedHttpServer> {
        let state = SlotStore::new(supervisor_root)
            .load_state()
            .unwrap_or_default();
        let bind_addr = resolve_degraded_bind_addr(
            bootstrap_bind_addr(bootstrap),
            Some(&bootstrap.config_path),
            state.last_known_bind.as_deref(),
        );
        let (extra_secrets, access_key) =
            load_lenient_secrets_and_access_key(&bootstrap.config_path);
        let report = DegradedReport {
            reason,
            detail: scrub_diagnostic_text(detail, redactor, &extra_secrets),
            last_exit_code: None,
            last_exit_hex: None,
            service_version: service_version_string(),
            supervisor_root: supervisor_root.display().to_string(),
            slots: SlotSummary::from_state(&state),
            recent_crashes: Vec::new(),
            last_panic: None,
            log_tail: read_sanitized_log_tail(log_file_path, redactor, &extra_secrets),
            occurred_at_utc: current_utc_timestamp(),
        };
        match DegradedHttpServer::start(bind_addr, report, access_key) {
            Ok(server) => Some(server),
            Err(error) => {
                let msg =
                    format!("unable to bind degraded diagnostic server on {bind_addr}: {error}");
                write_fallback_boot_error(&bootstrap.config_path, &msg);
                None
            }
        }
    }

    fn stop_supervisor_with_checkpoints(
        status_handle: &ServiceStatusHandle,
        supervisor: &mut SupervisorHandle,
        exit_code: u32,
    ) {
        let _ = set_status(
            status_handle,
            ServiceState::StopPending,
            ServiceControlAccept::empty(),
            exit_code,
            1,
            Duration::from_secs(SCM_WAIT_HINT_SECS),
        );
        supervisor.stop();
    }

    fn build_service_supervisor_config(
        bootstrap: &ServiceBootstrapConfig,
        supervisor_root: &Path,
        log_file_path: &Path,
        service_exe: Option<&Path>,
        allow_local: bool,
        allow_unsigned_main: bool,
        redactor: Option<TextRedactor>,
    ) -> SupervisorConfig {
        let mut supervisor = SupervisorConfig::new(supervisor_root);
        supervisor.auto_update.config_path = Some(bootstrap.config_path.clone());
        supervisor.launch_policy.allow_local = allow_local;
        supervisor.launch_policy.allow_unsigned_main = allow_unsigned_main;
        supervisor.enforce_root_acl = true;
        supervisor.core.fallback_binary = resolve_sibling_binary(service_exe, ComponentKind::Core);
        supervisor.core.args = vec![
            OsString::from("--config"),
            bootstrap.config_path.as_os_str().to_os_string(),
            OsString::from("--tui"),
            OsString::from("never"),
        ];
        supervisor.core.hide_console_window = true;

        let (_, access_key) = load_lenient_secrets_and_access_key(&bootstrap.config_path);
        let state = SlotStore::new(supervisor_root)
            .load_state()
            .unwrap_or_default();
        let resolved_bind = resolve_degraded_bind_addr(
            bootstrap_bind_addr(bootstrap),
            Some(&bootstrap.config_path),
            state.last_known_bind.as_deref(),
        );
        supervisor.core.health_probe_addr = Some(local_probe_addr_for_bind(resolved_bind));
        let alert_config_path = bootstrap.config_path.clone();
        let alert_root = supervisor_root.to_path_buf();
        supervisor.on_automatic_rollback = Some(RollbackCallback::new(move |notice| {
            let (title, summary) = cloud_alerts::format_rollback_alert(
                notice.failed_slot.as_str(),
                notice.restored_slot.as_ref().map(|slot| slot.as_str()),
                &notice.reason,
            );
            spawn_direct_keeppeek_plus_alert(
                alert_config_path.clone(),
                Some((alert_root.clone(), notice.notice_id.clone())),
                title,
                summary,
                notice.notice_id.clone(),
            );
        }));
        supervisor.degraded_server = Some(DegradedServerConfig {
            bind_addr: bootstrap_bind_addr(bootstrap),
            config_path: Some(bootstrap.config_path.clone()),
            log_file_path: Some(log_file_path.to_path_buf()),
            service_version: service_version_string(),
            redactor,
            access_key,
        });
        supervisor
    }

    fn spawn_direct_keeppeek_plus_alert(
        config_path: PathBuf,
        clear_on_accept: Option<(PathBuf, String)>,
        title: String,
        summary: String,
        event_id: String,
    ) {
        let _ = std::thread::Builder::new()
            .name("keeppeek-service-alert".to_owned())
            .spawn(move || {
                match cloud_alerts::send_direct_system_alert(
                    &config_path,
                    &title,
                    &summary,
                    &event_id,
                ) {
                    Ok(true) => {
                        if let Some((root, notice_id)) = clear_on_accept {
                            let _ = SlotStore::new(&root)
                                .clear_pending_rollback_notice(ComponentKind::Core, &notice_id);
                        }
                        info!(event_id = %event_id, "sent KeepPeek Plus alert notification");
                    }
                    Ok(false) => {}
                    Err(error) => {
                        error!(%error, "unable to send direct KeepPeek Plus alert notification");
                    }
                }
            });
    }

    fn bootstrap_bind_addr(bootstrap: &ServiceBootstrapConfig) -> Option<SocketAddr> {
        if bootstrap.host.is_none() && bootstrap.port.is_none() {
            return None;
        }
        let host = bootstrap
            .host
            .as_deref()
            .unwrap_or(keeppeek_supervisor::degraded::DEFAULT_DEGRADED_HOST);
        let port = bootstrap
            .port
            .unwrap_or(keeppeek_supervisor::degraded::DEFAULT_DEGRADED_PORT);
        resolve_host_port(host, port)
    }

    fn supervisor_root_for_config(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("supervisor")
    }

    fn service_log_file_path(config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .join("keeppeek-service.log")
    }

    fn service_version_string() -> String {
        let version = env!("CARGO_PKG_VERSION");
        let commit = option_env!("KEEPPEEK_BUILD_COMMIT_SHA").unwrap_or("unknown");
        let build_seq = option_env!("KEEPPEEK_BUILD_SEQ").unwrap_or("");
        if build_seq.is_empty() {
            format!("{version} ({commit})")
        } else {
            format!("{version}+{build_seq} ({commit})")
        }
    }

    fn make_logging_redactor(logging: &LoggingService) -> TextRedactor {
        let logging = logging.clone();
        Arc::new(move |text| logging.redact_text(text))
    }

    fn write_fallback_boot_error(config_path: &Path, message: &str) {
        let (extra_secrets, _) = load_lenient_secrets_and_access_key(config_path);
        let scrubbed = scrub_diagnostic_text(message, None, &extra_secrets);
        eprintln!("{scrubbed}");

        if let Ok(event_log) = tracing_layer_win_eventlog::EventLogLayer::new(SERVICE_NAME) {
            let subscriber = tracing_subscriber::Registry::default().with(event_log);
            tracing::subscriber::with_default(subscriber, || {
                tracing::error!("{scrubbed}");
            });
        }

        let dir = config_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .or_else(|| config::ensure_config_dir().ok())
            .unwrap_or_else(std::env::temp_dir);
        let _ = fs::create_dir_all(&dir);
        let path = dir.join(BOOT_ERROR_FILE_NAME);
        if fs::metadata(&path).is_ok_and(|meta| meta.len() >= MAX_BOOT_ERROR_FILE_BYTES) {
            let _ = fs::write(&path, b"");
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{} ERROR {scrubbed}", current_utc_timestamp());
        }
    }

    fn resolve_sibling_binary(
        service_exe: Option<&Path>,
        component: ComponentKind,
    ) -> Option<PathBuf> {
        let sibling = service_exe?
            .parent()?
            .join(component.current_binary_file_name());
        sibling.is_file().then_some(sibling)
    }

    fn set_status(
        status_handle: &ServiceStatusHandle,
        current_state: ServiceState,
        controls_accepted: ServiceControlAccept,
        code: u32,
        checkpoint: u32,
        wait_hint: Duration,
    ) -> Result<()> {
        let exit_code = if code == 0 {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(code)
        };
        status_handle.set_service_status(ServiceStatus {
            service_type: SERVICE_TYPE,
            current_state,
            controls_accepted,
            exit_code,
            checkpoint,
            wait_hint,
            process_id: None,
        })
    }

    fn stop_service(status_handle: &ServiceStatusHandle, code: u32) {
        if let Err(error) = set_status(
            status_handle,
            ServiceState::Stopped,
            ServiceControlAccept::empty(),
            code,
            0,
            Duration::default(),
        ) {
            error!(%error, "unable to report KeepPeek service stopped");
        }
    }
}
