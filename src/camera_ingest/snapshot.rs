//! Bounded one-shot Baichuan snapshot fetcher for text-only SMTP alerts.

use super::{
    auth::{CameraFence, CameraIngestTarget},
    events::{acquire_media_permit, send_keeppeek_event},
    ftp::{RecentJpegCache, evict_recent_jpeg},
};
use crate::{
    battery_wake::BatteryWakeHandle,
    keeppeek::KeepPeekEvent,
    privacy::{MediaPermit, PrivacyRegistry},
    reolink::{ReolinkProbeOptions, grab_baichuan_snapshot},
    shutdown::Shutdown,
};
use std::{
    collections::HashSet,
    net::IpAddr,
    sync::{Arc, Mutex, mpsc::SyncSender},
    thread::JoinHandle,
    time::Duration,
};

const MAX_IN_FLIGHT_SNAPSHOTS: usize = 4;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct SnapshotTrigger {
    in_flight: Arc<Mutex<HashSet<IpAddr>>>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    battery_wake: Option<BatteryWakeHandle>,
    privacy: Option<Arc<PrivacyRegistry>>,
    recent_jpegs: RecentJpegCache,
    tx: SyncSender<KeepPeekEvent>,
    shutdown: Shutdown,
}

impl SnapshotTrigger {
    pub(super) fn new(
        tx: SyncSender<KeepPeekEvent>,
        battery_wake: Option<BatteryWakeHandle>,
        privacy: Option<Arc<PrivacyRegistry>>,
        recent_jpegs: RecentJpegCache,
        shutdown: Shutdown,
    ) -> Self {
        Self {
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            workers: Arc::new(Mutex::new(Vec::new())),
            battery_wake,
            privacy,
            recent_jpegs,
            tx,
            shutdown,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn trigger(
        &self,
        target: &CameraIngestTarget,
        fence: &CameraFence,
        event_id: String,
    ) {
        let Some(permit) = acquire_media_permit(self.privacy.as_ref(), &target.camera_id) else {
            evict_recent_jpeg(&self.recent_jpegs, &target.camera_id);
            return;
        };
        self.trigger_with_permit(target, fence, event_id, permit);
    }

    pub(super) fn trigger_with_permit(
        &self,
        target: &CameraIngestTarget,
        fence: &CameraFence,
        event_id: String,
        permit: Option<MediaPermit>,
    ) {
        if !target.is_reolink
            || target.camera_username.trim().is_empty()
            || target.camera_password.is_empty()
            || self.shutdown.is_cancelled()
            || !fence.is_current()
        {
            return;
        }
        if self.privacy.is_some() && permit.is_none() {
            evict_recent_jpeg(&self.recent_jpegs, &target.camera_id);
            return;
        }
        self.reap_finished();
        {
            let mut active = self
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active.len() >= MAX_IN_FLIGHT_SNAPSHOTS || !active.insert(target.ip) {
                return;
            }
        }

        let target = target.clone();
        let fence = fence.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let worker_job = SnapshotWorkerJob {
            target,
            fence,
            event_id,
            permit,
            battery_wake: self.battery_wake.clone(),
            recent_jpegs: Arc::clone(&self.recent_jpegs),
            tx: self.tx.clone(),
            shutdown: self.shutdown.clone(),
        };
        let ip = worker_job.target.ip;
        let Ok(handle) = std::thread::Builder::new()
            .name(format!("smtp-snap-{ip}"))
            .spawn(move || {
                run_snapshot_worker(&worker_job);
                in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&ip);
            })
        else {
            self.in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&ip);
            return;
        };
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(handle);
    }

    pub(super) fn is_finished(&self) -> bool {
        self.workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(JoinHandle::is_finished)
    }

    pub(super) fn join_all(&self) {
        let handles = std::mem::take(
            &mut *self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for handle in handles {
            let _ = handle.join();
        }
    }

    fn reap_finished(&self) {
        let mut handles = self
            .workers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut idx = 0usize;
        while idx < handles.len() {
            if handles[idx].is_finished() {
                let handle = handles.swap_remove(idx);
                let _ = handle.join();
            } else {
                idx += 1;
            }
        }
    }
}

struct SnapshotWorkerJob {
    target: CameraIngestTarget,
    fence: CameraFence,
    event_id: String,
    permit: Option<MediaPermit>,
    battery_wake: Option<BatteryWakeHandle>,
    recent_jpegs: RecentJpegCache,
    tx: SyncSender<KeepPeekEvent>,
    shutdown: Shutdown,
}

fn run_snapshot_worker(job: &SnapshotWorkerJob) {
    if !job.fence.is_current() || job.shutdown.is_cancelled() {
        return;
    }
    if job
        .permit
        .as_ref()
        .is_some_and(|guard| guard.deliver(|| ()).is_none())
    {
        evict_recent_jpeg(&job.recent_jpegs, &job.target.camera_id);
        return;
    }
    let mut options = ReolinkProbeOptions::new(
        job.target.ip,
        job.target.camera_transport,
        job.target.camera_username.clone(),
        job.target.camera_password.clone(),
    );
    options.uid.clone_from(&job.target.camera_uid);
    options.timeout = SNAPSHOT_TIMEOUT;
    match grab_baichuan_snapshot(&options, job.battery_wake.as_ref(), &job.shutdown) {
        Ok(jpeg) => {
            if job.shutdown.is_cancelled() || !job.fence.is_current() {
                return;
            }
            let event = KeepPeekEvent::TimelineEventThumbnail {
                camera_id: job.target.camera_id.clone(),
                event_id: job.event_id.clone(),
                jpeg,
            };
            let deliver = || {
                if !job.fence.is_current() {
                    return Ok(());
                }
                send_keeppeek_event(&job.tx, event)
            };
            let result = match &job.permit {
                Some(p) => {
                    let delivered = p.deliver(deliver);
                    if delivered.is_none() {
                        evict_recent_jpeg(&job.recent_jpegs, &job.target.camera_id);
                    }
                    delivered
                }
                None => Some(deliver()),
            };
            if let Some(Err(error)) = result {
                tracing::warn!(%error, camera_id = %job.target.camera_id, "failed to attach snapshot thumbnail");
            }
        }
        Err(error) => {
            tracing::debug!(ip = %job.target.ip, %error, "on-alert snapshot grab skipped or failed");
        }
    }
}
