//! Bounded Tapo `searchDetectionList` event reconciliation and PullPoint deduplication.
//!
//! ONVIF PullPoint stays the primary event stream for ONVIF-capable Tapo cameras. This
//! poller runs alongside PullPoint, reconciles missed detection intervals via
//! `searchDetectionList`, preserves unknown vendor fields, and backs off on `-40404`.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{
    Arc, Mutex,
    mpsc::{SyncSender, TrySendError},
};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use tapo::blocking::{ControlClient, RequestIdempotency};
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::events::{
    ClockCalibration, DetectionWatermark, EventKind, ReconciledEvent, build_search_detection_list,
    reconcile_detection_list,
};
use tapo::legacy::parse_i64_flexible;

use crate::camera_events::Registry;
use crate::cameras::events::EventMode;
use crate::cameras::tapo::TapoControlPool;
use crate::cameras::{Camera, CameraConfig};
use crate::keeppeek::KeepPeekEvent;
use crate::shutdown::Shutdown;
use crate::storage::StorageHandle;
use crate::storage::metadata::{EventSource, TimelineEvent, event_icon};

const DEFAULT_POLL_INTERVAL_SECS: u64 = 60;
const DETECTION_PAGE_SIZE: u32 = 100;
const MAX_PAGES_PER_POLL: u32 = 10;
const OVERLAP_SECS: i64 = 60;
const DEDUP_HISTORY_MAX: usize = 1024;
const PULLPOINT_DEDUP_TOLERANCE_MS: i64 = 10_000;
const RECONNECT_MIN_SECS: u64 = 1;
const RECONNECT_MAX_SECS: u64 = 300;
const SUSPENDED_BACKOFF_MAX_SECS: u64 = 3600;
const DELIVERY_WAIT_MS: u64 = 500;
const PAYLOAD_BYTES_MAX: usize = 16 * 1024;

const _: () = {
    assert!(DEFAULT_POLL_INTERVAL_SECS >= 1 && DEFAULT_POLL_INTERVAL_SECS <= 86_400);
    assert!(DETECTION_PAGE_SIZE > 0 && DETECTION_PAGE_SIZE <= 1000);
    assert!(MAX_PAGES_PER_POLL > 0 && DEDUP_HISTORY_MAX >= 64);
    assert!(RECONNECT_MIN_SECS <= RECONNECT_MAX_SECS);
};

/// Origin tag written into `TimelineEvent.payload["origin"]` for reconciled events.
pub const TAPO_RECONCILE_ORIGIN: &str = "tapo_reconcile";

#[derive(Clone, Debug)]
struct ObservedSpan {
    camera_id: String,
    kind: String,
    start_ms: i64,
    end_ms: Option<i64>,
    event_id: String,
}

/// Bounded index of primary camera events for deduplicating `searchDetectionList` polls.
#[derive(Debug, Default)]
pub struct PullPointDedupIndex {
    inner: Mutex<DedupInner>,
}

#[derive(Debug, Default)]
struct DedupInner {
    spans: VecDeque<ObservedSpan>,
    by_id: HashMap<String, usize>,
}

impl PullPointDedupIndex {
    /// Creates an empty bounded deduplication index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a primary camera event (`PullPoint`, RTSP metadata, or doorbell) start or update.
    pub fn record_primary_event(&self, event: &TimelineEvent) {
        if is_reconciled_event(event) {
            return;
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(idx) = guard.by_id.get(&event.id).copied() {
            if let Some(existing) = guard.spans.get_mut(idx) {
                existing.end_ms = event.end_time_ms.or(existing.end_ms);
            }
            return;
        }
        if guard.spans.len() >= DEDUP_HISTORY_MAX
            && let Some(evicted) = guard.spans.pop_front()
        {
            guard.by_id.remove(&evicted.event_id);
            for pos in guard.by_id.values_mut() {
                *pos = pos.saturating_sub(1);
            }
        }
        let idx = guard.spans.len();
        guard.by_id.insert(event.id.clone(), idx);
        guard.spans.push_back(ObservedSpan {
            camera_id: event.camera_id.clone(),
            kind: event.kind.clone(),
            start_ms: event.start_time_ms,
            end_ms: event.end_time_ms,
            event_id: event.id.clone(),
        });
    }

    /// Updates the closed end timestamp for an already recorded primary event.
    pub fn record_primary_ended(&self, event_id: &str, end_time_ms: i64) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(&idx) = guard.by_id.get(event_id) else {
            return;
        };
        if let Some(span) = guard.spans.get_mut(idx) {
            span.end_ms = Some(
                span.end_ms
                    .map_or(end_time_ms, |prev| prev.max(end_time_ms)),
            );
        }
    }

    /// Reports whether a reconciled Tapo detection matches an observed primary event.
    #[must_use]
    pub fn matches_primary(&self, camera_id: &str, kind: &str, start_ms: i64, end_ms: i64) -> bool {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window_start = start_ms.saturating_sub(PULLPOINT_DEDUP_TOLERANCE_MS);
        let window_end = end_ms.saturating_add(PULLPOINT_DEDUP_TOLERANCE_MS);
        guard.spans.iter().any(|span| {
            if span.camera_id != camera_id || span.kind != kind {
                return false;
            }
            let span_end = span.end_ms.unwrap_or(span.start_ms);
            span.start_ms <= window_end && span_end >= window_start
        })
    }
}

/// Reports whether `event` originated from the Tapo `searchDetectionList` reconciliation poller.
#[must_use]
pub fn is_reconciled_event(event: &TimelineEvent) -> bool {
    event
        .payload
        .as_ref()
        .and_then(|map| map.get("origin"))
        .and_then(Value::as_str)
        == Some(TAPO_RECONCILE_ORIGIN)
}

/// Spawns the bounded Tapo `searchDetectionList` reconciliation worker using [`TapoControlPool::global`].
///
/// Returns `Ok(None)` when the camera is not eligible for Tapo control polling (for example,
/// when control credentials are absent or event mode disables vendor reconciliation).
///
/// # Errors
/// Returns an error if spawning the worker thread fails.
pub fn spawn_poller(
    camera: &Camera,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    dedup: Arc<PullPointDedupIndex>,
    shutdown: Shutdown,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    spawn_poller_with_pool(
        camera,
        TapoControlPool::global(),
        tx,
        storage,
        events,
        dedup,
        shutdown,
    )
}

/// Spawns the bounded Tapo `searchDetectionList` poller against an explicit [`TapoControlPool`].
///
/// # Errors
/// Returns an error if spawning the worker thread fails.
pub fn spawn_poller_with_pool(
    camera: &Camera,
    pool: &TapoControlPool,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    dedup: Arc<PullPointDedupIndex>,
    shutdown: Shutdown,
) -> anyhow::Result<Option<JoinHandle<()>>> {
    if !should_poll_detections(camera) {
        return Ok(None);
    }
    let Ok((_key, is_klap, client)) = pool.get_or_create_for_camera(&camera.config) else {
        return Ok(None);
    };
    if is_klap {
        return Ok(None);
    }
    let poller = DetectionPoller::new(
        camera.config.clone(),
        client,
        tx,
        storage,
        events,
        dedup,
        shutdown,
    )?;
    let handle = std::thread::Builder::new()
        .name(format!("tapo-events-{}", camera.config.ip))
        .spawn(move || poller.run())?;
    Ok(Some(handle))
}

fn should_poll_detections(camera: &Camera) -> bool {
    if !super::is_tapo_camera(camera) {
        return false;
    }
    matches!(
        camera.config.events.mode,
        EventMode::Auto | EventMode::Vendor
    )
}

/// Executes one bounded, paginated `searchDetectionList` reconciliation pass.
///
/// Normalizes both `/playback/search_detection_list` and `/playback/detection_list`
/// envelopes, preserves unknown per-item fields into `TimelineEvent.payload`, and
/// deduplicates against both `watermark` and `dedup`.
///
/// # Errors
/// Propagates control-client transport, auth, suspension (`-40404`), or parse errors.
pub fn poll_detections_once(
    config: &CameraConfig,
    client: &ControlClient,
    watermark: &mut DetectionWatermark,
    dedup: &PullPointDedupIndex,
    local_now_secs: i64,
) -> Result<Vec<TimelineEvent>, TapoError> {
    let child_id = config
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.child_device_id.as_deref());
    let channel = config
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.media_channel)
        .unwrap_or(0);
    let calibration = super::query_clock_calibration(client, child_id, local_now_secs)?;
    let (win_start, win_end) = watermark.next_device_window(local_now_secs, &calibration);
    let camera_id = config.ip.to_string();
    let mut emitted = Vec::new();
    for page in 0..MAX_PAGES_PER_POLL {
        let start_index = page * DETECTION_PAGE_SIZE;
        let end_index = start_index + DETECTION_PAGE_SIZE - 1;
        let sub = build_search_detection_list(channel, win_start, win_end, start_index, end_index)?;
        let raw_resp = super::execute_control_subrequest(
            client,
            child_id,
            sub,
            RequestIdempotency::IdempotentRead,
        )?;
        let normalized = normalize_detection_response(raw_resp);
        let raw_entries = normalized
            .pointer("/playback/search_detection_list")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let raw_count = raw_entries.len();
        let reconciled = reconcile_detection_list(
            &camera_id,
            child_id,
            channel,
            &normalized,
            &calibration,
            watermark,
            local_now_secs,
        )?;
        collect_page_events(
            config,
            &calibration,
            &raw_entries,
            &reconciled,
            dedup,
            &mut emitted,
        );
        if raw_count < usize::try_from(DETECTION_PAGE_SIZE).unwrap_or(usize::MAX) {
            break;
        }
    }
    Ok(emitted)
}

fn collect_page_events(
    config: &CameraConfig,
    calibration: &ClockCalibration,
    raw_entries: &[Value],
    reconciled: &[ReconciledEvent],
    dedup: &PullPointDedupIndex,
    out: &mut Vec<TimelineEvent>,
) {
    let camera_id = config.ip.to_string();
    for event in reconciled {
        let kind_str = event_kind_to_keeppeek(&event.key.kind);
        if kind_str == "motion" && !config.record_generic_motion_events {
            continue;
        }
        if dedup.matches_primary(&camera_id, &kind_str, event.key.start_ms, event.key.end_ms) {
            continue;
        }
        let raw_entry = find_matching_raw_entry(raw_entries, event, calibration);
        out.push(build_timeline_event(
            &camera_id, &kind_str, event, raw_entry,
        ));
    }
}

fn normalize_detection_response(mut resp: Value) -> Value {
    if resp.pointer("/playback/search_detection_list").is_some() {
        return resp;
    }
    if let Some(list) = resp
        .pointer("/playback/detection_list")
        .or_else(|| resp.get("search_detection_list"))
        .or_else(|| resp.get("detection_list"))
        .cloned()
    {
        return json!({
            "playback": {
                "search_detection_list": list
            }
        });
    }
    if let Some(playback) = resp.get_mut("playback").and_then(Value::as_object_mut)
        && !playback.contains_key("search_detection_list")
    {
        playback.insert("search_detection_list".to_owned(), json!([]));
    }
    resp
}

fn find_matching_raw_entry<'a>(
    raw_entries: &'a [Value],
    event: &ReconciledEvent,
    calibration: &ClockCalibration,
) -> Option<&'a Map<String, Value>> {
    raw_entries.iter().find_map(|entry| {
        let obj = entry.as_object()?;
        let start = obj.get("start_time").and_then(parse_i64_flexible)?;
        let end = obj.get("end_time").and_then(parse_i64_flexible)?;
        if start != event.raw_start_secs || end != event.raw_end_secs {
            return None;
        }
        let alarm_raw = match obj.get("alarm_type") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return None,
        };
        let norm = tapo::events::normalize_event_kind(&alarm_raw);
        let _ = calibration;
        (norm == event.key.kind).then_some(obj)
    })
}

fn build_timeline_event(
    camera_id: &str,
    kind: &str,
    reconciled: &ReconciledEvent,
    raw_entry: Option<&Map<String, Value>>,
) -> TimelineEvent {
    let icon = event_icon(None, kind);
    let mut payload = Map::new();
    payload.insert("origin".to_owned(), json!(TAPO_RECONCILE_ORIGIN));
    payload.insert(
        "camera_clock_plausible".to_owned(),
        json!(reconciled.camera_clock_plausible),
    );
    payload.insert(
        "raw_start_secs".to_owned(),
        json!(reconciled.raw_start_secs),
    );
    payload.insert("raw_end_secs".to_owned(), json!(reconciled.raw_end_secs));
    if let Some(child_id) = &reconciled.key.child_id {
        payload.insert("child_device_id".to_owned(), json!(child_id));
    }
    if let Some(raw_map) = raw_entry {
        preserve_unknown_fields(raw_map, &mut payload);
    }
    let id = format!("tapo-{}-{}", kind, uuid::Uuid::new_v4());
    TimelineEvent {
        id,
        revision: 1,
        camera_id: camera_id.to_owned(),
        stream: None,
        source: EventSource::Camera,
        kind: kind.to_owned(),
        start_time_ms: reconciled.key.start_ms,
        end_time_ms: Some(reconciled.key.end_ms),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: None,
        payload: Some(payload),
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: icon.key.to_owned(),
        rejected_icon_key: icon.rejected,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    }
}

fn preserve_unknown_fields(raw_map: &Map<String, Value>, payload: &mut Map<String, Value>) {
    for (key, value) in raw_map {
        if payload.contains_key(key) {
            continue;
        }
        payload.insert(key.clone(), value.clone());
        if serde_json::to_vec(payload).map_or(usize::MAX, |bytes| bytes.len()) > PAYLOAD_BYTES_MAX {
            payload.remove(key);
            break;
        }
    }
}

fn event_kind_to_keeppeek(kind: &EventKind) -> String {
    match kind {
        EventKind::Motion => "motion".to_owned(),
        EventKind::Person => "person".to_owned(),
        EventKind::Vehicle => "vehicle".to_owned(),
        EventKind::Pet => "animal".to_owned(),
        EventKind::Package => "package".to_owned(),
        EventKind::LineCrossing => "line_crossing".to_owned(),
        EventKind::Tamper => "tamper".to_owned(),
        EventKind::BabyCry => "baby_cry".to_owned(),
        EventKind::Bark => "bark".to_owned(),
        EventKind::Meow => "meow".to_owned(),
        EventKind::GlassBreak => "glass_break".to_owned(),
        EventKind::DoorbellRing => "doorbell_press".to_owned(),
        EventKind::VideoLoss => "video_loss".to_owned(),
        EventKind::Unknown(other) => sanitize_unknown_kind(other),
        _ => "event".to_owned(),
    }
}

fn sanitize_unknown_kind(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "event".to_owned();
    }
    trimmed
        .chars()
        .take(64)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

struct DetectionPoller {
    camera: CameraConfig,
    client: Arc<ControlClient>,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    dedup: Arc<PullPointDedupIndex>,
    shutdown: Shutdown,
    watermark: DetectionWatermark,
    poll_interval: Duration,
    notifications: u64,
}

impl DetectionPoller {
    fn new(
        camera: CameraConfig,
        client: Arc<ControlClient>,
        tx: SyncSender<KeepPeekEvent>,
        storage: Option<StorageHandle>,
        events: Option<Registry>,
        dedup: Arc<PullPointDedupIndex>,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        let interval_secs = camera
            .tapo
            .as_ref()
            .and_then(|cfg| cfg.event_poll_interval_secs)
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
            .clamp(1, 86_400);
        let watermark = DetectionWatermark::new(OVERLAP_SECS)?;
        Ok(Self {
            camera,
            client,
            tx,
            storage,
            events,
            dedup,
            shutdown,
            watermark,
            poll_interval: Duration::from_secs(interval_secs),
            notifications: 0,
        })
    }

    fn run(mut self) {
        let ip = self.camera.ip;
        let span = tracing::info_span!("tapo_detection_poller", camera_ip = %ip);
        let _guard = span.enter();
        let mut error_backoff_secs = RECONNECT_MIN_SECS;

        while !self.shutdown.is_cancelled() {
            let now_secs = unix_now_secs();
            match poll_detections_once(
                &self.camera,
                &self.client,
                &mut self.watermark,
                &self.dedup,
                now_secs,
            ) {
                Ok(emitted) => {
                    error_backoff_secs = RECONNECT_MIN_SECS;
                    if !self.deliver_batch(emitted) {
                        break;
                    }
                    self.update_vendor_status(ip, "subscribed");
                    if self.shutdown.wait_timeout(self.poll_interval) {
                        break;
                    }
                }
                Err(err) => {
                    let Some(delay) = self.handle_poll_error(ip, &err, &mut error_backoff_secs)
                    else {
                        break;
                    };
                    if self.shutdown.wait_timeout(delay) {
                        break;
                    }
                }
            }
        }
        self.update_vendor_status(ip, "stopped");
    }

    fn deliver_batch(&mut self, events: Vec<TimelineEvent>) -> bool {
        for event in events {
            if self.shutdown.is_cancelled() {
                return false;
            }
            if let Some(storage) = &self.storage {
                storage.note_camera_event(&event.camera_id);
            }
            if let Some(registry) = &self.events {
                registry.record_kind(self.camera.ip, &event.kind);
            }
            self.notifications = self.notifications.saturating_add(1);
            let event_id = event.id.clone();
            let end_ms = event.end_time_ms.unwrap_or(event.start_time_ms);
            if !self.send_with_backpressure(KeepPeekEvent::TimelineEventStarted {
                event: Box::new(event),
            }) {
                return false;
            }
            if !self.send_with_backpressure(KeepPeekEvent::TimelineEventEnded {
                id: event_id,
                end_time_ms: end_ms,
            }) {
                return false;
            }
        }
        true
    }

    fn send_with_backpressure(&self, mut event: KeepPeekEvent) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_millis(DELIVERY_WAIT_MS);
        loop {
            match self.tx.try_send(event) {
                Ok(()) => return true,
                Err(TrySendError::Full(returned)) => {
                    event = returned;
                    if self.shutdown.is_cancelled() || std::time::Instant::now() >= deadline {
                        if let Some(registry) = &self.events {
                            registry.update_vendor(self.camera.ip, "tapo-reconcile", |ev| {
                                ev.delivery_stalls = ev.delivery_stalls.saturating_add(1);
                                ev.dropped = ev.dropped.saturating_add(1);
                            });
                        }
                        return !self.shutdown.is_cancelled();
                    }
                    std::thread::park_timeout(Duration::from_millis(5));
                }
                Err(TrySendError::Disconnected(_)) => return false,
            }
        }
    }

    fn handle_poll_error(
        &self,
        ip: IpAddr,
        err: &TapoError,
        backoff_secs: &mut u64,
    ) -> Option<Duration> {
        match err.kind() {
            TapoErrorKind::Suspended { retry_after_secs } => {
                let wait_secs = retry_after_secs.clamp(1, SUSPENDED_BACKOFF_MAX_SECS);
                tracing::warn!(
                    camera_ip = %ip,
                    retry_after_secs = wait_secs,
                    "Tapo control endpoint suspended (-40404); backing off detection polling"
                );
                self.update_vendor_status(ip, "reconnecting");
                Some(Duration::from_secs(wait_secs))
            }
            TapoErrorKind::InvalidAccountSecret
            | TapoErrorKind::InvalidCameraAccount
            | TapoErrorKind::UnsupportedMethod
            | TapoErrorKind::Cancelled => {
                tracing::warn!(camera_ip = %ip, error = %err, "Tapo detection poller stopping");
                let state = match err.kind() {
                    TapoErrorKind::InvalidAccountSecret | TapoErrorKind::InvalidCameraAccount => {
                        "authentication-failed"
                    }
                    TapoErrorKind::UnsupportedMethod => "unsupported",
                    _ => "stopped",
                };
                self.update_vendor_status(ip, state);
                None
            }
            _ => {
                let wait = Duration::from_secs(*backoff_secs);
                *backoff_secs = (*backoff_secs).saturating_mul(2).min(RECONNECT_MAX_SECS);
                tracing::warn!(
                    camera_ip = %ip,
                    error = %err,
                    retry_secs = wait.as_secs(),
                    "Tapo detection poll failed; scheduling retry"
                );
                self.update_vendor_status(ip, "reconnecting");
                Some(wait)
            }
        }
    }

    fn update_vendor_status(&self, ip: IpAddr, state: &'static str) {
        if let Some(registry) = &self.events {
            registry.update_vendor(ip, "tapo-reconcile", |ev| {
                ev.state = state;
                ev.notifications = self.notifications;
            });
        }
    }
}

fn unix_now_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX)
}
