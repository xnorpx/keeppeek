use std::net::IpAddr;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::JoinHandle;
use std::time::Duration;

use ::dahua::blocking::Client;
use ::dahua::{Channel, Credentials};

use crate::camera_events::Registry;
use crate::cameras::CameraConfig;
use crate::keeppeek::KeepPeekEvent;
use crate::privacy::PrivacyRegistry;
use crate::shutdown::Shutdown;

const SNAPSHOT_QUEUE_CAPACITY: usize = 4;

pub(super) struct SnapshotJob {
    pub camera_id: String,
    pub event_id: String,
}

pub(super) struct SnapshotWorkerConfig {
    pub origin: String,
    pub username: String,
    pub password: String,
    pub channel: Channel,
    pub ip: IpAddr,
    pub tx: SyncSender<KeepPeekEvent>,
    pub events: Option<Registry>,
    pub privacy: Option<Arc<PrivacyRegistry>>,
    pub shutdown: Shutdown,
}

pub(super) fn spawn(
    camera: &CameraConfig,
    origin: String,
    channel: Channel,
    tx: SyncSender<KeepPeekEvent>,
    events: Option<Registry>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
) -> Option<(SyncSender<SnapshotJob>, JoinHandle<()>)> {
    if !camera.events.snapshots {
        return None;
    }
    let ip = camera.ip;
    let config = SnapshotWorkerConfig {
        origin,
        username: camera.username.clone(),
        password: camera.password.clone(),
        channel,
        ip,
        tx,
        events,
        privacy,
        shutdown,
    };
    let (sent, received) = mpsc::sync_channel(SNAPSHOT_QUEUE_CAPACITY);
    let handle = std::thread::Builder::new()
        .name(format!("dahua-snapshot-{ip}"))
        .spawn(move || run(config, received))
        .ok()?;
    Some((sent, handle))
}

fn run(config: SnapshotWorkerConfig, received: Receiver<SnapshotJob>) {
    let cancel = config.shutdown.clone();
    let credentials = Credentials::new(config.username.clone(), config.password.clone());
    let Ok(mut client) = Client::builder(&config.origin, credentials)
        .cancelled(move || cancel.is_cancelled())
        .build()
    else {
        return;
    };
    while !config.shutdown.is_cancelled() {
        let job = match received.recv_timeout(Duration::from_millis(100)) {
            Ok(job) => job,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if config.shutdown.is_cancelled() {
            return;
        }
        process_job(&mut client, &config, job);
    }
}

pub(super) fn process_job(client: &mut Client, config: &SnapshotWorkerConfig, job: SnapshotJob) {
    let permit = config
        .privacy
        .as_ref()
        .and_then(|reg| reg.media_permit(job.camera_id.as_str().into()));
    if config.privacy.is_some() && permit.is_none() {
        return;
    }
    let Some(jpeg) = fetch_valid_jpeg(client, config.channel) else {
        record_snapshot(config.events.as_ref(), config.ip, false);
        return;
    };
    if config.shutdown.is_cancelled() {
        return;
    }
    deliver_with_permit(config, permit, job, jpeg);
}

pub(super) fn deliver_with_permit(
    config: &SnapshotWorkerConfig,
    permit: Option<crate::privacy::MediaPermit>,
    job: SnapshotJob,
    jpeg: Vec<u8>,
) {
    let delivered = match permit {
        Some(permit) => match permit.deliver(|| {
            config.tx.try_send(KeepPeekEvent::TimelineEventThumbnail {
                camera_id: job.camera_id,
                event_id: job.event_id,
                jpeg,
            })
        }) {
            Some(res) => res.is_ok(),
            None => return,
        },
        None => config
            .tx
            .try_send(KeepPeekEvent::TimelineEventThumbnail {
                camera_id: job.camera_id,
                event_id: job.event_id,
                jpeg,
            })
            .is_ok(),
    };
    record_snapshot(config.events.as_ref(), config.ip, delivered);
}

pub(super) fn fetch_valid_jpeg(client: &mut Client, channel: Channel) -> Option<Vec<u8>> {
    let jpeg = client.snapshot(channel).ok()?;
    crate::storage::events::jpeg_dimensions(&jpeg)
        .is_ok()
        .then_some(jpeg)
}

fn record_snapshot(events: Option<&Registry>, ip: IpAddr, ok: bool) {
    let Some(events) = events else {
        return;
    };
    events.update_vendor(ip, "vendor", |evidence| {
        if ok {
            evidence.snapshots = evidence.snapshots.saturating_add(1);
        } else {
            evidence.snapshot_failures = evidence.snapshot_failures.saturating_add(1);
        }
    });
}
