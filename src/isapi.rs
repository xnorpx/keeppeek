use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{
    Arc,
    mpsc::{SyncSender, TrySendError},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::camera_events::Registry;
use crate::cameras::{Camera, CameraConfig};
use crate::keeppeek::KeepPeekEvent;
use crate::privacy::PrivacyRegistry;
use crate::shutdown::Shutdown;
use crate::storage::StorageHandle;
use ::isapi::blocking::Client;
use ::isapi::{Assembler, Bundle, Credentials, PartKind};

pub mod callbacks;
mod lifecycle;
mod snapshot;
use lifecycle::Tracker;
use snapshot::SnapshotJob;

const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
const REPORT_INTERVAL: Duration = Duration::from_secs(30);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);
const DELIVERY_TIMEOUT: Duration = Duration::from_millis(500);
const PENDING_TRANSITIONS_MAX: usize = 128;

#[derive(Debug, Clone)]
pub struct Route {
    pub origin: String,
    pub channel: u32,
}

impl Route {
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
        Self::select(&camera.config, camera.ports.http, manufacturer, urls)
    }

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
        urls: [Option<&str>; 2],
    ) -> Option<Self> {
        if config.backend == crate::cameras::CameraBackend::ReoProto || config.username.is_empty() {
            return None;
        }
        let manufacturer = manufacturer.to_ascii_lowercase();
        let known_brand = ["hikvision", "annke", "hiwatch"]
            .iter()
            .any(|brand| manufacturer.contains(brand))
            || manufacturer
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .any(|token| token == "lts");
        let channels = urls
            .into_iter()
            .flatten()
            .filter_map(stream_channel)
            .collect::<Vec<_>>();
        if !known_brand && channels.is_empty() {
            return None;
        }
        let channel = channels.first().copied().unwrap_or(1);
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

fn stream_channel(uri: &str) -> Option<u32> {
    if uri.len() > 4096 {
        return None;
    }
    let url = url::Url::parse(uri).ok()?;
    let path = url.path().trim_matches('/').to_ascii_lowercase();
    let suffix = path
        .strip_prefix("streaming/channels/")
        .or_else(|| path.strip_prefix("isapi/streaming/channels/"))?;
    let stream: u32 = suffix.parse().ok()?;
    ((stream / 100 > 0) && matches!(stream % 100, 1 | 2)).then_some(stream / 100)
}

/// Selects the openable two-way audio speaker channel associated with `video_channel`.
/// Selects the openable two-way audio channel associated with `video_channel`.
///
/// Prefers an explicit `<associateVideoInputs>` mapping when present. Falls back to
/// `audio.id() == video_channel` only when the camera omits explicit video input associations.
pub fn select_talkback_audio_channel(
    channels: &[::isapi::management::AudioChannel],
    video_channel: u32,
) -> Option<&::isapi::management::AudioChannel> {
    channels
        .iter()
        .find(|audio| audio.speaker_openable() && audio.video_inputs().contains(&video_channel))
        .or_else(|| {
            channels.iter().find(|audio| {
                audio.speaker_openable()
                    && audio.video_inputs().is_empty()
                    && audio.id() == video_channel
            })
        })
}

/// Prefers an explicit `<associateVideoInputs>` mapping when present. Falls back to
/// `audio.id() == video_channel` only when the camera omits explicit video input associations.
pub fn select_talkback_channel(
    channels: &[::isapi::management::AudioChannel],
    video_channel: u32,
) -> Option<u32> {
    select_talkback_audio_channel(channels, video_channel)
        .map(::isapi::management::AudioChannel::id)
}

pub fn spawn_with_context(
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
            .name(format!("isapi-{}", camera.config.ip))
            .spawn(move || {
                if worker.run() {
                    fallback();
                }
            })?,
    ))
}

#[derive(Default)]
struct Counts {
    connections: u64,
    notifications: u64,
    heartbeats: u64,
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
            Self::Saturated => "ISAPI event delivery queue is saturated; transitions retained",
            Self::Closed => "ISAPI event receiver disconnected",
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
            .map(str::to_owned)
            .unwrap_or_else(|| self.camera.ip.to_string());
        let span = tracing::info_span!(
            "isapi_events",
            camera_id = %camera_id,
            camera_ip = %self.camera.ip,
            channel = self.route.channel,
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
                tracing::warn!(camera_ip = %self.camera.ip, %error, "ISAPI observation cleanup failed");
            }
            if self.shutdown.is_cancelled() {
                break;
            }
            let (stop, is_unsupported, metrics_state) =
                self.record_worker_failure(result.err(), before, &mut backoff);
            if stop {
                return (is_unsupported, Some(metrics_state));
            }
            if self.shutdown.wait_timeout(backoff) {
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
            tracing::warn!(camera_ip = %self.camera.ip, "ISAPI snapshot worker panicked");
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
                "ISAPI worker stopped before retained transitions could be delivered"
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
                "ISAPI event stream closed; reconnect scheduled"
            );
            return (false, false, "reconnecting");
        };
        self.counts.failures = self.counts.failures.saturating_add(1);
        let isapi_err = error.downcast_ref::<::isapi::Error>();
        let not_activated = isapi_err.is_some_and(::isapi::Error::is_not_activated);
        let auth_failed = !not_activated
            && isapi_err.is_some_and(|error| {
                error.is_authentication() || matches!(error.http_status(), Some(401 | 403))
            });
        let unsupported = !not_activated
            && isapi_err.is_some_and(|error| matches!(error.http_status(), Some(404 | 405 | 501)));
        let permanent = error
            .downcast_ref::<DeliveryError>()
            .is_some_and(|error| matches!(error, DeliveryError::Closed))
            || isapi_err.is_some_and(::isapi::Error::is_invalid_input)
            || not_activated
            || auth_failed
            || unsupported;
        let metrics_state = if not_activated {
            "not-activated"
        } else if auth_failed {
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
        if not_activated {
            tracing::warn!(
                camera_ip = %self.camera.ip,
                "ISAPI camera is not activated; activate the device before enabling ISAPI events"
            );
        } else {
            tracing::warn!(
                camera_ip = %self.camera.ip,
                %error,
                permanent,
                http_status = ?isapi_err.and_then(::isapi::Error::http_status),
                device_status = ?isapi_err.and_then(::isapi::Error::device_status),
                is_auth = isapi_err.is_some_and(::isapi::Error::is_authentication),
                retry_seconds = backoff.as_secs(),
                "ISAPI event subscription failed"
            );
        }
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
        .build()?;
        tracing::debug!(
            camera_ip = %self.camera.ip,
            channel = self.route.channel,
            "subscribing to ISAPI AlertStream"
        );
        let mut stream = client.subscribe()?;
        self.counts.connections = self.counts.connections.saturating_add(1);
        tracing::info!(
            camera_ip = %self.camera.ip,
            channel = self.route.channel,
            "ISAPI AlertStream connected"
        );
        self.report("connected");
        let mut reported = Instant::now();
        let mut notification_deadline = Instant::now() + HEARTBEAT_TIMEOUT;
        let origin = Instant::now();
        let wall_time = unix_time_ms();
        let mut assembler = Assembler::new();
        let result = self.observe_parts(
            &mut stream,
            &mut assembler,
            origin,
            wall_time,
            &mut reported,
            &mut notification_deadline,
        );
        for bundle in assembler.finish() {
            self.deliver_bundle(&bundle, origin, wall_time)?;
        }
        result
    }

    fn observe_parts(
        &mut self,
        stream: &mut ::isapi::blocking::AlertStream,
        assembler: &mut Assembler,
        origin: Instant,
        wall_time: i64,
        reported: &mut Instant,
        notification_deadline: &mut Instant,
    ) -> anyhow::Result<()> {
        while !self.shutdown.is_cancelled() {
            let deadline = assembler
                .next_deadline()
                .map_or(*notification_deadline, |deadline| {
                    (origin + deadline).min(*notification_deadline)
                });
            let Some(part) = stream.next_part_until(deadline)? else {
                return Ok(());
            };
            let received = Instant::now();
            let expired = self.tracker.expire(received);
            self.publish(expired)?;
            if let Some(event) = part.event()? {
                *notification_deadline = received + HEARTBEAT_TIMEOUT;
                self.counts.notifications = self.counts.notifications.saturating_add(1);
                if event.is_heartbeat() {
                    self.counts.heartbeats = self.counts.heartbeats.saturating_add(1);
                }
                self.sync_events_state("receiving");
                if tracing::enabled!(tracing::Level::TRACE) {
                    tracing::trace!(
                        kind = ?part.kind(),
                        heartbeat = event.is_heartbeat(),
                        "ISAPI AlertStream event part"
                    );
                }
            } else if part.kind() == PartKind::Jpeg {
                self.counts.images = self.counts.images.saturating_add(1);
                if tracing::enabled!(tracing::Level::TRACE) {
                    tracing::trace!(kind = ?part.kind(), "ISAPI AlertStream image part");
                }
            } else {
                self.counts.ignored = self.counts.ignored.saturating_add(1);
                if tracing::enabled!(tracing::Level::TRACE) {
                    tracing::trace!(kind = ?part.kind(), "ISAPI AlertStream ignored part");
                }
            }
            for bundle in assembler.push(part, received.saturating_duration_since(origin))? {
                self.deliver_bundle(&bundle, origin, wall_time)?;
            }
            if received.saturating_duration_since(*reported) >= REPORT_INTERVAL {
                self.report("receiving");
                *reported = received;
            }
        }
        Ok(())
    }

    fn deliver_bundle(
        &mut self,
        bundle: &Bundle,
        origin: Instant,
        wall_time: i64,
    ) -> anyhow::Result<()> {
        let received = origin + bundle.received();
        let time_ms = wall_time.saturating_add(i64::try_from(bundle.received().as_millis())?);
        let outcome = self.tracker.apply_bundle(bundle, received, time_ms)?;
        if outcome.activity {
            if let Some(storage) = &self.storage {
                storage.note_camera_event(&self.camera.ip.to_string());
            }
        } else if outcome.changes.is_empty() && !bundle.event().is_heartbeat() {
            self.counts.ignored = self.counts.ignored.saturating_add(1);
        }
        if let Some(events) = &self.events {
            for (kind, active) in &outcome.live_hints {
                events.record_live_hint(self.camera.ip, kind, *active, received);
            }
            for change in &outcome.changes {
                if let KeepPeekEvent::TimelineEventStarted { event }
                | KeepPeekEvent::TimelineEventImages { event, .. } = change
                {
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
            self.pending
                .iter()
                .chain(&changes)
                .map(lifecycle::queued_bytes)
                .sum::<usize>()
                <= 16 * 1024 * 1024,
            "ISAPI pending image bytes exceed capacity"
        );
        anyhow::ensure!(
            changes.len() <= PENDING_TRANSITIONS_MAX.saturating_sub(self.pending.len()),
            "ISAPI pending transition limit exceeded"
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
        tracing::debug!(name: "camera.isapi.status", camera_ip = %self.camera.ip,
			channel = self.route.channel, state = log_state,
			connections = self.counts.connections, notifications = self.counts.notifications,
			heartbeats = self.counts.heartbeats, ignored = self.counts.ignored,
			image_parts = self.counts.images, failures = self.counts.failures,
            transitions = self.counts.transitions, delivery_stalls = self.counts.delivery_stalls,
            pending = self.pending.len(), dropped = self.counts.dropped,
			"ISAPI camera event status");
    }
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
