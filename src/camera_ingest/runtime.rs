//! Shared runtime coordinator for camera FTP/SMTP push ingest and short wake leases.

use super::{
    auth::{AuthDirectory, CameraIngestTarget},
    config::Config,
    ftp::{FtpServer, FtpServerStart, RecentJpegCache, evict_recent_jpeg},
    smtp::{SmtpServer, SmtpServerStart},
    snapshot::SnapshotTrigger,
};
use crate::{
    battery_wake::BatteryWakeHandle,
    cameras::{Camera, CameraRecordingMode, events::EventMode},
    keeppeek::KeepPeekEvent,
    privacy::PrivacyRegistry,
    shutdown::Shutdown,
    storage::StorageHandle,
};
use std::{
    collections::HashMap,
    fmt,
    net::IpAddr,
    sync::{Arc, Mutex, atomic::AtomicUsize, mpsc::SyncSender},
    time::{Duration, Instant},
};

const MAX_WAKE_DURATION: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Default)]
pub struct WakeRegistry {
    leases: Arc<Mutex<HashMap<IpAddr, Instant>>>,
}

impl WakeRegistry {
    pub fn request_wake(&self, ip: IpAddr, duration: Duration) {
        if duration.is_zero() {
            return;
        }
        let ip = ip.to_canonical();
        let bounded = duration.min(MAX_WAKE_DURATION);
        let until = Instant::now() + bounded;
        let mut leases = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = leases.entry(ip).or_insert(until);
        if until > *entry {
            *entry = until;
        }
    }

    pub fn is_wake_active(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        let now = Instant::now();
        let mut leases = self
            .leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        leases.retain(|_, until| *until > now);
        leases.contains_key(&ip)
    }

    pub fn clear_wake(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        self.leases
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ip);
    }
}

pub struct Runtime {
    ftp: Option<FtpServer>,
    smtp: Option<SmtpServer>,
    auth: Arc<AuthDirectory>,
    recent_jpegs: RecentJpegCache,
    #[cfg(test)]
    global_ingress_bytes: Arc<AtomicUsize>,
    snapshot_trigger: SnapshotTrigger,
    wake_registry: WakeRegistry,
    shutdown: Shutdown,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("ftp_enabled", &self.ftp.is_some())
            .field("smtp_enabled", &self.smtp.is_some())
            .field("wake_registry", &self.wake_registry)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    pub fn start(
        config: &Config,
        cameras: &HashMap<IpAddr, Camera>,
        tx: SyncSender<KeepPeekEvent>,
        storage: Option<StorageHandle>,
        battery_wake: Option<BatteryWakeHandle>,
        privacy: Option<Arc<PrivacyRegistry>>,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        config.validate()?;
        let mut targets = Vec::with_capacity(config.sources.len());
        for source in &config.sources {
            let camera = cameras.get(&source.ip).ok_or_else(|| {
                anyhow::anyhow!(
                    "camera ingest source {} is not a configured camera",
                    source.ip
                )
            })?;
            let active = camera.config.events.mode != EventMode::Disabled;
            targets.push((CameraIngestTarget::from_config(source, camera)?, active));
        }
        let auth = Arc::new(AuthDirectory::new_with_active(
            targets,
            config.trusted_proxy,
        )?);
        let wake_registry = WakeRegistry::default();
        let recent_jpegs = RecentJpegCache::default();
        let global_ingress_bytes = Arc::new(AtomicUsize::new(0));
        let snapshot_trigger = SnapshotTrigger::new(
            tx.clone(),
            battery_wake,
            privacy.clone(),
            Arc::clone(&recent_jpegs),
            shutdown.clone(),
        );

        let ftp = if config.ftp.enabled {
            match FtpServer::start(FtpServerStart {
                config: config.ftp.clone(),
                auth: Arc::clone(&auth),
                tx: tx.clone(),
                storage,
                privacy: privacy.clone(),
                global_ingress_bytes: Arc::clone(&global_ingress_bytes),
                recent_jpegs: Arc::clone(&recent_jpegs),
                shutdown: shutdown.clone(),
            }) {
                Ok(server) => Some(server),
                Err(error) => {
                    shutdown.cancel();
                    return Err(error);
                }
            }
        } else {
            None
        };

        let smtp = if config.smtp.enabled {
            match SmtpServer::start(SmtpServerStart {
                config: config.smtp.clone(),
                auth: Arc::clone(&auth),
                tx,
                wake_registry: wake_registry.clone(),
                snapshot_trigger: snapshot_trigger.clone(),
                privacy,
                global_ingress_bytes: Arc::clone(&global_ingress_bytes),
                recent_jpegs: Arc::clone(&recent_jpegs),
                shutdown: shutdown.clone(),
            }) {
                Ok(server) => Some(server),
                Err(error) => {
                    shutdown.cancel();
                    if let Some(ftp) = ftp {
                        ftp.join();
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };

        if let Some(ftp) = &ftp {
            tracing::info!(
                bind = %ftp.addr(),
                passive_port_min = config.ftp.passive_port_min,
                passive_port_max = config.ftp.passive_port_max,
                "camera FTP ingest server listening",
            );
        }
        if let Some(smtp) = &smtp {
            tracing::info!(bind = %smtp.addr(), "camera SMTP ingest server listening");
        }

        Ok(Self {
            ftp,
            smtp,
            auth,
            recent_jpegs,
            #[cfg(test)]
            global_ingress_bytes,
            snapshot_trigger,
            wake_registry,
            shutdown,
        })
    }

    #[cfg(test)]
    pub fn ftp_addr(&self) -> Option<std::net::SocketAddr> {
        self.ftp.as_ref().map(FtpServer::addr)
    }

    #[cfg(test)]
    pub fn smtp_addr(&self) -> Option<std::net::SocketAddr> {
        self.smtp.as_ref().map(SmtpServer::addr)
    }

    #[cfg(test)]
    pub(super) fn global_ingress_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.global_ingress_bytes)
    }

    #[cfg(test)]
    pub(super) fn is_camera_active(&self, camera_ip: IpAddr) -> bool {
        self.auth.is_active(camera_ip)
    }

    pub fn wake_registry(&self) -> WakeRegistry {
        self.wake_registry.clone()
    }

    pub fn activate_camera(&self, camera: &Camera, effective_mode: CameraRecordingMode) {
        if let Err(error) = self.auth.activate_camera(camera, effective_mode) {
            tracing::warn!(
                ip = %camera.config.ip,
                %error,
                "failed to activate camera ingest target",
            );
        }
    }

    pub fn refresh_camera(&self, camera: &Camera, effective_mode: CameraRecordingMode) {
        if let Err(error) = self.auth.refresh_camera(camera, effective_mode) {
            tracing::warn!(
                ip = %camera.config.ip,
                %error,
                "failed to refresh camera ingest target",
            );
        }
    }

    pub fn deactivate(&self, camera_ip: IpAddr) {
        let canonical = camera_ip.to_canonical();
        self.auth.deactivate(canonical);
        self.clear_camera_state(canonical);
    }

    pub fn clear_camera_state(&self, camera_ip: IpAddr) {
        let canonical = camera_ip.to_canonical();
        self.wake_registry.clear_wake(canonical);
        evict_recent_jpeg(&self.recent_jpegs, &canonical.to_string());
        if let Some(ftp) = &self.ftp {
            ftp.clear_camera_state(&canonical.to_string());
        }
    }

    pub fn cancel(&self) {
        self.auth.deactivate_all();
        self.shutdown.cancel();
    }

    pub fn is_finished(&self) -> bool {
        self.ftp.as_ref().is_none_or(FtpServer::is_finished)
            && self.smtp.as_ref().is_none_or(SmtpServer::is_finished)
            && self.snapshot_trigger.is_finished()
    }

    pub fn join(self) {
        self.shutdown.cancel();
        if let Some(ftp) = self.ftp {
            ftp.join();
        }
        if let Some(smtp) = self.smtp {
            smtp.join();
        }
        self.snapshot_trigger.join_all();
    }
}
