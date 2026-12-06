//! Source authentication, IP verification, and bounded resource guards for camera push ingest.

use super::config::IngestProtocol;
use crate::cameras::{Camera, CameraRecordingMode, CameraTransport, EventRecordingStream};
use std::{
    collections::HashMap,
    fmt,
    net::IpAddr,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};
use subtle::ConstantTimeEq;

/// Total concurrent payload bytes buffered across active FTP/SMTP worker threads.
pub(super) const MAX_GLOBAL_INGRESS_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone)]
pub struct CameraIngestTarget {
    pub ip: IpAddr,
    pub camera_id: String,
    pub storage_label: String,
    pub username: String,
    pub password: String,
    pub allow_ftp: bool,
    pub allow_smtp: bool,
    pub smtp_wake_snapshot: bool,
    pub smtp_wake_record_secs: u64,
    pub camera_transport: CameraTransport,
    pub camera_uid: Option<String>,
    pub camera_username: String,
    pub camera_password: String,
    pub is_reolink: bool,
    pub clip_stream: &'static str,
}

impl fmt::Debug for CameraIngestTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CameraIngestTarget")
            .field("ip", &self.ip)
            .field("camera_id", &self.camera_id)
            .field("storage_label", &self.storage_label)
            .field("username", &self.username)
            .field("password_configured", &!self.password.is_empty())
            .field("allow_ftp", &self.allow_ftp)
            .field("allow_smtp", &self.allow_smtp)
            .field("smtp_wake_snapshot", &self.smtp_wake_snapshot)
            .field("smtp_wake_record_secs", &self.smtp_wake_record_secs)
            .field("camera_transport", &self.camera_transport)
            .field("camera_uid", &self.camera_uid)
            .field("camera_username", &self.camera_username)
            .field(
                "camera_password_configured",
                &!self.camera_password.is_empty(),
            )
            .field("is_reolink", &self.is_reolink)
            .field("clip_stream", &self.clip_stream)
            .finish()
    }
}

pub(super) fn resolve_clip_stream(
    recording_mode: CameraRecordingMode,
    event_recording_stream: EventRecordingStream,
) -> &'static str {
    match recording_mode {
        CameraRecordingMode::Sub => "sub",
        CameraRecordingMode::EventOnly if event_recording_stream == EventRecordingStream::Sub => {
            "sub"
        }
        _ => "main",
    }
}

impl CameraIngestTarget {
    pub fn from_config(
        source: &super::config::SourceConfig,
        camera: &Camera,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            camera.config.ip == source.ip,
            "camera ingest source IP {} does not match camera {}",
            source.ip,
            camera.config.ip
        );
        let camera_id = camera.config.ip.to_string();
        let storage_label = camera
            .config
            .name
            .clone()
            .unwrap_or_else(|| camera_id.clone());
        Ok(Self {
            ip: source.ip,
            camera_id,
            storage_label,
            username: source.username.clone(),
            password: source.password.clone(),
            allow_ftp: source.protocols.contains(&IngestProtocol::Ftp),
            allow_smtp: source.protocols.contains(&IngestProtocol::Smtp),
            smtp_wake_snapshot: source.smtp_wake_snapshot,
            smtp_wake_record_secs: source.smtp_wake_record_secs,
            camera_transport: camera.config.transport,
            camera_uid: camera
                .config
                .uid
                .clone()
                .or_else(|| camera.device.p2p_uid.clone()),
            camera_username: camera.config.username.clone(),
            camera_password: camera.config.password.clone(),
            is_reolink: camera.is_reolink,
            clip_stream: resolve_clip_stream(
                camera.config.recording_mode,
                camera.config.event_recording_stream,
            ),
        })
    }

    pub(super) fn with_camera(
        &self,
        camera: &Camera,
        effective_mode: CameraRecordingMode,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            camera.config.ip == self.ip,
            "camera ingest source IP {} does not match camera {}",
            self.ip,
            camera.config.ip
        );
        let storage_label = camera
            .config
            .name
            .clone()
            .unwrap_or_else(|| self.camera_id.clone());
        Ok(Self {
            ip: self.ip,
            camera_id: self.camera_id.clone(),
            storage_label,
            username: self.username.clone(),
            password: self.password.clone(),
            allow_ftp: self.allow_ftp,
            allow_smtp: self.allow_smtp,
            smtp_wake_snapshot: self.smtp_wake_snapshot,
            smtp_wake_record_secs: self.smtp_wake_record_secs,
            camera_transport: camera.config.transport,
            camera_uid: camera
                .config
                .uid
                .clone()
                .or_else(|| camera.device.p2p_uid.clone()),
            camera_username: camera.config.username.clone(),
            camera_password: camera.config.password.clone(),
            is_reolink: camera.is_reolink,
            clip_stream: resolve_clip_stream(effective_mode, camera.config.event_recording_stream),
        })
    }

    const fn allows_protocol(&self, protocol: IngestProtocol) -> bool {
        match protocol {
            IngestProtocol::Ftp => self.allow_ftp,
            IngestProtocol::Smtp => self.allow_smtp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailureReason {
    UnknownUser,
    CameraInactive,
    ProtocolNotAllowed,
    PeerIpMismatch,
    InvalidPassword,
}

#[derive(Debug, Clone)]
pub(super) struct CameraFence {
    active: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    generation: u64,
}

impl CameraFence {
    pub(super) fn is_current(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.epoch.load(Ordering::Acquire) == self.generation
    }
}

#[derive(Debug)]
struct AuthEntry {
    active: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    target: RwLock<Arc<CameraIngestTarget>>,
}

#[derive(Debug)]
pub struct AuthDirectory {
    by_username: HashMap<String, Arc<AuthEntry>>,
    by_ip: HashMap<IpAddr, Arc<AuthEntry>>,
    trusted_proxy: Option<IpAddr>,
}

impl AuthDirectory {
    #[cfg(test)]
    pub fn new(
        targets: Vec<CameraIngestTarget>,
        trusted_proxy: Option<IpAddr>,
    ) -> anyhow::Result<Self> {
        let entries = targets.into_iter().map(|target| (target, true)).collect();
        Self::new_with_active(entries, trusted_proxy)
    }

    pub(super) fn new_with_active(
        targets: Vec<(CameraIngestTarget, bool)>,
        trusted_proxy: Option<IpAddr>,
    ) -> anyhow::Result<Self> {
        let mut by_username = HashMap::with_capacity(targets.len());
        let mut by_ip = HashMap::with_capacity(targets.len());
        for (target, active) in targets {
            let username = target.username.clone();
            let ip = target.ip.to_canonical();
            let entry = Arc::new(AuthEntry {
                active: Arc::new(AtomicBool::new(active)),
                epoch: Arc::new(AtomicU64::new(1)),
                target: RwLock::new(Arc::new(target)),
            });
            if by_username.insert(username, Arc::clone(&entry)).is_some() {
                anyhow::bail!("duplicate camera ingest username");
            }
            if by_ip.insert(ip, entry).is_some() {
                anyhow::bail!("duplicate camera ingest IP");
            }
        }
        Ok(Self {
            by_username,
            by_ip,
            trusted_proxy: trusted_proxy.map(|ip| ip.to_canonical()),
        })
    }

    pub(super) fn authenticate_fenced(
        &self,
        protocol: IngestProtocol,
        peer_ip: IpAddr,
        username: &str,
        password: &str,
    ) -> Result<(Arc<CameraIngestTarget>, CameraFence), AuthFailureReason> {
        let entry = self
            .by_username
            .get(username)
            .ok_or(AuthFailureReason::UnknownUser)?;
        if !entry.active.load(Ordering::Acquire) {
            return Err(AuthFailureReason::CameraInactive);
        }
        let generation = entry.epoch.load(Ordering::Acquire);
        let target = Arc::clone(
            &entry
                .target
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if !entry.active.load(Ordering::Acquire)
            || entry.epoch.load(Ordering::Acquire) != generation
        {
            return Err(AuthFailureReason::CameraInactive);
        }
        if !target.allows_protocol(protocol) {
            return Err(AuthFailureReason::ProtocolNotAllowed);
        }
        let canonical_peer = peer_ip.to_canonical();
        if canonical_peer != target.ip.to_canonical() && self.trusted_proxy != Some(canonical_peer)
        {
            return Err(AuthFailureReason::PeerIpMismatch);
        }
        if constant_time_str_eq(target.password.as_bytes(), password.as_bytes()) {
            Ok((
                target,
                CameraFence {
                    active: Arc::clone(&entry.active),
                    epoch: Arc::clone(&entry.epoch),
                    generation,
                },
            ))
        } else {
            Err(AuthFailureReason::InvalidPassword)
        }
    }

    #[cfg(test)]
    pub fn authenticate_detailed(
        &self,
        protocol: IngestProtocol,
        peer_ip: IpAddr,
        username: &str,
        password: &str,
    ) -> Result<Arc<CameraIngestTarget>, AuthFailureReason> {
        self.authenticate_fenced(protocol, peer_ip, username, password)
            .map(|(target, _)| target)
    }

    pub(super) fn activate_camera(
        &self,
        camera: &Camera,
        effective_mode: CameraRecordingMode,
    ) -> anyhow::Result<()> {
        let Some(entry) = self.by_ip.get(&camera.config.ip.to_canonical()) else {
            return Ok(());
        };
        {
            let mut guard = entry
                .target
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let updated = guard.with_camera(camera, effective_mode)?;
            *guard = Arc::new(updated);
        }
        bump_epoch(&entry.epoch);
        entry.active.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn refresh_camera(
        &self,
        camera: &Camera,
        effective_mode: CameraRecordingMode,
    ) -> anyhow::Result<()> {
        let Some(entry) = self.by_ip.get(&camera.config.ip.to_canonical()) else {
            return Ok(());
        };
        let mut guard = entry
            .target
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let updated = guard.with_camera(camera, effective_mode)?;
        let credentials_or_stream_changed = updated.clip_stream != guard.clip_stream
            || updated.camera_username != guard.camera_username
            || updated.camera_password != guard.camera_password
            || updated.camera_uid != guard.camera_uid
            || updated.camera_transport != guard.camera_transport
            || updated.storage_label != guard.storage_label;
        *guard = Arc::new(updated);
        if credentials_or_stream_changed {
            bump_epoch(&entry.epoch);
        }
        Ok(())
    }

    pub(super) fn deactivate(&self, ip: IpAddr) {
        if let Some(entry) = self.by_ip.get(&ip.to_canonical()) {
            entry.active.store(false, Ordering::Release);
            bump_epoch(&entry.epoch);
        }
    }

    pub(super) fn deactivate_all(&self) {
        for entry in self.by_ip.values() {
            entry.active.store(false, Ordering::Release);
            bump_epoch(&entry.epoch);
        }
    }

    #[cfg(test)]
    pub(super) fn is_active(&self, ip: IpAddr) -> bool {
        self.by_ip
            .get(&ip.to_canonical())
            .is_some_and(|entry| entry.active.load(Ordering::Acquire))
    }
}

fn bump_epoch(epoch: &AtomicU64) {
    epoch
        .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
            value.checked_add(1)
        })
        .expect("camera ingest generation space exhausted");
}

fn constant_time_str_eq(expected: &[u8], provided: &[u8]) -> bool {
    let mut expected_padded = [0u8; 256];
    let mut provided_padded = [0u8; 256];
    if expected.len() > expected_padded.len() || provided.len() > provided_padded.len() {
        return false;
    }
    expected_padded[..expected.len()].copy_from_slice(expected);
    provided_padded[..provided.len()].copy_from_slice(provided);
    bool::from(expected.len().ct_eq(&provided.len()) & expected_padded.ct_eq(&provided_padded))
}

pub(super) struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl ConnectionPermit {
    pub(super) fn try_acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < max).then_some(count + 1)
            })
            .ok()
            .map(|_| Self {
                active: Arc::clone(active),
            })
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Release);
    }
}

pub(super) struct IngressBudgetGuard {
    total: Arc<AtomicUsize>,
    max_global: usize,
    reserved: usize,
}

impl IngressBudgetGuard {
    pub(super) const fn new(total: Arc<AtomicUsize>, max_global: usize) -> Self {
        Self {
            total,
            max_global,
            reserved: 0,
        }
    }

    pub(super) fn try_reserve(&mut self, delta: usize) -> bool {
        if delta == 0 {
            return true;
        }
        let ok = self
            .total
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current
                    .checked_add(delta)
                    .filter(|next| *next <= self.max_global)
            })
            .is_ok();
        if ok {
            self.reserved = self.reserved.saturating_add(delta);
        }
        ok
    }

    pub(super) fn release_all(&mut self) {
        if self.reserved > 0 {
            self.total.fetch_sub(self.reserved, Ordering::Release);
            self.reserved = 0;
        }
    }
}

impl Drop for IngressBudgetGuard {
    fn drop(&mut self) {
        self.release_all();
    }
}
