use std::net::IpAddr;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ::isapi::Credentials;
use ::isapi::blocking::Client;

use crate::camera_events::Registry;
use crate::cameras::CameraConfig;
use crate::keeppeek::KeepPeekEvent;
use crate::privacy::PrivacyRegistry;
use crate::shutdown::Shutdown;

const SNAPSHOT_QUEUE_CAPACITY: usize = 4;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct SnapshotJob {
    pub camera_id: String,
    pub event_id: String,
}

pub(super) fn spawn(
    camera: &CameraConfig,
    origin: String,
    channel: u32,
    tx: SyncSender<KeepPeekEvent>,
    events: Option<Registry>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
) -> Option<(SyncSender<SnapshotJob>, JoinHandle<()>)> {
    if !camera.events.snapshots || channel == 0 {
        return None;
    }
    let ip = camera.ip;
    let username = camera.username.clone();
    let password = camera.password.clone();
    let (sent, received) = mpsc::sync_channel(SNAPSHOT_QUEUE_CAPACITY);
    let handle = std::thread::Builder::new()
        .name(format!("isapi-snapshot-{ip}"))
        .spawn(move || {
            run(
                origin, username, password, channel, ip, received, tx, events, privacy, shutdown,
            );
        })
        .ok()?;
    Some((sent, handle))
}

#[expect(
    clippy::too_many_arguments,
    reason = "worker ownership transfers cleanly into the dedicated snapshot thread"
)]
fn run(
    origin: String,
    username: String,
    password: String,
    channel: u32,
    ip: IpAddr,
    received: Receiver<SnapshotJob>,
    tx: SyncSender<KeepPeekEvent>,
    events: Option<Registry>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
) {
    let cancel = shutdown.clone();
    let Ok(mut client) = Client::builder(&origin, Credentials::new(username, password))
        .cancelled(move || cancel.is_cancelled())
        .build()
    else {
        return;
    };
    while !shutdown.is_cancelled() {
        let job = match received.recv_timeout(Duration::from_millis(100)) {
            Ok(job) => job,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if shutdown.is_cancelled() {
            return;
        }
        process_job(
            &mut client,
            channel,
            ip,
            job,
            &tx,
            events.as_ref(),
            privacy.as_ref(),
            &shutdown,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps single-job fetch and delivery isolated from worker loop"
)]
fn process_job(
    client: &mut Client,
    channel: u32,
    ip: IpAddr,
    job: SnapshotJob,
    tx: &SyncSender<KeepPeekEvent>,
    events: Option<&Registry>,
    privacy: Option<&Arc<PrivacyRegistry>>,
    shutdown: &Shutdown,
) {
    let permit = privacy.and_then(|reg| reg.media_permit(job.camera_id.as_str().into()));
    if privacy.is_some() && permit.is_none() {
        return;
    }
    let Some(jpeg) = fetch_valid_jpeg(client, channel) else {
        record_snapshot(events, ip, false);
        return;
    };
    if shutdown.is_cancelled() {
        return;
    }
    let delivered = match permit {
        Some(permit) => permit
            .deliver(|| {
                tx.try_send(KeepPeekEvent::TimelineEventThumbnail {
                    camera_id: job.camera_id,
                    event_id: job.event_id,
                    jpeg,
                })
            })
            .is_some_and(|res| res.is_ok()),
        None => tx
            .try_send(KeepPeekEvent::TimelineEventThumbnail {
                camera_id: job.camera_id,
                event_id: job.event_id,
                jpeg,
            })
            .is_ok(),
    };
    record_snapshot(events, ip, delivered);
}

fn fetch_valid_jpeg(client: &mut Client, channel: u32) -> Option<Vec<u8>> {
    let sub = channel.saturating_mul(100).saturating_add(2);
    let main = channel.saturating_mul(100).saturating_add(1);
    for stream in [sub, main] {
        if let Ok(jpeg) = client.snapshot_until(stream, Instant::now() + SNAPSHOT_TIMEOUT)
            && crate::storage::events::jpeg_dimensions(&jpeg).is_ok()
        {
            return Some(jpeg);
        }
    }
    None
}

fn record_snapshot(events: Option<&Registry>, ip: IpAddr, ok: bool) {
    let Some(events) = events else {
        return;
    };
    events.update_vendor(ip, "isapi-alertstream", |evidence| {
        if ok {
            evidence.snapshots = evidence.snapshots.saturating_add(1);
        } else {
            evidence.snapshot_failures = evidence.snapshot_failures.saturating_add(1);
        }
    });
}
