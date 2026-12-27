//! Dahua HTTP CGI event subscription, route resolution, and snapshot dispatch.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{
    Arc,
    mpsc::{SyncSender, TrySendError},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ::dahua::blocking::{Client, EventStream};
use ::dahua::events::{Event, PartKind};
use ::dahua::{Channel, Credentials, parse_rtsp_channel};

use crate::camera_events::Registry;
use crate::cameras::dahua::is_dahua_identity;
use crate::cameras::{Camera, CameraBackend, CameraConfig};
use crate::keeppeek::KeepPeekEvent;
use crate::privacy::PrivacyRegistry;
use crate::shutdown::Shutdown;
use crate::storage::StorageHandle;

pub mod lifecycle;
mod snapshot;
use lifecycle::Tracker;
use snapshot::SnapshotJob;

const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
const REPORT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);
const DELIVERY_TIMEOUT: Duration = Duration::from_millis(500);
const PENDING_TRANSITIONS_MAX: usize = 128;

/// Resolved Dahua HTTP CGI origin and 1-based channel for one camera stream.
#[derive(Debug, Clone)]
pub struct Route {
    /// Credential-free HTTP origin URL (for example `http://192.0.2.10:80`).
    pub origin: String,
    /// One-based Dahua camera or NVR channel.
    pub channel: Channel,
}

impl Route {
    /// Resolves a Dahua HTTP CGI route from an enriched runtime [`Camera`].
    pub fn for_camera(camera: &Camera) -> Option<Self> {
        if camera.is_reolink || camera.config.username.is_empty() {
            return None;
        }
        let manufacturer = camera
            .config
            .manufacturer_override()
            .or(camera.device.manufacturer.as_deref())
            .or(camera.reported_manufacturer.as_deref())
            .unwrap_or_default();
        let model = camera.device.model.as_deref().unwrap_or_default();
        let urls = [
            camera.config.main_rtsp_url.as_deref().or_else(|| {
                camera
                    .profiles
                    .first()
                    .and_then(|profile| profile.stream_uri.as_deref())
            }),
            camera.config.sub_rtsp_url.as_deref().or_else(|| {
                camera
                    .profiles
                    .get(1)
                    .and_then(|profile| profile.stream_uri.as_deref())
            }),
        ];
        Self::select(&camera.config, camera.ports.http, manufacturer, model, urls)
    }

    /// Resolves a Dahua HTTP CGI route from configuration and control metadata.
    pub fn for_control(
        config: &CameraConfig,
        http_port: Option<u16>,
        manufacturer: Option<&str>,
    ) -> Option<Self> {
        Self::select(
            config,
            http_port,
            config
                .manufacturer_override()
                .or(manufacturer)
                .unwrap_or_default(),
            "",
            [
                config.main_rtsp_url.as_deref(),
                config.sub_rtsp_url.as_deref(),
            ],
        )
    }

    pub(crate) fn for_control_with_model(
        config: &CameraConfig,
        http_port: Option<u16>,
        manufacturer: Option<&str>,
        model: Option<&str>,
    ) -> Option<Self> {
        Self::select(
            config,
            http_port,
            config
                .manufacturer_override()
                .or(manufacturer)
                .unwrap_or_default(),
            model.unwrap_or_default(),
            [
                config.main_rtsp_url.as_deref(),
                config.sub_rtsp_url.as_deref(),
            ],
        )
    }

    fn select(
        config: &CameraConfig,
        http_port: Option<u16>,
        manufacturer: &str,
        model: &str,
        urls: [Option<&str>; 2],
    ) -> Option<Self> {
        if config.backend == CameraBackend::ReoProto || config.username.is_empty() {
            return None;
        }
        if is_excluded_brand(manufacturer) {
            return None;
        }
        let known_brand = is_dahua_identity(manufacturer) || is_dahua_identity(model);
        let channels = urls
            .into_iter()
            .flatten()
            .filter_map(parse_rtsp_channel)
            .collect::<Vec<_>>();
        if !known_brand && channels.is_empty() {
            return None;
        }
        let channel = channels
            .first()
            .copied()
            .unwrap_or_else(|| Channel::new(1).expect("channel 1 is nonzero"));
        if channels.iter().any(|candidate| *candidate != channel) {
            return None;
        }
        let port = config.http_port.or(http_port).unwrap_or(80);
        Some(Self {
            origin: format!("http://{}", SocketAddr::new(config.ip, port)),
            channel,
        })
    }
}

/// Restricts Dahua talkback negotiation to KeepPeek's 8 kHz runtime PCM pipeline.
pub(crate) fn select_talkback_8k(
    output_caps: &::dahua::record::AudioOutputCaps,
    encode_config: Option<&::dahua::record::EncodeConfig>,
    channel: Channel,
) -> Option<::dahua::audio::TalkbackSelection> {
    ::dahua::audio::negotiate_talkback(output_caps, encode_config, channel)
        .ok()
        .filter(|selection| selection.sample_rate_hz == 8_000)
}

fn is_excluded_brand(manufacturer: &str) -> bool {
    let lower = manufacturer.to_ascii_lowercase();
    ["reolink", "hikvision", "annke", "hiwatch"]
        .iter()
        .any(|brand| lower.contains(brand))
        || lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|token| token == "lts")
}

/// Spawns the cancellable Dahua `eventManager.cgi` subscription and snapshot worker.
///
/// Returns `Ok(None)` when the camera does not route to Dahua HTTP CGI.
pub(crate) fn spawn_with_context(
    camera: &Camera,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
    fallback: impl FnOnce() + Send + 'static,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    let Some(route) = Route::for_camera(camera) else {
        return Ok(None);
    };
    let worker = Worker {
        camera: camera.config.clone(),
        tracker: Tracker::new(
            camera.config.ip,
            route.channel,
            camera.config.record_generic_motion_events,
        ),
        route,
        tx,
        storage,
        events,
        privacy,
        snapshots: None,
        shutdown,
        counts: Counts::default(),
        pending: VecDeque::new(),
    };
    Ok(Some(
        std::thread::Builder::new()
            .name(format!("dahua-{}", camera.config.ip))
            .spawn(move || {
                if worker.run() {
                    fallback();
                }
            })?,
    ))
}

/// Spawns the Dahua event and snapshot worker without storage or registry handles.
pub fn spawn(
    camera: &Camera,
    tx: SyncSender<KeepPeekEvent>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
    fallback: impl FnOnce() + Send + 'static,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    spawn_with_context(camera, tx, None, None, privacy, shutdown, fallback)
}

#[derive(Default)]
struct Counts {
    connections: u64,
    notifications: u64,
    ignored: u64,
    images: u64,
    failures: u64,
    transitions: u64,
    delivery_stalls: u64,
    dropped: u64,
}

struct Worker {
    camera: CameraConfig,
    route: Route,
    tracker: Tracker,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    privacy: Option<Arc<PrivacyRegistry>>,
    snapshots: Option<SyncSender<SnapshotJob>>,
    shutdown: Shutdown,
    counts: Counts,
    pending: VecDeque<KeepPeekEvent>,
}

#[derive(Debug)]
enum DeliveryError {
    Saturated,
    Closed,
}

impl std::fmt::Display for DeliveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Saturated => "Dahua event delivery queue is saturated; transitions retained",
            Self::Closed => "Dahua event receiver disconnected",
        })
    }
}

impl std::error::Error for DeliveryError {}

impl Worker {
    fn run(mut self) -> bool {
        let camera_id = self
            .camera
            .name
            .as_deref()
            .map_or_else(|| self.camera.ip.to_string(), str::to_owned);
        let span = tracing::info_span!(
            "dahua_events",
            camera_id = %camera_id,
            camera_ip = %self.camera.ip,
            channel = self.route.channel.one_based(),
        );
        let _guard = span.enter();
        let (snap_tx, snap_handle) = snapshot::spawn(
            &self.camera,
            self.route.origin.clone(),
            self.route.channel,
            self.tx.clone(),
            self.events.clone(),
            self.privacy.clone(),
            self.shutdown.clone(),
        )
        .unzip();
        self.snapshots = snap_tx;
        self.report("starting");
        let (unsupported, terminal_state) = self.run_loop();
        self.finish_snapshots(snap_handle);
        self.finalize_worker(unsupported, terminal_state)
    }

    fn run_loop(&mut self) -> (bool, Option<&'static str>) {
        let mut backoff = RECONNECT_MIN;
        while !self.shutdown.is_cancelled() {
            let before = self.counts.notifications;
            let result = self.observe();
            let changes = self.tracker.disconnect();
            if let Err(error) = self.publish(changes) {
                tracing::warn!(camera_ip = %self.camera.ip, %error, "Dahua observation cleanup failed");
            }
            if self.shutdown.is_cancelled() {
                break;
            }
            let (stop, is_unsupported, metrics_state) =
                self.record_worker_failure(result.err(), before, &mut backoff);
            if stop {
                return (is_unsupported, Some(metrics_state));
            }
            let delay = jittered_backoff(backoff);
            if self.shutdown.wait_timeout(delay) {
                break;
            }
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
        (false, None)
    }

    fn finish_snapshots(&mut self, snap_handle: Option<JoinHandle<()>>) {
        self.snapshots = None;
        if let Some(handle) = snap_handle
            && handle.join().is_err()
        {
            tracing::warn!(camera_ip = %self.camera.ip, "Dahua snapshot worker panicked");
        }
    }

    fn finalize_worker(&mut self, unsupported: bool, terminal_state: Option<&'static str>) -> bool {
        if !self.pending.is_empty() {
            self.counts.dropped = self
                .counts
                .dropped
                .saturating_add(self.pending.len() as u64);
            tracing::warn!(
                camera_ip = %self.camera.ip,
                pending = self.pending.len(),
                "Dahua worker stopped before retained transitions could be delivered"
            );
        }
        let fallback_onvif = self.camera.events.mode == crate::cameras::events::EventMode::Auto
            && unsupported
            && self.pending.is_empty()
            && !self.shutdown.is_cancelled();
        if fallback_onvif {
            if let Some(events) = &self.events {
                events.clear_vendor(self.camera.ip);
            }
        } else {
            self.report_with_state("stopped", terminal_state.unwrap_or("stopped"));
        }
        fallback_onvif
    }

    fn record_worker_failure(
        &mut self,
        result_err: Option<anyhow::Error>,
        before: u64,
        backoff: &mut Duration,
    ) -> (bool, bool, &'static str) {
        let Some(error) = result_err else {
            if self.counts.notifications > before {
                *backoff = RECONNECT_MIN;
            }
            self.report_with_state("disconnected", "reconnecting");
            tracing::debug!(
                camera_ip = %self.camera.ip,
                retry_seconds = backoff.as_secs(),
                "Dahua event stream closed; reconnect scheduled"
            );
            return (false, false, "reconnecting");
        };
        self.counts.failures = self.counts.failures.saturating_add(1);
        let dahua_err = error.downcast_ref::<::dahua::Error>();
        let auth_failed = dahua_err.is_some_and(|err| {
            err.is_authentication() || matches!(err.http_status(), Some(401 | 403))
        });
        let unsupported = dahua_err.is_some_and(|err| {
            err.is_unsupported()
                || err.is_not_found()
                || matches!(err.http_status(), Some(404 | 405 | 501))
        });
        let permanent = error
            .downcast_ref::<DeliveryError>()
            .is_some_and(|err| matches!(err, DeliveryError::Closed))
            || dahua_err.is_some_and(::dahua::Error::is_invalid_input)
            || auth_failed
            || unsupported;
        let metrics_state = if auth_failed {
            "authentication-failed"
        } else if unsupported {
            "unsupported"
        } else if permanent {
            "stopped"
        } else {
            "reconnecting"
        };
        if !permanent && self.counts.notifications > before {
            *backoff = RECONNECT_MIN;
        }
        self.report_with_state("disconnected", metrics_state);
        tracing::warn!(
            camera_ip = %self.camera.ip,
            %error,
            permanent,
            http_status = ?dahua_err.and_then(::dahua::Error::http_status),
            is_auth = dahua_err.is_some_and(::dahua::Error::is_authentication),
            retry_seconds = backoff.as_secs(),
            "Dahua event subscription failed"
        );
        (permanent, unsupported, metrics_state)
    }

    fn observe(&mut self) -> anyhow::Result<()> {
        self.publish(Vec::new())?;
        let shutdown = self.shutdown.clone();
        let mut client = Client::builder(
            &self.route.origin,
            Credentials::new(self.camera.username.clone(), self.camera.password.clone()),
        )
        .cancelled(move || shutdown.is_cancelled())
        .idle_timeout(HEARTBEAT_TIMEOUT)
        .build()?;
        tracing::debug!(
            camera_ip = %self.camera.ip,
            channel = self.route.channel.one_based(),
            "subscribing to Dahua eventManager"
        );
        let mut stream = client.event_stream()?;
        self.counts.connections = self.counts.connections.saturating_add(1);
        tracing::info!(
            camera_ip = %self.camera.ip,
            channel = self.route.channel.one_based(),
            "Dahua eventManager connected"
        );
        self.report("connected");
        let mut reported = Instant::now();
        let mut notification_deadline = Instant::now() + HEARTBEAT_TIMEOUT;
        let origin = Instant::now();
        let wall_time = unix_time_ms();
        self.observe_parts(
            &mut stream,
            origin,
            wall_time,
            &mut reported,
            &mut notification_deadline,
        )
    }

    fn observe_parts(
        &mut self,
        stream: &mut EventStream,
        origin: Instant,
        wall_time: i64,
        reported: &mut Instant,
        notification_deadline: &mut Instant,
    ) -> anyhow::Result<()> {
        while !self.shutdown.is_cancelled() {
            let Some(part) = stream.next_part_until(*notification_deadline)? else {
                return Ok(());
            };
            let received = Instant::now();
            let expired = self.tracker.expire(received);
            self.publish(expired)?;
            *notification_deadline = received + HEARTBEAT_TIMEOUT;
            match part.kind() {
                PartKind::Text => {
                    for event in part.events()? {
                        self.counts.notifications = self.counts.notifications.saturating_add(1);
                        let elapsed_ms =
                            i64::try_from(received.saturating_duration_since(origin).as_millis())?;
                        let time_ms = wall_time.saturating_add(elapsed_ms);
                        self.deliver_event(&event, received, time_ms)?;
                    }
                    self.sync_events_state("receiving");
                }
                PartKind::Jpeg => {
                    self.counts.images = self.counts.images.saturating_add(1);
                }
                _ => {
                    self.counts.ignored = self.counts.ignored.saturating_add(1);
                }
            }
            if received.saturating_duration_since(*reported) >= REPORT_INTERVAL {
                self.report("receiving");
                *reported = received;
            }
        }
        Ok(())
    }

    fn deliver_event(
        &mut self,
        event: &Event,
        received: Instant,
        time_ms: i64,
    ) -> anyhow::Result<()> {
        let outcome = self.tracker.apply(event, received, time_ms)?;
        if outcome.activity {
            if let Some(storage) = &self.storage {
                storage.note_camera_event(&self.camera.ip.to_string());
            }
        } else if outcome.changes.is_empty() {
            self.counts.ignored = self.counts.ignored.saturating_add(1);
        }
        if let Some(events) = &self.events {
            if let Some((kind, active)) = outcome.live_hint {
                events.record_live_hint(self.camera.ip, kind, active, received);
            }
            for change in &outcome.changes {
                if let KeepPeekEvent::TimelineEventStarted { event } = change {
                    events.record_kind(self.camera.ip, &event.kind);
                }
            }
        }
        let result = self.publish(outcome.changes);
        self.sync_events_state("receiving");
        result
    }

    fn publish(&mut self, changes: Vec<KeepPeekEvent>) -> anyhow::Result<()> {
        anyhow::ensure!(
            changes.len() <= PENDING_TRANSITIONS_MAX.saturating_sub(self.pending.len()),
            "Dahua pending transition limit exceeded"
        );
        self.pending.extend(changes);
        let deadline = Instant::now() + DELIVERY_TIMEOUT;
        while let Some(event) = self.pending.pop_front() {
            let snapshot_job = snapshot_candidate(&event);
            match self.tx.try_send(event) {
                Ok(()) => {
                    self.counts.transitions = self.counts.transitions.saturating_add(1);
                    if let (Some(job), Some(snap_tx)) = (snapshot_job, &self.snapshots)
                        && snap_tx.try_send(job).is_err()
                        && let Some(events) = &self.events
                    {
                        events.update_vendor(self.camera.ip, "vendor", |evidence| {
                            evidence.snapshot_failures =
                                evidence.snapshot_failures.saturating_add(1);
                        });
                    }
                }
                Err(TrySendError::Full(returned)) => {
                    self.pending.push_front(returned);
                    if Instant::now() >= deadline {
                        self.counts.delivery_stalls = self.counts.delivery_stalls.saturating_add(1);
                        return Err(DeliveryError::Saturated.into());
                    }
                    std::thread::park_timeout(Duration::from_millis(5));
                }
                Err(TrySendError::Disconnected(returned)) => {
                    self.pending.push_front(returned);
                    return Err(DeliveryError::Closed.into());
                }
            }
        }
        Ok(())
    }

    fn sync_events_state(&self, state: &'static str) {
        let Some(events) = &self.events else {
            return;
        };
        let metrics_state = match state {
            "starting" => "starting",
            "connected" | "receiving" => "subscribed",
            "disconnected" => "reconnecting",
            other => other,
        };
        events.update_vendor(self.camera.ip, "vendor", |evidence| {
            evidence.state = metrics_state;
            evidence.notifications = self.counts.notifications;
            evidence.reconnects = self.counts.connections.saturating_sub(1);
            evidence.delivery_stalls = self.counts.delivery_stalls;
            evidence.dropped = self.counts.dropped;
            evidence.active = self.tracker.active_count();
        });
    }

    fn report(&self, state: &'static str) {
        self.report_with_state(state, state);
    }

    fn report_with_state(&self, log_state: &'static str, metrics_state: &'static str) {
        self.sync_events_state(metrics_state);
        tracing::debug!(
            name: "camera.dahua.status",
            camera_ip = %self.camera.ip,
            channel = self.route.channel.one_based(),
            state = log_state,
            connections = self.counts.connections,
            notifications = self.counts.notifications,
            ignored = self.counts.ignored,
            image_parts = self.counts.images,
            failures = self.counts.failures,
            transitions = self.counts.transitions,
            delivery_stalls = self.counts.delivery_stalls,
            pending = self.pending.len(),
            dropped = self.counts.dropped,
            "Dahua camera event status"
        );
    }
}

fn jittered_backoff(backoff: Duration) -> Duration {
    let base_ms = u64::try_from(backoff.as_millis())
        .unwrap_or(30_000)
        .clamp(1_000, 30_000);
    let min_ms = (base_ms * 3 / 4).max(1_000);
    let span_ms = base_ms.saturating_sub(min_ms).saturating_add(1);
    let jitter_ms = min_ms + (rand::random::<u64>() % span_ms);
    Duration::from_millis(jitter_ms)
}

fn snapshot_candidate(event: &KeepPeekEvent) -> Option<SnapshotJob> {
    let KeepPeekEvent::TimelineEventStarted { event } = event else {
        return None;
    };
    if event.thumbnail_filename.is_some() || !event.attachments.is_empty() {
        return None;
    }
    Some(SnapshotJob {
        camera_id: event.camera_id.clone(),
        event_id: event.id.clone(),
    })
}

fn unix_time_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
