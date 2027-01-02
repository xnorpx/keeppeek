//! Runs the shared KeepPeek application lifecycle.

use std::{path::Path, sync::Arc};

use crate::{
    access::AccessManager,
    api::{CameraId, CameraLifecycle, CameraStatus},
    backup::{self, BackupManager},
    battery_wake::BatteryWakeService,
    camera_database::CameraDatabase,
    cameras,
    config::{self, Config},
    event_forwarder::Runtime as EventForwarderRuntime,
    homekit::{HomeKitCameraTarget, HomeKitService, state::HOMEKIT_STATE_DB_FILENAME},
    keeppeek::KeepPeekLoop,
    logging::LoggingService,
    notifications::{HealthMonitor as NotificationHealthMonitor, Runtime as NotificationRuntime},
    operational_events::OperationalEventMonitor,
    runtime::{Router, RouterMessage, WorkerEvent},
    server::{
        ServerState, bind_server_listener, camera_health_snapshots,
        serve_with_state_on_listener_ready,
    },
    shutdown::{Restart, Shutdown},
    stats::HealthRegistry,
    storage::{EventStore, RecordingCatalog, StorageConfig, StorageEngine},
    webrtc::WebRtc,
};

#[cfg(windows)]
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

#[cfg(windows)]
struct WindowsTimerResolution(u32);

#[cfg(windows)]
impl WindowsTimerResolution {
    fn request(period_ms: u32) -> Option<Self> {
        // SAFETY: timeBeginPeriod accepts any u32 period and has no pointer or lifetime requirements.
        let result = unsafe { timeBeginPeriod(period_ms) };
        if result == 0 {
            Some(Self(period_ms))
        } else {
            tracing::warn!(%period_ms, %result, "unable to set Windows timer resolution");
            None
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsTimerResolution {
    fn drop(&mut self) {
        // SAFETY: this exactly balances the successful timeBeginPeriod call made by request.
        unsafe {
            timeEndPeriod(self.0);
        }
    }
}

fn open_recording_catalog(storage_config: &StorageConfig) -> anyhow::Result<RecordingCatalog> {
    let catalog = if let Some(binding) = &storage_config.metadata {
        let bytes = storage_config
            .metadata_root()?
            .read_history(&binding.history_file)?;
        crate::server::validate_export_history_snapshot(&bytes)?;
        RecordingCatalog::open_managed(
            &storage_config.recording_catalog_path,
            &binding.authority(),
            &binding.root_identity(),
        )?
    } else {
        RecordingCatalog::open(&storage_config.recording_catalog_path)?
    };
    catalog
        .handle()
        .request_retention_settings(storage_config.retention.as_ref())?;
    if storage_config.long_term_path.is_dir() {
        let archive =
            crate::storage::long_term::inspection::Archive::open(&storage_config.long_term_path)?;
        match catalog.handle().recover_recording_deletions(&archive) {
            Ok(summary) => tracing::info!(
                completed = summary.completed,
                unresolved = summary.unresolved,
                "recording maintenance startup reconciliation"
            ),
            Err(error) => {
                tracing::warn!(%error, "recording maintenance startup reconciliation requires retry");
            }
        }
    }
    Ok(catalog)
}

/// Runs KeepPeek until shutdown and reports whether configuration requested a restart.
pub fn run(
    cfg: Config,
    config_path: &Path,
    logging: LoggingService,
    shutdown: Shutdown,
    restart: Restart,
) -> anyhow::Result<bool> {
    run_with_dashboard(
        cfg,
        config_path,
        logging,
        shutdown,
        restart,
        crate::tui::DashboardMode::Never,
    )
}

/// Runs the foreground server with the requested terminal presentation.
pub fn run_with_dashboard(
    _cfg: Config,
    config_path: &Path,
    logging: LoggingService,
    shutdown: Shutdown,
    restart: Restart,
    mode: crate::tui::DashboardMode,
) -> anyhow::Result<bool> {
    let redactor = logging.dashboard_redactor();
    crate::server::migrate_template_store(config_path)?;
    crate::event_forwarder::remove_legacy_outbox(config_path)?;
    let cfg = config::migrate_camera_profile_configuration(config_path)?;
    let profile_camera_ids = cfg.camera_profile_identities()?;
    #[cfg(windows)]
    let _timer_resolution = WindowsTimerResolution::request(1);

    let camera_database = Arc::new(CameraDatabase::load_embedded()?);
    let metadata = camera_database.metadata();
    tracing::info!(
        version = %metadata.version,
        tag = %metadata.tag,
        generated_at = %metadata.generated_at,
        camera_count = metadata.camera_count,
        "loaded CCTV camera database"
    );

    let camera_configs = cfg.camera_configurations()?;
    tracing::info!(
        "loaded {} camera(s) from {}",
        camera_configs.values().map(|v| v.len()).sum::<usize>(),
        config_path.display(),
    );

    let cameras = cameras::configured_cameras(&camera_configs);
    tracing::info!("initialized {} camera(s) from configuration", cameras.len());
    let mut layout_camera_ids = cameras.keys().map(ToString::to_string).collect::<Vec<_>>();
    layout_camera_ids.sort_unstable();
    crate::server::migrate_peek_layout_configuration(config_path, &layout_camera_ids)?;

    for cam in cameras.values() {
        tracing::info!(
            name = cam.config.name.as_deref().unwrap_or("?"),
            ip = %cam.config.ip,
            backend = ?cam.config.backend,
            transport = ?cam.config.transport,
            main_endpoint = cam.config.main_rtsp_url.is_some(),
            sub_endpoint = cam.config.sub_rtsp_url.is_some(),
            "configured camera",
        );
    }

    let battery_wake = if cfg.battery_wake.enabled {
        let camera_uids = cameras.values().filter_map(|camera| {
            camera
                .config
                .uid
                .as_ref()
                .or(camera.device.p2p_uid.as_ref())
                .cloned()
        });
        let service =
            BatteryWakeService::start(cfg.battery_wake.clone(), camera_uids, shutdown.clone())?;
        tracing::info!(
            middleman_port = cfg.battery_wake.middleman_port,
            register_port = cfg.battery_wake.register_port,
            "battery camera wake service started",
        );
        Some(service)
    } else {
        None
    };

    let mut storage_config = StorageConfig::from_toml(&cfg.storage);
    let recording_catalog = open_recording_catalog(&storage_config)?;
    let catalog_handle = recording_catalog.handle();
    catalog_handle.set_analytics_max_rollup_rows(cfg.analytics.max_rollup_rows)?;
    storage_config.initialize_named_volumes(catalog_handle.clone())?;
    let volume_worker = storage_config
        .volume_runtime
        .as_ref()
        .map(|manager| crate::storage::volumes::runtime::worker::Worker::start((**manager).clone()))
        .transpose()?;
    storage_config.volume_mover = volume_worker.as_ref().map(|worker| worker.handle());
    let configuration_update = Arc::new(std::sync::Mutex::new(()));
    let archive_worker = storage_config
        .archive
        .as_ref()
        .filter(|settings| settings.enabled)
        .map(|settings| {
            crate::storage::archive::Worker::start_with_saved_configuration(
                settings.clone(),
                catalog_handle.clone(),
                config_path.to_owned(),
                configuration_update.clone(),
            )
        })
        .transpose()?;
    storage_config.archive_runtime = archive_worker.as_ref().map(|worker| worker.handle());
    {
        let mut groups = storage_config
            .volume_groups
            .write()
            .map_err(|_| anyhow::anyhow!("volume group registry unavailable"))?;
        for (group, cameras) in &camera_configs {
            for camera in cameras {
                groups
                    .entry(camera.ip.to_string())
                    .or_default()
                    .push(group.clone());
            }
        }
    }
    for camera in cameras.values() {
        let source_id = camera.config.ip.to_string();
        let recording_label = camera
            .config
            .name
            .clone()
            .unwrap_or_else(|| source_id.clone());
        for stream_id in ["main", "sub"] {
            catalog_handle.backfill_recording_identity(
                &format!("{recording_label}/{stream_id}"),
                &source_id,
                stream_id,
            )?;
        }
    }
    let storage_engine =
        StorageEngine::start_with_catalog(storage_config.clone(), catalog_handle.clone());
    let event_store = EventStore::from_storage(catalog_handle, &storage_config)?;
    let operational_event_store = event_store.clone();
    let event_forwarder =
        EventForwarderRuntime::open(cfg.event_forwarder.mqtt.clone(), shutdown.clone())?;
    let event_forwarder_handle = event_forwarder.handle();
    let recording_demand = storage_engine.demand();
    let recording_health = storage_engine.health();
    let webrtc = WebRtc::with_recording_demand_and_network(
        recording_demand.clone(),
        cfg.webrtc.network_config(cfg.remote_relay.enabled),
    );
    let health_registry = HealthRegistry::new();
    health_registry
        .events
        .set_analytics_catalog(recording_catalog.handle());
    let mut server_state = ServerState::new(
        &cfg,
        &camera_configs,
        &cameras,
        &storage_config,
        recording_demand.clone(),
        webrtc.clone(),
    )
    .with_configuration_update_lock(configuration_update);
    storage_engine.set_privacy_registry(server_state.privacy_registry());
    server_state.open_state_store();
    server_state.open_guest_store();
    let backup_manager = BackupManager::open_with_config_update(
        config_path.to_path_buf(),
        server_state.configuration_update_lock(),
    )?;
    let access_manager = AccessManager::open_with_config_update(
        config_path,
        cfg.access_key,
        server_state.configuration_update_lock(),
    )?;
    let server_state = server_state
        .with_access_manager(access_manager)
        .with_camera_config_path(config_path.to_path_buf())
        .with_camera_database(camera_database)
        .with_logging(logging)
        .with_restart_control(shutdown.clone(), restart.clone())
        .with_event_store(event_store.clone())
        .with_health_registry(health_registry.clone())
        .with_recording_catalog(recording_catalog.handle())
        .with_backup_manager(backup_manager)
        .with_recording_health(recording_health.clone())
        .with_storage_handle(storage_engine.handle())
        .with_battery_wake(battery_wake.as_ref().map(BatteryWakeService::handle));
    let cloud_snapshot_state = server_state.clone();
    let cloud_notifications = match crate::notifications::cloud::CloudSignalRuntime::open(
        config_path.to_path_buf(),
        &storage_config.long_term_path.join("cloud-notifications.db"),
        cfg.cloud_notifications.clone(),
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX),
    ) {
        Ok(runtime) => Some(runtime.with_snapshot_resolver(Arc::new(
            move |event_id, camera_id| {
                cloud_snapshot_state.capture_cloud_push_event_snapshot(event_id, camera_id)
            },
        ))),
        Err(error) => {
            tracing::warn!(
                event = "cloud_notification_runtime_unavailable",
                error = %error,
                "cloud notifications runtime unavailable; capability remains disabled"
            );
            None
        }
    };
    let notification_runtime = NotificationRuntime::open_with_config_update_and_cloud(
        config_path,
        server_state.configuration_update_lock(),
        Some(event_store.clone()),
        cloud_notifications.clone(),
    )?;
    let notification_handle = notification_runtime.handle();
    let notification_health = NotificationHealthMonitor::start(
        recording_health,
        notification_handle.clone(),
        shutdown.clone(),
    )?;
    let mut server_state = server_state
        .with_notifications(notification_handle.clone())
        .with_event_forwarder(event_forwarder_handle.clone());
    let cloud_notifications_for_rollback = cloud_notifications.clone();
    if let Some(cloud_runtime) = cloud_notifications {
        server_state = server_state.with_cloud_notifications(cloud_runtime);
    }
    let homekit_targets = homekit_camera_targets(&cameras, &profile_camera_ids);
    let snapshot_state = server_state.clone();
    let homekit_service = match HomeKitService::start(
        &storage_config
            .long_term_path
            .join(HOMEKIT_STATE_DB_FILENAME),
        cfg.homekit.clone(),
        homekit_targets,
        webrtc.clone(),
        server_state.privacy_registry(),
        Arc::new(move |camera_id, width, height| {
            snapshot_state.capture_homekit_snapshot(camera_id, width, height)
        }),
        shutdown.clone(),
    ) {
        Ok(service) => Some(service),
        Err(error) => {
            tracing::warn!(
                event = "homekit_service_unavailable",
                %error,
                "HomeKit service unavailable; capability remains disabled"
            );
            None
        }
    };
    if let Some(service) = &homekit_service {
        server_state = server_state.with_homekit(service.handle());
    }
    let shared_relay_nvr_id = Arc::new(std::sync::Mutex::new(
        cfg.remote_relay.nvr_id.clone().unwrap_or_default(),
    ));
    let initial_relay_cfg = load_remote_relay_runtime_config(config_path, &shared_relay_nvr_id)
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "remote relay initial config load failed");
            crate::relay::RemoteRelayRuntimeConfig {
                settings: cfg.remote_relay.clone(),
                signaling_token: None,
                keypair: None,
                public_key_ed25519: String::new(),
            }
        });
    let relay_handler = Arc::new(ServerRelaySessionHandler {
        nvr_id: Arc::clone(&shared_relay_nvr_id),
        server_state: server_state.clone(),
        webrtc: webrtc.clone(),
        sessions: std::sync::Mutex::new(std::collections::HashMap::new()),
        rate_limiter: std::sync::Mutex::new(crate::relay::CredentialRateLimiter::new(
            10,
            std::time::Duration::from_secs(60),
        )),
    });
    let relay_config_path = config_path.to_path_buf();
    let reload_nvr_id = Arc::clone(&shared_relay_nvr_id);
    let relay_shutdown = Arc::new(std::sync::atomic::AtomicBool::new(shutdown.is_cancelled()));
    let _remote_relay_service = match crate::relay::RemoteRelayService::start(
        initial_relay_cfg,
        Box::new(move || load_remote_relay_runtime_config(&relay_config_path, &reload_nvr_id)),
        relay_handler,
        relay_shutdown,
    ) {
        Ok(service) => {
            server_state = server_state.with_remote_relay(service.handle());
            Some(service)
        }
        Err(error) => {
            tracing::warn!(%error, "remote relay service failed to start");
            None
        }
    };

    let (mut router, router_tx) = Router::new()?;
    for camera in cameras.values() {
        let id = camera
            .config
            .name
            .clone()
            .unwrap_or_else(|| camera.config.ip.to_string());
        router_tx
            .send(RouterMessage::WorkerEvent(WorkerEvent::StatusChanged(
                CameraStatus {
                    id: CameraId::new(id),
                    lifecycle: CameraLifecycle::Starting,
                    expected_streams: Vec::new(),
                    connected_streams: Vec::new(),
                    last_error: None,
                },
            )))
            .map_err(|error| anyhow::anyhow!("unable to register camera with router: {error:?}"))?;
    }

    let mut keeppeek = KeepPeekLoop::new(shutdown.clone(), Some(storage_engine.handle()));
    keeppeek.set_live(webrtc.live());
    keeppeek.set_recording_demand(recording_demand);
    keeppeek.set_privacy_registry(server_state.privacy_registry());
    keeppeek.set_event_store(event_store);
    health_registry
        .events
        .set_live_metadata(webrtc.live_metadata());
    keeppeek.set_health_registry(health_registry);
    keeppeek.set_status_sender(router_tx.clone());
    keeppeek.set_notifications(notification_handle.clone());
    keeppeek.set_runtime_profile_camera_ids(profile_camera_ids)?;
    keeppeek.set_runtime_profiles(cfg.runtime_profiles.clone());
    keeppeek.seed_profile_observations(camera_configs.values().flatten());
    keeppeek.set_event_forwarder(event_forwarder_handle.clone());
    if let Some(service) = &homekit_service {
        keeppeek.set_homekit(service.handle());
    }
    if let Some(battery_wake) = &battery_wake {
        keeppeek.set_battery_wake(battery_wake.handle());
    }

    let server_state = with_camera_events(server_state, &mut keeppeek);
    server_state.start_usage_reporting_if_enabled(&router_tx);
    keeppeek.configure_isapi_callbacks(cfg.isapi_callbacks.as_ref(), &cameras)?;
    keeppeek.configure_camera_ingest(cfg.camera_ingest.as_ref(), &cameras)?;

    let operational_state = server_state.clone();
    let operational_router = router_tx.clone();
    let operational_events = OperationalEventMonitor::start(
        cfg.operational_events,
        operational_event_store,
        notification_handle,
        event_forwarder_handle,
        shutdown.clone(),
        move || camera_health_snapshots(&operational_router, &operational_state),
    )?;

    router.wait_and_drain(Some(std::time::Duration::ZERO))?;
    let listener = bind_server_listener(&cfg.host, cfg.port)?;

    let server_state_for_metadata = server_state.clone();
    let dashboard_state = server_state.clone();
    let dashboard_router = router_tx.clone();
    let server_shutdown = shutdown.clone();
    let (server_ready_tx, server_ready_rx) = std::sync::mpsc::sync_channel(1);
    let server_handle = std::thread::Builder::new()
        .name("http-server".to_owned())
        .spawn(move || {
            let result = serve_with_state_on_listener_ready(
                listener,
                server_shutdown.clone(),
                router_tx,
                server_state,
                server_ready_tx,
            )
            .map(|_| ());
            if result.is_err() {
                server_shutdown.cancel();
            }
            result
        })
        .expect("failed to spawn HTTP server");

    let mut startup_error = server_ready_rx
        .recv()
        .err()
        .map(|_| anyhow::anyhow!("HTTP server stopped before reporting readiness"));
    let dashboard = startup_error
        .is_none()
        .then(|| {
            crate::tui::Dashboard::start(
                mode,
                shutdown.clone(),
                move || crate::server::dashboard_health(&dashboard_router, &dashboard_state),
                redactor,
            )
        })
        .flatten();
    if startup_error.is_some() {
        shutdown.cancel();
    }

    let (keeppeek_handle, mut camera_start_rx) = if startup_error.is_none() {
        server_state_for_metadata.enrich_camera_metadata_in_background(
            camera_configs.values().flatten().cloned().collect(),
        );
        let (camera_start_tx, camera_start_rx) = std::sync::mpsc::sync_channel(1);
        let camera_shutdown = shutdown.clone();
        let keeppeek_handle = std::thread::Builder::new()
            .name("keeppeek".to_string())
            .spawn(move || {
                let result = keeppeek.add_cameras(&cameras);
                if let Err(error) = &result {
                    tracing::error!(%error, "camera workers could not start");
                    camera_shutdown.cancel();
                } else {
                    tracing::info!("camera workers launched");
                }
                if camera_start_tx.send(result).is_err() {
                    camera_shutdown.cancel();
                }
                keeppeek.run();
            })
            .expect("failed to spawn KeepPeek worker");
        (Some(keeppeek_handle), Some(camera_start_rx))
    } else {
        (None, None)
    };

    let supervisor_stop_file = keeppeek_supervisor::stop_file_from_env();
    while !shutdown.is_cancelled() && !router.is_shutting_down() {
        if keeppeek_supervisor::stop_requested(supervisor_stop_file.as_deref()) {
            tracing::info!("supervisor requested graceful shutdown");
            shutdown.cancel();
            break;
        }
        if let Some(result) = camera_start_rx
            .as_ref()
            .map(std::sync::mpsc::Receiver::try_recv)
        {
            match result {
                Ok(Ok(())) => {
                    if let Err(error) = mark_pending_restore_healthy(config_path) {
                        startup_error = Some(error);
                        shutdown.cancel();
                    } else if let Err(error) =
                        keeppeek_supervisor::signal_ready_from_env(env!("CARGO_PKG_VERSION"))
                    {
                        startup_error = Some(anyhow::anyhow!(
                            "unable to signal supervisor readiness: {error}"
                        ));
                        shutdown.cancel();
                    } else {
                        dispatch_pending_supervisor_rollback_notice(
                            cloud_notifications_for_rollback.as_ref(),
                        );
                    }
                    camera_start_rx = None;
                }
                Ok(Err(error)) => {
                    startup_error = Some(error);
                    camera_start_rx = None;
                    shutdown.cancel();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    startup_error = Some(anyhow::anyhow!(
                        "camera worker startup ended before reporting status"
                    ));
                    camera_start_rx = None;
                    shutdown.cancel();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        router.wait_and_drain(Some(std::time::Duration::from_millis(100)))?;
    }
    shutdown.cancel();
    // Restore terminal modes and console logs before recording finalization or process restart.
    drop(dashboard);
    if let Some(service) = homekit_service {
        service.shutdown();
    }
    webrtc.shutdown();

    match server_handle.join() {
        Ok(Ok(())) => {}
        Ok(Err(error)) if startup_error.is_some() => startup_error = Some(error),
        Ok(Err(error)) => tracing::warn!(%error, "server stopped with error"),
        Err(_) if startup_error.is_some() => {
            startup_error = Some(anyhow::anyhow!("HTTP server panicked during startup"));
        }
        Err(_) => tracing::warn!("HTTP server panicked"),
    }

    if let Some(keeppeek_handle) = keeppeek_handle
        && keeppeek_handle.join().is_err()
    {
        tracing::warn!("KeepPeek worker panicked");
    }
    if let Some(camera_start_rx) = camera_start_rx {
        match camera_start_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => startup_error = Some(error),
            Err(_) if startup_error.is_none() => {
                startup_error = Some(anyhow::anyhow!(
                    "camera worker startup ended before reporting status"
                ));
            }
            Err(_) => {}
        }
    }

    if let Some(battery_wake) = battery_wake {
        battery_wake.join();
    }

    operational_events.join();
    event_forwarder.join();
    notification_health.join();
    notification_runtime.shutdown();
    tracing::info!("flushing and finalizing all recordings...");
    storage_engine.shutdown();
    let mover_shutdown = volume_worker.map_or(Ok(()), |worker| worker.shutdown());
    let archive_shutdown = archive_worker.map_or(Ok(()), |worker| worker.shutdown());
    recording_catalog.shutdown();
    archive_shutdown?;
    mover_shutdown?;
    tracing::info!("all recordings saved");

    if let Some(error) = startup_error {
        return match rollback_pending_restore(config_path) {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(anyhow::anyhow!(
                "application startup failed: {error:#}; restore rollback also failed: {rollback_error:#}"
            )),
        };
    }
    Ok(restart.is_requested())
}

fn dispatch_pending_supervisor_rollback_notice(
    cloud_notifications: Option<&crate::notifications::cloud::CloudSignalRuntime>,
) {
    let Some(root) = keeppeek_supervisor::supervisor_root_from_env() else {
        return;
    };
    let store = keeppeek_supervisor::slots::SlotStore::new(&root);
    let Ok(Some(notice)) =
        store.peek_pending_rollback_notice(keeppeek_supervisor::manifest::ComponentKind::Core)
    else {
        return;
    };
    let (title, summary) = crate::notifications::cloud::format_rollback_alert(
        notice.failed_slot.as_str(),
        notice.restored_slot.as_ref().map(|slot| slot.as_str()),
        &notice.reason,
    );
    let Some(cloud) = cloud_notifications else {
        let _ = store.clear_pending_rollback_notice(
            keeppeek_supervisor::manifest::ComponentKind::Core,
            &notice.notice_id,
        );
        return;
    };
    let settings = cloud.settings();
    if !settings.enabled || !settings.is_paired() {
        let _ = store.clear_pending_rollback_notice(
            keeppeek_supervisor::manifest::ComponentKind::Core,
            &notice.notice_id,
        );
        return;
    }
    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX);
    let logical_id = format!("supervisor-rollback-{}", notice.notice_id);
    let staged = cloud.stage_logical_event_with_context(
        &logical_id,
        "system:supervisor-rollback",
        &notice.notice_id,
        "keeppeek-supervisor",
        1,
        now_ms,
        crate::notifications::cloud::StagedCloudContext {
            camera_name: Some(title),
            label: Some(summary),
            score: None,
            attachment_path: None,
            suppress_snapshot: false,
        },
    );
    if staged {
        let _ = cloud.flush_staged();
        let _ = store.clear_pending_rollback_notice(
            keeppeek_supervisor::manifest::ComponentKind::Core,
            &notice.notice_id,
        );
        tracing::info!(
            notice_id = %notice.notice_id,
            failed_slot = %notice.failed_slot,
            restored_slot = ?notice.restored_slot,
            "queued KeepPeek Plus notification for automatic upgrade downgrade"
        );
    }
}

fn mark_pending_restore_healthy(config_path: &Path) -> anyhow::Result<()> {
    let now_unix_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    backup::mark_restore_healthy(config_path, now_unix_ms)?;
    Ok(())
}

fn rollback_pending_restore(config_path: &Path) -> anyhow::Result<()> {
    let now_unix_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?;
    backup::recover_pending_restore(config_path, now_unix_ms)?;
    Ok(())
}

fn homekit_camera_targets(
    cameras: &std::collections::HashMap<std::net::IpAddr, cameras::Camera>,
    profile_camera_ids: &std::collections::BTreeMap<std::net::IpAddr, String>,
) -> Vec<HomeKitCameraTarget> {
    let mut targets = Vec::new();
    for (ip, profile_identity) in profile_camera_ids {
        let Some(camera) = cameras.get(ip) else {
            continue;
        };
        let camera_id = ip.to_string();
        let camera_name = camera
            .config
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| camera_id.clone());
        let manufacturer = camera
            .device
            .manufacturer
            .clone()
            .or_else(|| camera.reported_manufacturer.clone())
            .unwrap_or_else(|| "KeepPeek".to_owned());
        let model = camera
            .device
            .model
            .clone()
            .unwrap_or_else(|| "IP Camera".to_owned());
        let serial_number = camera
            .device
            .serial_number
            .clone()
            .unwrap_or_else(|| profile_identity.clone());
        let firmware_revision = camera
            .device
            .firmware_version
            .clone()
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
        targets.push(HomeKitCameraTarget {
            profile_identity: profile_identity.clone(),
            camera_id,
            camera_ip: *ip,
            camera_name,
            manufacturer,
            model,
            serial_number,
            firmware_revision,
        });
    }
    targets
}

fn with_camera_events(state: ServerState, keeppeek: &mut KeepPeekLoop) -> ServerState {
    let state = state.with_camera_runtime(keeppeek.control());
    let publisher = state.clone();
    keeppeek.set_event_publisher(move |event| publisher.publish_camera_event(event));
    let recovery = state.clone();
    keeppeek.set_recovered_profile_publisher(move |revision| {
        recovery.confirm_recovered_profile(revision);
    });
    let status_publisher = state.clone();
    keeppeek.set_runtime_profile_status_publisher(move || {
        status_publisher.publish_runtime_profile_status();
    });
    state
}

fn secret_ref_key(reference: &str) -> Option<&str> {
    reference
        .trim()
        .strip_prefix("{secret:")
        .and_then(|rest| rest.strip_suffix('}'))
}

fn load_remote_relay_runtime_config(
    config_path: &Path,
    shared_nvr_id: &std::sync::Mutex<String>,
) -> anyhow::Result<crate::relay::RemoteRelayRuntimeConfig> {
    let settings = crate::config::load_config(config_path)?.remote_relay;
    let secrets = crate::config::load_secrets(config_path).unwrap_or_default();
    let token_key = settings
        .relay_token
        .as_deref()
        .and_then(secret_ref_key)
        .unwrap_or(crate::config::remote_relay::DEFAULT_RELAY_TOKEN_SECRET_KEY);
    let key_name = settings
        .nvr_ed25519_key
        .as_deref()
        .and_then(secret_ref_key)
        .unwrap_or(crate::config::remote_relay::DEFAULT_NVR_ED25519_KEY_SECRET_KEY);
    let signaling_token = secrets
        .get(token_key)
        .map(|v| zeroize::Zeroizing::new(v.to_owned()));
    let (keypair, public_key_ed25519) = secrets.get(key_name).map_or_else(
        || (None, String::new()),
        |raw_key| match crate::relay::load_or_generate_ed25519_keypair(Some(raw_key)) {
            Ok((kp, _, pub_b64)) => (Some(Arc::new(kp)), pub_b64),
            Err(error) => {
                tracing::warn!(%error, "remote relay Ed25519 key unavailable");
                (None, String::new())
            }
        },
    );
    *shared_nvr_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        settings.nvr_id.clone().unwrap_or_default();
    Ok(crate::relay::RemoteRelayRuntimeConfig {
        settings,
        signaling_token,
        keypair,
        public_key_ed25519,
    })
}

struct ServerRelaySessionHandler {
    nvr_id: Arc<std::sync::Mutex<String>>,
    server_state: ServerState,
    webrtc: WebRtc,
    sessions: std::sync::Mutex<std::collections::HashMap<String, crate::webrtc::SessionId>>,
    rate_limiter: std::sync::Mutex<crate::relay::CredentialRateLimiter>,
}

impl crate::relay::client::RelaySessionHandler for ServerRelaySessionHandler {
    fn on_incoming_offer(
        &self,
        session_id: String,
        sdp_offer: String,
        ice_servers: Vec<crate::relay::IceServerConfig>,
        e2e_auth: crate::relay::E2eAuth,
        preview_x25519_pub: Option<String>,
        preview_key_sig: Option<String>,
        candidate_tx: std::sync::mpsc::Sender<crate::relay::SignalMessage>,
    ) -> anyhow::Result<(String, crate::relay::client::RelayPreviewPayload)> {
        let nvr_id = self
            .nvr_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        anyhow::ensure!(
            !nvr_id.is_empty(),
            "recorder is not paired with remote relay"
        );
        let now_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        let now_secs = now_ms / 1000;
        {
            let mut limiter = self
                .rate_limiter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            anyhow::ensure!(
                limiter.allow(&e2e_auth.key_id, std::time::Instant::now()),
                "relay session rate limit exceeded"
            );
        }
        let (credential, pubkey) = self
            .server_state
            .access_manager()
            .paired_mobile_credential(&e2e_auth.key_id, &nvr_id, now_ms)
            .ok_or_else(|| anyhow::anyhow!("unknown or revoked paired mobile key"))?;
        // Verify E2E Ed25519 signature BEFORE allocating a WebRTC session or TURN relay.
        crate::relay::verify_offer_e2e_auth(
            &pubkey,
            &nvr_id,
            &session_id,
            &sdp_offer,
            &e2e_auth,
            now_secs,
        )?;
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            anyhow::ensure!(
                guard.len() < crate::relay::MAX_RELAY_SESSIONS,
                "maximum concurrent relay sessions reached"
            );
        }
        let offer = crate::webrtc::SdpOffer::from_sdp_string(&sdp_offer)?;
        let sink_session_id = session_id.clone();
        let sink: crate::webrtc::interactive_ice::IceCandidateSink =
            Arc::new(move |candidate_opt| {
                let msg = candidate_opt.map_or_else(
                    || crate::relay::SignalMessage::IceEnd {
                        v: crate::relay::PROTOCOL_VERSION,
                        session_id: sink_session_id.clone(),
                    },
                    |cand| crate::relay::SignalMessage::IceCandidate {
                        v: crate::relay::PROTOCOL_VERSION,
                        session_id: sink_session_id.clone(),
                        candidate: cand.to_sdp_string(),
                        sdp_mid: None,
                        sdp_mline_index: None,
                    },
                );
                let _ = candidate_tx.send(msg);
            });
        let ice_servers: Vec<crate::webrtc::interactive_ice::IceServerConfig> = ice_servers
            .into_iter()
            .map(|s| crate::webrtc::interactive_ice::IceServerConfig {
                urls: s.urls,
                username: s.username,
                credential: s.credential,
            })
            .collect();
        let mut prepared = self.webrtc.prepare_relayed_api_offer(
            offer,
            &ice_servers,
            sink,
            crate::config::remote_relay::is_test_loopback_origin_active(),
        )?;
        let rtc_session_id = prepared.id();
        // Publish WebRTC control before ownership so concurrent stale-session sweeps see it active.
        prepared.register_control();
        let preview_payload = if let (Some(pub_b64), Some(sig_b64)) =
            (preview_x25519_pub.as_deref(), preview_key_sig.as_deref())
            && let Ok(app_x25519) = crate::relay::verify_preview_x25519_key(
                &pubkey,
                &nvr_id,
                &session_id,
                pub_b64,
                sig_b64,
            ) {
            crate::server::collect_relay_previews_json(&self.server_state, credential.clone())
                .map(|json| (app_x25519, json))
        } else {
            None
        };
        self.server_state
            .register_relayed_session_owner(rtc_session_id, credential);
        let answer = prepared.start()?;
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id, rtc_session_id);
        Ok((answer.to_sdp_string(), preview_payload))
    }

    fn on_remote_candidate(
        &self,
        session_id: &str,
        candidate: &str,
        _sdp_mid: Option<&str>,
        _sdp_m_line_index: Option<u16>,
    ) {
        let Some(rtc_id) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .copied()
        else {
            return;
        };
        if let Ok(cand) = crate::webrtc::Candidate::from_sdp_string(candidate) {
            let _ = self.webrtc.add_remote_candidate(rtc_id, cand);
        }
    }

    fn on_remote_ice_end(&self, session_id: &str) {
        let Some(rtc_id) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .copied()
        else {
            return;
        };
        let _ = self.webrtc.end_remote_candidates(rtc_id);
    }

    fn on_session_close(&self, session_id: &str, reason: Option<&str>) {
        let removed = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
        // "connected" detaches signaling only. Keep the WebRTC session alive.
        if reason != Some("connected")
            && let Some(rtc_id) = removed
        {
            let _ = self.webrtc.close_api_session(rtc_id);
        }
    }

    fn active_session_count(&self) -> u32 {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len() as u32
    }
}

#[cfg(test)]
mod storage_startup_tests;
