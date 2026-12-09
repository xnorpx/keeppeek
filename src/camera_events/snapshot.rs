use std::net::IpAddr;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onvif::{
    event::{Client, Endpoint},
    soap::client::Credentials,
};

use super::registry::{Input, Registry, Slot};
use crate::{
    cameras::{Camera, CameraTransport},
    privacy::PrivacyRegistry,
    rtsp::RtspTransport,
    shutdown::Shutdown,
};

const RTSP_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) struct Job {
    pub camera_id: String,
    pub event_id: String,
}

struct SnapshotCredentials {
    rtsp_transport: RtspTransport,
    rtsp_username: String,
    rtsp_password: String,
}

pub(super) fn spawn(
    camera: &Camera,
    slot: Arc<Slot>,
    registry: Registry,
    privacy: Arc<PrivacyRegistry>,
    shutdown: Shutdown,
) -> anyhow::Result<Option<(SyncSender<Job>, JoinHandle<()>)>> {
    if !camera.config.events.snapshots {
        return Ok(None);
    }
    let ip = camera.config.ip;
    let address = std::net::SocketAddr::new(
        ip,
        camera.config.http_port.or(camera.ports.http).unwrap_or(80),
    );
    let origin = Endpoint::new(format!("http://{address}/"))?;
    let (rtsp_username, rtsp_password) = resolve_snapshot_credentials(camera);
    let client = Client::new(
        origin,
        Credentials {
            username: rtsp_username.clone(),
            password: rtsp_password.clone(),
        },
    )?;
    let creds = SnapshotCredentials {
        rtsp_transport: match camera.config.transport {
            CameraTransport::Tcp => RtspTransport::Tcp,
            CameraTransport::Udp => RtspTransport::Udp,
        },
        rtsp_username,
        rtsp_password,
    };
    let (sent, received) = mpsc::sync_channel(4);
    let handle = std::thread::Builder::new()
        .name(format!("event-snapshot-{ip}"))
        .spawn(move || {
            run(
                client, ip, creds, registry, privacy, received, slot, shutdown,
            );
        })?;
    Ok(Some((sent, handle)))
}

fn resolve_snapshot_credentials(camera: &Camera) -> (String, String) {
    if camera.config.tapo.is_some()
        && let Ok(account) = crate::cameras::tapo::camera_account_credentials(&camera.config)
    {
        return (account.username().to_owned(), account.password().to_owned());
    }
    (
        camera.config.username.clone(),
        camera.config.password.clone(),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Snapshot worker thread takes independent runtime handles directly"
)]
fn run(
    mut client: Client,
    ip: IpAddr,
    creds: SnapshotCredentials,
    registry: Registry,
    privacy: Arc<PrivacyRegistry>,
    received: Receiver<Job>,
    slot: Arc<Slot>,
    shutdown: Shutdown,
) {
    let span = tracing::debug_span!("event_snapshot", camera_ip = %ip);
    let _guard = span.enter();
    while !shutdown.is_cancelled() {
        let job = match received.recv_timeout(Duration::from_millis(100)) {
            Ok(job) => job,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if shutdown.is_cancelled() {
            return;
        }
        let Some(permit) = privacy.media_permit(job.camera_id.as_str().into()) else {
            tracing::debug!(camera_id = %job.camera_id, event_id = %job.event_id, "skipping event snapshot under privacy mode");
            continue;
        };
        let Some(jpeg) = fetch_event_jpeg(&mut client, ip, &creds, &registry, &job, &shutdown)
        else {
            slot.update(|evidence| evidence.snapshot_failures += 1);
            continue;
        };
        if shutdown.is_cancelled() {
            return;
        }
        // Recheck the privacy epoch after the fetch so an in-flight snapshot cannot cross a transition.
        let Some(sent) = permit.deliver(|| {
            slot.try_send(Input::Snapshot {
                camera_id: job.camera_id,
                event_id: job.event_id,
                jpeg,
            })
        }) else {
            continue;
        };
        if sent.is_ok() {
            slot.update(|evidence| evidence.snapshots += 1);
        } else {
            slot.update(|evidence| evidence.snapshot_failures += 1);
        }
    }
}

fn fetch_event_jpeg(
    client: &mut Client,
    ip: IpAddr,
    creds: &SnapshotCredentials,
    registry: &Registry,
    job: &Job,
    shutdown: &Shutdown,
) -> Option<Vec<u8>> {
    if let Some(endpoint) = registry.snapshot_endpoint(ip) {
        tracing::trace!(camera_id = %job.camera_id, event_id = %job.event_id, "fetching ONVIF event snapshot");
        match client.snapshot(&endpoint, Duration::from_secs(2)) {
            Ok(jpeg) if crate::storage::events::jpeg_dimensions(&jpeg).is_ok() => {
                return Some(jpeg);
            }
            Ok(_) => {
                tracing::debug!(camera_id = %job.camera_id, event_id = %job.event_id, "ONVIF event snapshot had invalid JPEG");
            }
            Err(error) => {
                tracing::debug!(camera_id = %job.camera_id, event_id = %job.event_id, %error, "ONVIF event snapshot fetch failed");
            }
        }
    }
    if let Some(rtsp_url) = registry.rtsp_jpeg_endpoint(ip) {
        tracing::trace!(camera_id = %job.camera_id, event_id = %job.event_id, "fetching RTSP MJPEG event snapshot");
        match crate::rtsp::capture_rtsp_jpeg_frame(
            &rtsp_url,
            &creds.rtsp_username,
            &creds.rtsp_password,
            creds.rtsp_transport,
            Instant::now() + RTSP_SNAPSHOT_TIMEOUT,
            shutdown,
        ) {
            Ok(jpeg) => return Some(jpeg),
            Err(error) => {
                tracing::debug!(camera_id = %job.camera_id, event_id = %job.event_id, %error, "RTSP MJPEG event snapshot failed");
            }
        }
    } else if registry.snapshot_endpoint(ip).is_none() {
        tracing::debug!(camera_id = %job.camera_id, event_id = %job.event_id, "no snapshot endpoint registered");
    }
    None
}

#[cfg(test)]
mod tests;
