//! HomeKit Accessory Protocol (HAP) camera export runtime.
//!
//! Exports explicitly opted-in KeepPeek cameras as standalone Apple Home IP
//! camera accessories over HAP TCP, mDNS, and SRTP without opening duplicate
//! camera connections.

pub mod config;
pub mod connection;
pub mod mdns;
pub mod media;
pub mod state;

use crate::{
    homekit::{
        config::{CameraHomeKitConfig, HomeKitConfig, HomeKitProfile},
        connection::{
            AccessoryRuntime, AccessoryTcpServer, PairingsChangedCallback, SnapshotError,
            SnapshotProvider,
        },
        mdns::{MdnsResponder, MdnsService, SentMdnsPacket},
        media::{MediaAccessoryOptions, MediaSlotManager},
        state::{AccessoryState, HomeKitStateStore},
    },
    privacy::PrivacyRegistry,
    shutdown::Shutdown,
    webrtc::WebRtc,
};
use crossbeam_channel::Receiver;
use hap_video::{
    model::{AccessoryDatabase, AccessoryInformation, CameraAccessoryConfig},
    setup::{AccessoryCategory, AccessoryId, BonjourStatus, SetupCode, SetupId, SetupPayload},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::IpAddr,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
};

/// Callback fetching a bounded resized JPEG snapshot for `(camera_id, width, height)`.
pub type CameraSnapshotCallback =
    Arc<dyn Fn(&str, u32, u32) -> Result<Vec<u8>, SnapshotError> + Send + Sync>;

/// Camera metadata required to export one KeepPeek camera as a HomeKit accessory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeKitCameraTarget {
    /// Stable camera `profile_identity` UUID from `config.toml`.
    pub profile_identity: String,
    /// Runtime camera identifier (typically camera IP or canonical source ID).
    pub camera_id: String,
    /// Camera IP address used to subscribe to `Publisher` live streams and motion events.
    pub camera_ip: IpAddr,
    /// Human-readable KeepPeek camera name.
    pub camera_name: String,
    /// Reported or fallback camera manufacturer.
    pub manufacturer: String,
    /// Reported or fallback camera model.
    pub model: String,
    /// Stable serial number exposed in `AccessoryInformation`.
    pub serial_number: String,
    /// Firmware revision exposed in `AccessoryInformation`.
    pub firmware_revision: String,
}

/// Lifecycle state reported for one camera in [`HomeKitStatus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeKitAccessoryState {
    /// Camera is not opted in or global HomeKit export is disabled.
    Disabled,
    /// Accessory TCP listener is bound and serving HAP requests.
    Running,
    /// Accessory failed to start or encountered a fatal startup error.
    Error,
}

/// Non-secret live status summary for one configured camera.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HomeKitCameraStatus {
    pub profile_identity: String,
    pub camera_id: String,
    pub camera_name: String,
    pub display_name: String,
    pub enabled: bool,
    pub state: HomeKitAccessoryState,
    pub bind_address: String,
    pub port: Option<u16>,
    pub paired: bool,
    pub pairing_count: usize,
    pub active_connections: usize,
    pub active_streams: usize,
    pub negotiated_profile: String,
    pub negotiated_codec: Option<String>,
    pub negotiated_resolution: Option<String>,
    pub audio_active: bool,
    pub transcoding: bool,
    pub last_error: Option<String>,
}

/// Non-secret aggregate status snapshot for the HomeKit subsystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HomeKitStatus {
    pub enabled: bool,
    pub mdns_healthy: bool,
    pub mdns_error: Option<String>,
    pub cameras: Vec<HomeKitCameraStatus>,
}

/// Explicit administrator-only setup payload returned by [`HomeKitHandle::reveal_setup_payload`].
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct HomeKitSetupReveal {
    pub profile_identity: String,
    pub display_name: String,
    pub setup_code: String,
    pub setup_uri: String,
    pub qr_svg: String,
    pub paired: bool,
}

impl fmt::Debug for HomeKitSetupReveal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HomeKitSetupReveal")
            .field("profile_identity", &self.profile_identity)
            .field("display_name", &self.display_name)
            .field("setup_code", &"<redacted>")
            .field("setup_uri", &"<redacted>")
            .field("qr_svg", &"<redacted>")
            .field("paired", &self.paired)
            .finish()
    }
}

enum MdnsBackend {
    Live,
    Offline {
        packet_rx: Mutex<Option<Receiver<SentMdnsPacket>>>,
    },
}

struct RunningAccessory {
    camera_ip: IpAddr,
    bind_ip: IpAddr,
    port: u16,
    display_name: String,
    runtime: Arc<AccessoryRuntime>,
    media: Arc<MediaSlotManager>,
    server: AccessoryTcpServer,
}

struct ServiceInner {
    config: HomeKitConfig,
    targets: BTreeMap<String, HomeKitCameraTarget>,
    state_store: HomeKitStateStore,
    webrtc: WebRtc,
    privacy: Arc<PrivacyRegistry>,
    snapshot_callback: CameraSnapshotCallback,
    shutdown: Shutdown,
    mdns_backend: MdnsBackend,
    mdns: Option<MdnsResponder>,
    mdns_bind_ip: Option<IpAddr>,
    mdns_error: Option<String>,
    running: HashMap<String, RunningAccessory>,
    startup_errors: HashMap<String, String>,
    stopped: bool,
}

/// Owning service lifecycle manager for HomeKit HAP camera export.
pub struct HomeKitService {
    inner: Arc<Mutex<ServiceInner>>,
}

/// Cloneable thread-safe control handle to a running [`HomeKitService`].
#[derive(Clone)]
pub struct HomeKitHandle {
    inner: Arc<Mutex<ServiceInner>>,
}

impl HomeKitService {
    /// Opens the durable `homekit.db` store and starts the HomeKit service with live mDNS.
    ///
    /// When `config.enabled` is `false` or no camera is opted in, opens no TCP
    /// listeners and starts no mDNS responder.
    ///
    /// # Errors
    /// Returns an error if `config` is invalid or `homekit.db` fails safety/integrity checks.
    pub fn start(
        state_db_path: &Path,
        config: HomeKitConfig,
        camera_targets: Vec<HomeKitCameraTarget>,
        webrtc: WebRtc,
        privacy: Arc<PrivacyRegistry>,
        snapshot_callback: CameraSnapshotCallback,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        Self::start_inner(
            state_db_path,
            config,
            camera_targets,
            webrtc,
            privacy,
            snapshot_callback,
            shutdown,
            MdnsBackend::Live,
        )
    }

    /// Starts the HomeKit service using an offline in-memory mDNS responder for tests.
    ///
    /// Returns the service plus a helper to take the offline mDNS packet receiver
    /// once mDNS starts.
    ///
    /// # Errors
    /// Returns an error if `config` is invalid or `homekit.db` cannot be opened.
    pub fn start_with_offline_mdns(
        state_db_path: &Path,
        config: HomeKitConfig,
        camera_targets: Vec<HomeKitCameraTarget>,
        webrtc: WebRtc,
        privacy: Arc<PrivacyRegistry>,
        snapshot_callback: CameraSnapshotCallback,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        Self::start_inner(
            state_db_path,
            config,
            camera_targets,
            webrtc,
            privacy,
            snapshot_callback,
            shutdown,
            MdnsBackend::Offline {
                packet_rx: Mutex::new(None),
            },
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal constructor forwards explicit subsystem handles for both live and test mDNS"
    )]
    fn start_inner(
        state_db_path: &Path,
        config: HomeKitConfig,
        camera_targets: Vec<HomeKitCameraTarget>,
        webrtc: WebRtc,
        privacy: Arc<PrivacyRegistry>,
        snapshot_callback: CameraSnapshotCallback,
        shutdown: Shutdown,
        mdns_backend: MdnsBackend,
    ) -> anyhow::Result<Self> {
        config.validate()?;
        let state_store = HomeKitStateStore::open(state_db_path)
            .map_err(|error| anyhow::anyhow!("failed to open HomeKit state store: {error}"))?;
        let targets = index_targets(camera_targets);
        let inner = Arc::new(Mutex::new(ServiceInner {
            config,
            targets,
            state_store,
            webrtc,
            privacy,
            snapshot_callback,
            shutdown,
            mdns_backend,
            mdns: None,
            mdns_bind_ip: None,
            mdns_error: None,
            running: HashMap::new(),
            startup_errors: HashMap::new(),
            stopped: false,
        }));
        reconcile_service(&inner)?;
        Ok(Self { inner })
    }

    /// Returns a cloneable [`HomeKitHandle`] for runtime operations.
    #[must_use]
    pub fn handle(&self) -> HomeKitHandle {
        HomeKitHandle {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Takes the offline mDNS packet receiver when started with [`Self::start_with_offline_mdns`].
    #[must_use]
    pub fn take_offline_mdns_rx(&self) -> Option<Receiver<SentMdnsPacket>> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &inner.mdns_backend {
            MdnsBackend::Offline { packet_rx } => packet_rx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
            MdnsBackend::Live => None,
        }
    }

    /// Stops all accessory listeners, media streams, and mDNS advertisements cleanly.
    pub fn shutdown(self) {
        self.handle().shutdown();
    }
}

impl Drop for HomeKitService {
    fn drop(&mut self) {
        self.handle().shutdown();
    }
}

impl HomeKitHandle {
    /// Returns a snapshot of the active [`HomeKitConfig`].
    #[must_use]
    pub fn config(&self) -> HomeKitConfig {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .clone()
    }

    /// Returns the monotonic configuration revision.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .config
            .revision
    }

    /// Returns the non-secret runtime status of HomeKit and every configured camera.
    ///
    /// Never exposes setup codes, setup URIs, QR SVGs, signing seeds, or keys.
    #[must_use]
    pub fn status(&self) -> HomeKitStatus {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let negotiated_profile = profile_name(inner.config.profile).to_owned();
        let runtime_mdns_error = inner.mdns.as_ref().and_then(MdnsResponder::last_error);
        let mdns_error = inner.mdns_error.clone().or(runtime_mdns_error);
        let mdns_healthy = if !inner.config.enabled || inner.running.is_empty() {
            mdns_error.is_none()
        } else {
            inner.mdns.is_some() && mdns_error.is_none()
        };
        let mut cameras = Vec::with_capacity(inner.targets.len());
        for (profile_identity, target) in &inner.targets {
            let cam_cfg = inner.config.camera(profile_identity);
            let exported = inner.config.is_camera_exported(profile_identity);
            let display_name = resolve_display_name(target, &cam_cfg);
            let pairing_count = inner
                .state_store
                .list_pairings(profile_identity)
                .map_or(0, |list| list.len());
            let paired = pairing_count > 0;
            let persisted_port = inner
                .state_store
                .get_accessory(profile_identity)
                .ok()
                .flatten()
                .map(|row| row.allocated_port);

            if let Some(running) = inner.running.get(profile_identity) {
                let media_snap = running.media.snapshot();
                cameras.push(HomeKitCameraStatus {
                    profile_identity: profile_identity.clone(),
                    camera_id: target.camera_id.clone(),
                    camera_name: target.camera_name.clone(),
                    display_name: running.display_name.clone(),
                    enabled: cam_cfg.enabled,
                    state: HomeKitAccessoryState::Running,
                    bind_address: running.bind_ip.to_string(),
                    port: Some(running.port),
                    paired,
                    pairing_count,
                    active_connections: running.runtime.active_connection_count(),
                    active_streams: media_snap.active_streams,
                    negotiated_profile: negotiated_profile.clone(),
                    negotiated_codec: media_snap.negotiated_codec,
                    negotiated_resolution: media_snap.negotiated_resolution,
                    audio_active: media_snap.audio_active,
                    transcoding: media_snap.transcoding,
                    last_error: media_snap.last_error,
                });
            } else if let Some(error) = inner.startup_errors.get(profile_identity) {
                cameras.push(HomeKitCameraStatus {
                    profile_identity: profile_identity.clone(),
                    camera_id: target.camera_id.clone(),
                    camera_name: target.camera_name.clone(),
                    display_name,
                    enabled: cam_cfg.enabled,
                    state: HomeKitAccessoryState::Error,
                    bind_address: inner.config.bind.clone(),
                    port: persisted_port.or(cam_cfg.port),
                    paired,
                    pairing_count,
                    active_connections: 0,
                    active_streams: 0,
                    negotiated_profile: negotiated_profile.clone(),
                    negotiated_codec: None,
                    negotiated_resolution: None,
                    audio_active: false,
                    transcoding: false,
                    last_error: Some(error.clone()),
                });
            } else {
                cameras.push(HomeKitCameraStatus {
                    profile_identity: profile_identity.clone(),
                    camera_id: target.camera_id.clone(),
                    camera_name: target.camera_name.clone(),
                    display_name,
                    enabled: cam_cfg.enabled,
                    state: if exported {
                        HomeKitAccessoryState::Error
                    } else {
                        HomeKitAccessoryState::Disabled
                    },
                    bind_address: inner.config.bind.clone(),
                    port: persisted_port.or(cam_cfg.port),
                    paired,
                    pairing_count,
                    active_connections: 0,
                    active_streams: 0,
                    negotiated_profile: negotiated_profile.clone(),
                    negotiated_codec: None,
                    negotiated_resolution: None,
                    audio_active: false,
                    transcoding: false,
                    last_error: None,
                });
            }
        }

        HomeKitStatus {
            enabled: inner.config.enabled,
            mdns_healthy,
            mdns_error,
            cameras,
        }
    }

    /// Explicitly reveals the setup code, `X-HM://` URI, and QR SVG for one exported camera.
    ///
    /// # Errors
    /// Returns an error if the camera is unknown or has not been exported/initialized.
    pub fn reveal_setup_payload(
        &self,
        profile_identity: &str,
    ) -> anyhow::Result<HomeKitSetupReveal> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = inner
            .targets
            .get(profile_identity)
            .ok_or_else(|| anyhow::anyhow!("unknown HomeKit camera '{profile_identity}'"))?;
        let cam_cfg = inner.config.camera(profile_identity);
        let display_name = resolve_display_name(target, &cam_cfg);
        let state = inner
            .state_store
            .get_accessory(profile_identity)
            .map_err(|error| anyhow::anyhow!("unable to load HomeKit accessory state: {error}"))?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "HomeKit accessory '{profile_identity}' is not exported yet; enable it first"
                )
            })?;
        let paired = inner
            .state_store
            .list_pairings(profile_identity)
            .is_ok_and(|list| !list.is_empty());
        let payload = build_setup_payload(&state)?;
        Ok(HomeKitSetupReveal {
            profile_identity: profile_identity.to_owned(),
            display_name,
            setup_code: payload.code().formatted(),
            setup_uri: payload.uri(),
            qr_svg: payload.qr_svg(),
            paired,
        })
    }

    /// Applies updated global/per-camera HomeKit settings and camera metadata live.
    ///
    /// # Errors
    /// Returns an error if `config` fails validation.
    pub fn apply_config(
        &self,
        config: HomeKitConfig,
        camera_targets: Option<Vec<HomeKitCameraTarget>>,
    ) -> anyhow::Result<()> {
        config.validate()?;
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.stopped {
                return Ok(());
            }
            inner.config = config;
            if let Some(targets) = camera_targets {
                inner.targets = index_targets(targets);
            }
        }
        reconcile_service(&self.inner)
    }

    /// Factory-resets pairings and rotates setup credentials for one camera accessory.
    ///
    /// Disconnects all active sessions for that accessory and restores mDNS `sf=1`.
    ///
    /// # Errors
    /// Returns an error if `profile_identity` is unknown or not initialized.
    pub fn reset_pairings(&self, profile_identity: &str) -> anyhow::Result<()> {
        let runtime_to_disconnect = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            anyhow::ensure!(
                inner.targets.contains_key(profile_identity),
                "unknown HomeKit camera '{profile_identity}'"
            );
            let rotated = inner
                .state_store
                .factory_reset_accessory(profile_identity)
                .map_err(|error| anyhow::anyhow!("failed to reset HomeKit pairings: {error}"))?;
            inner.running.get(profile_identity).map(|running| {
                if let Some(mdns) = &inner.mdns
                    && let Ok(svc) =
                        build_mdns_service(profile_identity, &running.display_name, &rotated, false)
                {
                    let _ = mdns.upsert_service(svc);
                }
                Arc::clone(&running.runtime)
            })
        };
        if let Some(runtime) = runtime_to_disconnect {
            runtime.disconnect_all_connections();
        }
        Ok(())
    }

    /// Forwards a camera motion transition to any running HomeKit accessory for `camera_ip`.
    ///
    /// Checks privacy fail-closed and operates independently of local recording.
    pub fn handle_motion_event(&self, camera_ip: IpAddr, active: bool) {
        let targets: Vec<(String, Arc<AccessoryRuntime>, Arc<PrivacyRegistry>)> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !inner.config.enabled {
                return;
            }
            inner
                .running
                .iter()
                .filter(|(_, acc)| acc.camera_ip == camera_ip)
                .map(|(profile_id, acc)| {
                    let camera_id = inner
                        .targets
                        .get(profile_id)
                        .map_or_else(|| camera_ip.to_string(), |t| t.camera_id.clone());
                    (
                        camera_id,
                        Arc::clone(&acc.runtime),
                        Arc::clone(&inner.privacy),
                    )
                })
                .collect()
        };
        let now = chrono::Utc::now();
        let ip_str = camera_ip.to_string();
        for (camera_id, runtime, privacy) in targets {
            let effective = if active {
                let by_ip = privacy.decision(&ip_str, now);
                let by_id = privacy.decision(&camera_id, now);
                matches!((by_ip, by_id), (Ok((false, _)), Ok((false, _))))
            } else {
                false
            };
            runtime.set_motion_detected(effective);
        }
    }

    /// Stops all listeners, active streams, and mDNS advertisements cleanly.
    pub fn shutdown(&self) {
        let (servers, mdns) = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if inner.stopped {
                return;
            }
            inner.stopped = true;
            let servers: Vec<RunningAccessory> =
                inner.running.drain().map(|(_, acc)| acc).collect();
            let mdns = inner.mdns.take();
            inner.mdns_bind_ip = None;
            (servers, mdns)
        };
        for acc in servers {
            acc.server.stop();
        }
        if let Some(responder) = mdns {
            responder.stop();
        }
    }
}

fn reconcile_service(inner_arc: &Arc<Mutex<ServiceInner>>) -> anyhow::Result<()> {
    let (to_stop, old_mdns, bind_ip, desired_keys) = {
        let mut inner = inner_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.stopped {
            return Ok(());
        }

        let bind_ip = inner.config.bind_ip()?;
        let desired_keys: Vec<String> = if inner.config.enabled {
            inner
                .targets
                .keys()
                .filter(|key| inner.config.is_camera_exported(key))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        let remove_keys: Vec<String> = inner
            .running
            .iter()
            .filter(|(key, acc)| {
                !desired_keys.contains(key) || acc.bind_ip != bind_ip || {
                    let cam_cfg = inner.config.camera(key);
                    cam_cfg.port.is_some_and(|explicit| explicit != acc.port)
                }
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut to_stop = Vec::with_capacity(remove_keys.len());
        for key in remove_keys {
            if let Some(mdns) = &inner.mdns {
                let _ = mdns.remove_service(&key);
            }
            if let Some(acc) = inner.running.remove(&key) {
                to_stop.push(acc);
            }
        }
        inner.startup_errors.clear();

        let old_mdns = if desired_keys.is_empty() || inner.mdns_bind_ip != Some(bind_ip) {
            inner.mdns_bind_ip = None;
            inner.mdns_error = None;
            inner.mdns.take()
        } else {
            None
        };
        (to_stop, old_mdns, bind_ip, desired_keys)
    };

    // Release removed TCP listeners and old mDNS socket before rebinding.
    for acc in to_stop {
        acc.server.stop();
    }
    if let Some(responder) = old_mdns {
        responder.stop();
    }

    if desired_keys.is_empty() {
        return Ok(());
    }

    let mut inner = inner_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if inner.stopped {
        return Ok(());
    }
    if inner.mdns.is_none() {
        start_mdns_responder(&mut inner, bind_ip);
    }
    for profile_identity in desired_keys {
        reconcile_single_camera(&mut inner, inner_arc, &profile_identity, bind_ip);
    }
    Ok(())
}

fn start_mdns_responder(inner: &mut ServiceInner, bind_ip: IpAddr) {
    inner.mdns_error = None;
    let result = match &inner.mdns_backend {
        MdnsBackend::Live => MdnsResponder::start(bind_ip, inner.shutdown.clone()),
        MdnsBackend::Offline { packet_rx } => {
            let advertised = if bind_ip.is_unspecified() {
                vec![IpAddr::from([127, 0, 0, 1])]
            } else {
                vec![bind_ip]
            };
            MdnsResponder::start_offline(advertised, inner.shutdown.clone()).map(|(resp, rx)| {
                *packet_rx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rx);
                resp
            })
        }
    };
    match result {
        Ok(responder) => {
            inner.mdns = Some(responder);
            inner.mdns_bind_ip = Some(bind_ip);
        }
        Err(error) => {
            tracing::warn!(%error, "HomeKit mDNS responder unavailable");
            inner.mdns = None;
            inner.mdns_bind_ip = None;
            inner.mdns_error = Some(error.to_string());
        }
    }
}

fn reconcile_single_camera(
    inner: &mut ServiceInner,
    inner_arc: &Arc<Mutex<ServiceInner>>,
    profile_identity: &str,
    bind_ip: IpAddr,
) {
    let Some(target) = inner.targets.get(profile_identity).cloned() else {
        return;
    };
    let cam_cfg = inner.config.camera(profile_identity);
    let display_name = resolve_display_name(&target, &cam_cfg);
    let accessory_cfg = build_camera_accessory_config(&target, &display_name, &cam_cfg);
    let db_fingerprint = match AccessoryDatabase::standalone_camera(&accessory_cfg)
        .and_then(|db| db.fingerprint())
    {
        Ok(fp) => fp,
        Err(error) => {
            inner
                .startup_errors
                .insert(profile_identity.to_owned(), error.to_string());
            return;
        }
    };

    if let Some(existing) = inner.running.get_mut(profile_identity) {
        existing.media.update_options(MediaAccessoryOptions {
            stream_preference: cam_cfg.stream_preference,
            audio_enabled: cam_cfg.audio_enabled,
        });
        if let Ok(fp) = existing.runtime.update_camera_config(accessory_cfg)
            && let Ok(update) = inner
                .state_store
                .update_db_fingerprint(profile_identity, &fp)
        {
            let name_changed = existing.display_name != display_name;
            existing.display_name.clone_from(&display_name);
            if (update.changed || name_changed)
                && let Ok(Some(state)) = inner.state_store.get_accessory(profile_identity)
            {
                let paired = inner
                    .state_store
                    .list_pairings(profile_identity)
                    .is_ok_and(|list| !list.is_empty());
                if let Some(mdns) = &inner.mdns
                    && let Ok(svc) =
                        build_mdns_service(profile_identity, &display_name, &state, paired)
                {
                    let _ = mdns.upsert_service(svc);
                }
            }
        }
        return;
    }

    let state = match inner.state_store.get_or_create_accessory(
        profile_identity,
        cam_cfg.port,
        inner.config.port_start,
        inner.config.port_end,
        &db_fingerprint,
    ) {
        Ok(mut row) => {
            if let Ok(update) = inner
                .state_store
                .update_db_fingerprint(profile_identity, &db_fingerprint)
            {
                row.config_number = update.config_number;
                row.db_fingerprint = db_fingerprint;
            }
            row
        }
        Err(error) => {
            inner
                .startup_errors
                .insert(profile_identity.to_owned(), error.to_string());
            return;
        }
    };

    let runtime_weak: Arc<OnceLock<Weak<AccessoryRuntime>>> = Arc::new(OnceLock::new());
    let status_weak = Arc::clone(&runtime_weak);
    let media = Arc::new(MediaSlotManager::new(
        target.camera_ip,
        inner.webrtc.clone(),
        MediaAccessoryOptions {
            stream_preference: cam_cfg.stream_preference,
            audio_enabled: cam_cfg.audio_enabled,
        },
        Arc::new(move |slot, status| {
            if let Some(weak) = status_weak.get()
                && let Some(rt) = weak.upgrade()
            {
                rt.broadcast_streaming_status(slot, status);
            }
        }),
    ));

    let snapshot_cb = Arc::clone(&inner.snapshot_callback);
    let camera_id_for_snap = target.camera_id.clone();
    let snapshot_provider: SnapshotProvider =
        Arc::new(move |w, h| snapshot_cb(&camera_id_for_snap, w, h));

    let mdns_inner = Arc::downgrade(inner_arc);
    let profile_for_cb = profile_identity.to_owned();
    let on_pairings_changed: PairingsChangedCallback = Arc::new(move |paired| {
        if let Some(service_inner) = mdns_inner.upgrade() {
            update_mdns_paired_flag(&service_inner, &profile_for_cb, paired);
        }
    });

    let runtime = match AccessoryRuntime::new(
        profile_identity.to_owned(),
        inner.state_store.clone(),
        accessory_cfg,
        Arc::clone(&media),
        snapshot_provider,
        on_pairings_changed,
    ) {
        Ok(rt) => Arc::new(rt),
        Err(error) => {
            inner
                .startup_errors
                .insert(profile_identity.to_owned(), error.to_string());
            return;
        }
    };
    let _ = runtime_weak.set(Arc::downgrade(&runtime));

    let server =
        match AccessoryTcpServer::start(bind_ip, state.allocated_port, Arc::clone(&runtime)) {
            Ok(srv) => srv,
            Err(error) => {
                inner
                    .startup_errors
                    .insert(profile_identity.to_owned(), error.to_string());
                return;
            }
        };

    let paired = inner
        .state_store
        .list_pairings(profile_identity)
        .is_ok_and(|list| !list.is_empty());
    if let Some(mdns) = &inner.mdns
        && let Ok(svc) = build_mdns_service(profile_identity, &display_name, &state, paired)
    {
        let _ = mdns.upsert_service(svc);
    }

    inner.running.insert(
        profile_identity.to_owned(),
        RunningAccessory {
            camera_ip: target.camera_ip,
            bind_ip,
            port: state.allocated_port,
            display_name,
            runtime,
            media,
            server,
        },
    );
}

fn update_mdns_paired_flag(
    inner_arc: &Arc<Mutex<ServiceInner>>,
    profile_identity: &str,
    paired: bool,
) {
    let inner = inner_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(running) = inner.running.get(profile_identity) else {
        return;
    };
    let Some(mdns) = &inner.mdns else {
        return;
    };
    let Ok(Some(state)) = inner.state_store.get_accessory(profile_identity) else {
        return;
    };
    if let Ok(svc) = build_mdns_service(profile_identity, &running.display_name, &state, paired) {
        let _ = mdns.upsert_service(svc);
    }
}

fn index_targets(targets: Vec<HomeKitCameraTarget>) -> BTreeMap<String, HomeKitCameraTarget> {
    let mut map = BTreeMap::new();
    for target in targets {
        map.insert(target.profile_identity.clone(), target);
    }
    map
}

fn resolve_display_name(target: &HomeKitCameraTarget, cam_cfg: &CameraHomeKitConfig) -> String {
    let raw = cam_cfg
        .trimmed_name()
        .or_else(|| {
            let trimmed = target.camera_name.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .unwrap_or(target.camera_id.as_str());
    sanitize_mdns_instance_name(raw)
}

fn sanitize_mdns_instance_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > 63 {
            break;
        }
        out.push(ch);
    }
    if out.is_empty() {
        "KeepPeek Camera".to_owned()
    } else {
        out
    }
}

fn build_camera_accessory_config(
    target: &HomeKitCameraTarget,
    display_name: &str,
    cam_cfg: &CameraHomeKitConfig,
) -> CameraAccessoryConfig {
    CameraAccessoryConfig {
        information: AccessoryInformation {
            name: display_name.to_owned(),
            manufacturer: non_empty_or(&target.manufacturer, "KeepPeek"),
            model: non_empty_or(&target.model, "IP Camera"),
            serial_number: non_empty_or(&target.serial_number, &target.profile_identity),
            firmware_revision: non_empty_or(&target.firmware_revision, env!("CARGO_PKG_VERSION")),
        },
        resolutions: Vec::new(),
        audio_enabled: cam_cfg.audio_enabled,
        motion_enabled: cam_cfg.motion_enabled,
    }
}

fn non_empty_or(value: &str, fallback: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn build_setup_payload(state: &AccessoryState) -> anyhow::Result<SetupPayload> {
    let code = SetupCode::parse(state.setup_code.as_str())
        .map_err(|error| anyhow::anyhow!("invalid persisted HomeKit setup code: {error}"))?;
    let setup_id = SetupId::parse(&state.setup_id)
        .map_err(|error| anyhow::anyhow!("invalid persisted HomeKit setup id: {error}"))?;
    let accessory_id = AccessoryId::parse(&state.accessory_id)
        .map_err(|error| anyhow::anyhow!("invalid persisted HomeKit accessory id: {error}"))?;
    Ok(SetupPayload::new(
        code,
        setup_id,
        accessory_id,
        AccessoryCategory::IpCamera,
    ))
}

fn build_mdns_service(
    profile_identity: &str,
    display_name: &str,
    state: &AccessoryState,
    paired: bool,
) -> anyhow::Result<MdnsService> {
    let payload = build_setup_payload(state)?;
    let status = if paired {
        BonjourStatus::Paired
    } else {
        BonjourStatus::NotPaired
    };
    let txt_records = payload
        .bonjour_txt_pairs(display_name, state.config_number, status)
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    let hex_id: String = state
        .accessory_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let host_label = format!("keeppeek-{hex_id}");
    Ok(MdnsService {
        key: profile_identity.to_owned(),
        instance_name: sanitize_mdns_instance_name(display_name),
        host_label,
        port: state.allocated_port,
        txt_records,
    })
}

const fn profile_name(profile: HomeKitProfile) -> &'static str {
    match profile {
        HomeKitProfile::Legacy => "legacy",
        HomeKitProfile::Experimental2026 => "experimental_2026",
    }
}
