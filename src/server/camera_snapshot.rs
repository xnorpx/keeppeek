//! Single-flight still-snapshot cache and active-dashboard refresher for battery cameras.

use super::{
    ApiPrincipal, CameraEntry, ControlCommandError, DATA_MESSAGE_CHUNK_BYTES, DataChannelTarget,
    OutboundDataMessage, ServerState, camera_access, mcp_snapshot, unix_time_ms,
};
use crate::{
    api::proto::{self, ok as control_ok},
    privacy::MediaPermit,
    shutdown::Shutdown,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_CACHED_CAMERAS: usize = 128;
const MAX_IN_FLIGHT_CAMERAS: usize = 128;
const MAX_BACKGROUND_REFRESH_WORKERS: usize = 4;
const MAX_JOIN_ATTEMPTS: usize = 4;
pub(super) const MAX_CONTROL_SNAPSHOT_BYTES: usize = 48 * 1_024;
const MAX_CHUNKED_SNAPSHOT_BYTES: usize = 512 * 1_024;
const DEFAULT_DASHBOARD_MAX_DIMENSION: u32 = 640;
const MIN_DASHBOARD_MAX_DIMENSION: u32 = 160;
const MAX_DASHBOARD_MAX_DIMENSION: u32 = 1_280;
const BATTERY_RPC_CACHE_FRESH_WINDOW: Duration = Duration::from_secs(605);
const WIRED_RPC_CACHE_FRESH_WINDOW: Duration = Duration::from_secs(10);
const BACKGROUND_REFRESH_INTERVAL: Duration = Duration::from_secs(590);
const CLIENT_REQUEST_REFRESH_WINDOW: Duration = Duration::from_secs(720);
const BACKGROUND_FAILURE_COOLDOWN_BASE: Duration = Duration::from_secs(15);
const BACKGROUND_FAILURE_COOLDOWN_MAX: Duration = Duration::from_secs(300);
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);
const HOMEKIT_CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOUD_PUSH_SNAPSHOT_MAX_DIMENSION: u32 = 480;
const CLOUD_PUSH_EVENT_CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);
const CLOUD_PUSH_WIRED_CACHE_FRESH_WINDOW: Duration = Duration::from_secs(2);
const CLOUD_PUSH_BATTERY_CACHE_FRESH_WINDOW: Duration = Duration::from_secs(10);
const IN_FLIGHT_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const REFRESHER_POLL_INTERVAL: Duration = Duration::from_secs(1);
pub(super) const HOMEKIT_SNAPSHOT_MIN_WIDTH: u32 = 64;
pub(super) const HOMEKIT_SNAPSHOT_MAX_WIDTH: u32 = 1_920;
pub(super) const HOMEKIT_SNAPSHOT_MIN_HEIGHT: u32 = 64;
pub(super) const HOMEKIT_SNAPSHOT_MAX_HEIGHT: u32 = 1_080;
pub(super) const MAX_HOMEKIT_SNAPSHOT_BYTES: usize = 512 * 1_024;

const _: () = {
    assert!(MAX_CACHED_CAMERAS > 0);
    assert!(MAX_IN_FLIGHT_CAMERAS > 0);
    assert!(MAX_BACKGROUND_REFRESH_WORKERS > 0);
    assert!(MAX_CONTROL_SNAPSHOT_BYTES <= crate::webrtc::MAX_CONTROL_MESSAGE_BYTES - 1_024);
    assert!(MAX_CONTROL_SNAPSHOT_BYTES < MAX_CHUNKED_SNAPSHOT_BYTES);
    assert!(DATA_MESSAGE_CHUNK_BYTES <= crate::webrtc::MAX_CONTROL_MESSAGE_BYTES);
    assert!(MIN_DASHBOARD_MAX_DIMENSION <= DEFAULT_DASHBOARD_MAX_DIMENSION);
    assert!(DEFAULT_DASHBOARD_MAX_DIMENSION <= MAX_DASHBOARD_MAX_DIMENSION);
    assert!(HOMEKIT_SNAPSHOT_MIN_WIDTH <= HOMEKIT_SNAPSHOT_MAX_WIDTH);
    assert!(HOMEKIT_SNAPSHOT_MIN_HEIGHT <= HOMEKIT_SNAPSHOT_MAX_HEIGHT);
    assert!(MAX_HOMEKIT_SNAPSHOT_BYTES > 0);
    assert!(BACKGROUND_REFRESH_INTERVAL.as_secs() < BATTERY_RPC_CACHE_FRESH_WINDOW.as_secs());
    assert!(CLIENT_REQUEST_REFRESH_WINDOW.as_secs() > BATTERY_RPC_CACHE_FRESH_WINDOW.as_secs());
    assert!(WIRED_RPC_CACHE_FRESH_WINDOW.as_secs() <= 15);
    assert!(
        BACKGROUND_FAILURE_COOLDOWN_BASE.as_secs() <= BACKGROUND_FAILURE_COOLDOWN_MAX.as_secs()
    );
    assert!(CLOUD_PUSH_SNAPSHOT_MAX_DIMENSION <= MAX_DASHBOARD_MAX_DIMENSION);
    assert!(CLOUD_PUSH_EVENT_CAPTURE_TIMEOUT.as_secs() > 0);
    assert!(
        CLOUD_PUSH_WIRED_CACHE_FRESH_WINDOW.as_secs() <= WIRED_RPC_CACHE_FRESH_WINDOW.as_secs()
    );
    assert!(
        CLOUD_PUSH_BATTERY_CACHE_FRESH_WINDOW.as_secs() <= BATTERY_RPC_CACHE_FRESH_WINDOW.as_secs()
    );
};

/// Bounded JPEG snapshot captured and resized for a HomeKit accessory resource response.
#[derive(Debug, Clone)]
pub(super) struct HomeKitSnapshot {
    pub(super) jpeg_bytes: Vec<u8>,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Used in HomeKit snapshot tests")
    )]
    pub(super) width: u32,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Used in HomeKit snapshot tests")
    )]
    pub(super) height: u32,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "Used in HomeKit snapshot tests")
    )]
    pub(super) cached: bool,
}

#[derive(Clone)]
struct CachedSnapshot {
    payload: Vec<u8>,
    width: u32,
    height: u32,
    max_dimension: u32,
    captured_at: Instant,
    captured_at_ms: i64,
}

#[derive(Clone, Debug)]
struct SnapshotErrorSummary {
    code: proto::ErrorCode,
    http_status: u16,
    message: String,
}

impl SnapshotErrorSummary {
    fn from_error(error: &ControlCommandError) -> Self {
        Self {
            code: error.code,
            http_status: error._http_status,
            message: error.message.clone(),
        }
    }

    fn into_error(self) -> ControlCommandError {
        ControlCommandError::new(self.code, self.http_status, self.message)
    }
}

#[derive(Debug, Default)]
struct InFlightState {
    finished: bool,
    outcome: Option<Result<(), SnapshotErrorSummary>>,
}

#[derive(Debug, Default)]
struct InFlightSignal {
    state: Mutex<InFlightState>,
    wake: Condvar,
}

#[derive(Clone, Copy, Debug)]
struct BackgroundAttemptState {
    next_allowed_at: Instant,
    consecutive_failures: u32,
}

#[derive(Default)]
pub(super) struct CameraSnapshotCache {
    entries: Mutex<HashMap<String, CachedSnapshot>>,
    attempts: Mutex<HashMap<String, BackgroundAttemptState>>,
    client_requests: Mutex<HashMap<String, Instant>>,
    in_flight: Mutex<HashMap<String, Arc<InFlightSignal>>>,
}

enum AcquireOutcome<'a> {
    Leader(InFlightGuard<'a>),
    Follower(Arc<InFlightSignal>),
    CapacityExhausted,
}

struct InFlightGuard<'a> {
    cache: &'a CameraSnapshotCache,
    camera_id: String,
    signal: Arc<InFlightSignal>,
    completed: bool,
}

impl InFlightGuard<'_> {
    fn finish(&mut self, result: Result<(), &ControlCommandError>) {
        self.completed = true;
        self.cache.remove_in_flight(&self.camera_id);
        let outcome = result.map_err(SnapshotErrorSummary::from_error);
        let mut state = self
            .signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.finished = true;
        state.outcome = Some(outcome);
        self.signal.wake.notify_all();
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        self.cache.remove_in_flight(&self.camera_id);
        let mut state = self
            .signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.finished = true;
        if state.outcome.is_none() {
            state.outcome = Some(Err(SnapshotErrorSummary {
                code: proto::ErrorCode::Unavailable,
                http_status: 503,
                message: "snapshot capture aborted before completion".to_owned(),
            }));
        }
        self.signal.wake.notify_all();
    }
}

impl CameraSnapshotCache {
    pub(super) fn evict(&self, camera_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(camera_id);
    }

    /// Returns a warm cached JPEG snapshot without waking cameras or performing network I/O.
    pub(super) fn peek_cached(
        &self,
        camera_id: &str,
        now: Instant,
        max_age: Duration,
    ) -> Option<(Vec<u8>, i64)> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = entries.get(camera_id)?;
        if now.saturating_duration_since(entry.captured_at) >= max_age {
            return None;
        }
        Some((entry.payload.clone(), entry.captured_at_ms))
    }

    fn remove_in_flight(&self, camera_id: &str) {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(camera_id);
    }

    pub(super) fn seed_from_jpeg(&self, camera_id: &str, raw_jpeg: &[u8]) {
        let Ok((processed, effective_max_dimension)) = encode_for_control(
            raw_jpeg,
            DEFAULT_DASHBOARD_MAX_DIMENSION,
            MAX_CONTROL_SNAPSHOT_BYTES,
        ) else {
            return;
        };
        let captured_at_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        self.store(
            camera_id,
            CachedSnapshot {
                payload: processed.jpeg_bytes,
                width: processed.width,
                height: processed.height,
                max_dimension: effective_max_dimension,
                captured_at: Instant::now(),
                captured_at_ms,
            },
        );
    }

    fn get_fresh(
        &self,
        camera_id: &str,
        max_dimension: u32,
        now: Instant,
        max_age: Duration,
        allow_smaller_dimension: bool,
    ) -> Option<CachedSnapshot> {
        self.get_fresh_within_budget(
            camera_id,
            max_dimension,
            MAX_CONTROL_SNAPSHOT_BYTES,
            now,
            max_age,
            allow_smaller_dimension,
        )
    }

    fn get_fresh_within_budget(
        &self,
        camera_id: &str,
        max_dimension: u32,
        max_bytes: usize,
        now: Instant,
        max_age: Duration,
        allow_smaller_dimension: bool,
    ) -> Option<CachedSnapshot> {
        let entry = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let entry = entries.get(camera_id)?;
            if now.saturating_duration_since(entry.captured_at) >= max_age {
                return None;
            }
            entry.clone()
        };
        let dimension_matches = entry.max_dimension == max_dimension
            || (allow_smaller_dimension && max_dimension > entry.max_dimension)
            || (max_dimension < entry.max_dimension
                && entry.width <= max_dimension
                && entry.height <= max_dimension);
        if dimension_matches && entry.payload.len() <= max_bytes {
            return Some(entry);
        }
        if !dimension_matches && max_dimension > entry.max_dimension {
            return None;
        }
        let target_dimension = max_dimension.min(entry.max_dimension);
        let (processed, effective_dim) =
            encode_for_control(&entry.payload, target_dimension, max_bytes).ok()?;
        Some(CachedSnapshot {
            payload: processed.jpeg_bytes,
            width: processed.width,
            height: processed.height,
            max_dimension: effective_dim,
            captured_at: entry.captured_at,
            captured_at_ms: entry.captured_at_ms,
        })
    }

    fn has_cached_entry(&self, camera_id: &str) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(camera_id)
    }

    fn record_client_request(&self, camera_id: &str, now: Instant) {
        let mut requests = self
            .client_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !requests.contains_key(camera_id)
            && requests.len() >= MAX_CACHED_CAMERAS
            && let Some(oldest) = requests
                .iter()
                .min_by_key(|(_, requested_at)| *requested_at)
                .map(|(key, _)| key.clone())
        {
            requests.remove(&oldest);
        }
        requests.insert(camera_id.to_owned(), now);
    }

    fn has_recent_client_request(&self, camera_id: &str, now: Instant) -> bool {
        self.client_requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(camera_id)
            .is_some_and(|requested_at| {
                now.saturating_duration_since(*requested_at) <= CLIENT_REQUEST_REFRESH_WINDOW
            })
    }

    fn store(&self, camera_id: &str, snapshot: CachedSnapshot) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !entries.contains_key(camera_id)
            && entries.len() >= MAX_CACHED_CAMERAS
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, item)| item.captured_at)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(camera_id.to_owned(), snapshot);
    }

    fn can_attempt_background(&self, camera_id: &str, now: Instant) -> bool {
        let attempts = self
            .attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attempts
            .get(camera_id)
            .is_none_or(|state| now >= state.next_allowed_at)
    }

    fn record_background_success(&self, camera_id: &str) {
        self.attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(camera_id);
    }

    fn record_background_failure(&self, camera_id: &str, now: Instant) {
        let mut attempts = self
            .attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !attempts.contains_key(camera_id)
            && attempts.len() >= MAX_CACHED_CAMERAS
            && let Some(oldest) = attempts
                .iter()
                .min_by_key(|(_, state)| state.next_allowed_at)
                .map(|(key, _)| key.clone())
        {
            attempts.remove(&oldest);
        }
        let consecutive_failures = attempts
            .get(camera_id)
            .map_or(1, |state| state.consecutive_failures.saturating_add(1));
        let delay = background_failure_backoff(consecutive_failures);
        attempts.insert(
            camera_id.to_owned(),
            BackgroundAttemptState {
                next_allowed_at: now + delay,
                consecutive_failures,
            },
        );
    }

    fn acquire_or_join(&self, camera_id: &str) -> AcquireOutcome<'_> {
        let mut active = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = active.get(camera_id) {
            return AcquireOutcome::Follower(Arc::clone(existing));
        }
        if active.len() >= MAX_IN_FLIGHT_CAMERAS {
            return AcquireOutcome::CapacityExhausted;
        }
        let signal = Arc::new(InFlightSignal::default());
        active.insert(camera_id.to_owned(), Arc::clone(&signal));
        AcquireOutcome::Leader(InFlightGuard {
            cache: self,
            camera_id: camera_id.to_owned(),
            signal,
            completed: false,
        })
    }
}

fn background_failure_backoff(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(5);
    BACKGROUND_FAILURE_COOLDOWN_BASE
        .saturating_mul(1_u32 << shift)
        .min(BACKGROUND_FAILURE_COOLDOWN_MAX)
}

pub(super) fn handle_get_camera_snapshot(
    state: &ServerState,
    principal: &ApiPrincipal,
    request: proto::GetCameraSnapshot,
) -> Result<(control_ok::Result, Vec<OutboundDataMessage>), ControlCommandError> {
    let camera_id = validate_source_id(&request.source_id)?;
    let max_dimension = normalize_max_dimension(request.max_dimension);
    let allow_chunking = request.allow_data_channel_chunking.unwrap_or(false);
    let max_bytes = if allow_chunking {
        MAX_CHUNKED_SNAPSHOT_BYTES
    } else {
        MAX_CONTROL_SNAPSHOT_BYTES
    };
    let access = camera_access::for_principal(state, principal)?;
    camera_access::require_camera(&access, camera_id)?;
    let camera = state.camera(camera_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    let now = Instant::now();
    state
        .camera_snapshots
        .record_client_request(&camera.info.id, now);
    let deadline = now + CAPTURE_TIMEOUT;
    let (snapshot, cached, permit) =
        get_or_capture(state, &camera, max_dimension, max_bytes, now, deadline)?;
    let (result, messages) =
        encode_snapshot_delivery(&camera.info.id, snapshot, cached, permit, allow_chunking)?;
    Ok((control_ok::Result::CameraSnapshotResult(result), messages))
}

/// Clamps requested HomeKit snapshot dimensions to safe bounded limits.
pub(super) const fn clamp_homekit_snapshot_dimensions(
    max_width: u32,
    max_height: u32,
) -> (u32, u32) {
    let width = if max_width < HOMEKIT_SNAPSHOT_MIN_WIDTH {
        HOMEKIT_SNAPSHOT_MIN_WIDTH
    } else if max_width > HOMEKIT_SNAPSHOT_MAX_WIDTH {
        HOMEKIT_SNAPSHOT_MAX_WIDTH
    } else {
        max_width
    };
    let height = if max_height < HOMEKIT_SNAPSHOT_MIN_HEIGHT {
        HOMEKIT_SNAPSHOT_MIN_HEIGHT
    } else if max_height > HOMEKIT_SNAPSHOT_MAX_HEIGHT {
        HOMEKIT_SNAPSHOT_MAX_HEIGHT
    } else {
        max_height
    };
    (width, height)
}

/// Captures a bounded, privacy-checked JPEG snapshot resized for HomeKit `/resource`.
pub(super) fn capture_camera_jpeg_for_homekit(
    state: &ServerState,
    camera_id: &str,
    max_width: u32,
    max_height: u32,
) -> Result<HomeKitSnapshot, ControlCommandError> {
    let camera_id = validate_source_id(camera_id)?;
    let camera = state.camera(camera_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    let (target_width, target_height) = clamp_homekit_snapshot_dimensions(max_width, max_height);
    let permit = verify_privacy_or_evict(state, &camera)?;
    let now = Instant::now();
    let battery = is_battery_camera(&camera);
    let fresh_window = rpc_cache_fresh_window(&camera);
    let requested_dim = target_width.max(target_height);

    if let Some(cached) =
        state
            .camera_snapshots
            .get_fresh(&camera.info.id, requested_dim, now, fresh_window, battery)
    {
        if permit.deliver(|| ()).is_none() {
            state.camera_snapshots.evict(&camera.info.id);
            return Err(privacy_active_error());
        }
        let processed = mcp_snapshot::process_snapshot_jpeg_for_bounds(
            &cached.payload,
            target_width,
            target_height,
            MAX_HOMEKIT_SNAPSHOT_BYTES,
        )?;
        return Ok(HomeKitSnapshot {
            jpeg_bytes: processed.jpeg_bytes,
            width: processed.width,
            height: processed.height,
            cached: true,
        });
    }

    let deadline = now + HOMEKIT_CAPTURE_TIMEOUT;
    let strategy = if battery {
        CaptureStrategy::EventThenLive
    } else {
        CaptureStrategy::LiveThenEvent
    };
    let frame =
        capture_frame_with_strategy(state, &camera, deadline, strategy, state.shutdown_token())?;
    if permit.deliver(|| ()).is_none() {
        state.camera_snapshots.evict(&camera.info.id);
        return Err(privacy_active_error());
    }
    state
        .camera_snapshots
        .seed_from_jpeg(&camera.info.id, &frame.jpeg_bytes);
    let processed = mcp_snapshot::process_snapshot_jpeg_for_bounds(
        &frame.jpeg_bytes,
        target_width,
        target_height,
        MAX_HOMEKIT_SNAPSHOT_BYTES,
    )?;
    Ok(HomeKitSnapshot {
        jpeg_bytes: processed.jpeg_bytes,
        width: processed.width,
        height: processed.height,
        cached: false,
    })
}

/// Captures a bounded, privacy-checked JPEG snapshot for an authorized camera.
///
/// Battery cameras use warm cache or recent event thumbnails only so test alerts never wake them.
pub(super) fn capture_camera_jpeg_for_push_test(
    state: &ServerState,
    camera: &CameraEntry,
    max_dimension: u32,
    max_bytes: usize,
    timeout: Duration,
) -> Option<Vec<u8>> {
    if camera.sleep_when_idle {
        let permit = verify_privacy_or_evict(state, camera).ok()?;
        let now = Instant::now();
        if let Some(cached) = state.camera_snapshots.get_fresh_within_budget(
            &camera.info.id,
            max_dimension,
            max_bytes,
            now,
            BATTERY_RPC_CACHE_FRESH_WINDOW,
            true,
        ) {
            return permit.deliver(|| cached.payload);
        }
        let frame = mcp_snapshot::capture_latest_event_frame(state, &camera.info.id).ok()?;
        let (processed, _) =
            encode_for_control(&frame.jpeg_bytes, max_dimension, max_bytes).ok()?;
        return permit.deliver(|| processed.jpeg_bytes);
    }
    let now = Instant::now();
    let deadline = now + timeout;
    let (snapshot, _cached, permit) =
        get_or_capture(state, camera, max_dimension, max_bytes, now, deadline).ok()?;
    permit.deliver(|| snapshot.payload)
}

fn read_stored_event_thumbnail(
    events: &crate::storage::EventStore,
    event_id: &str,
    camera_id: &str,
) -> Option<Vec<u8>> {
    let event = events.event_by_id(event_id).ok()??;
    if event.camera_id != camera_id {
        return None;
    }
    if let Some(descriptor) = event.canonical_attachment()
        && let Ok(Some((path, lease))) = events.leased_attachment_path(&event, &descriptor.id)
    {
        // Keep the volume lease alive while encoding the thumbnail bytes.
        let encoded = crate::notifications::cloud_e2ee::encode_bounded_jpeg_thumbnail(&path).ok();
        drop(lease);
        if encoded.is_some() {
            return encoded;
        }
    }
    let path = events.thumbnail_path(camera_id, event_id).ok()??;
    crate::notifications::cloud_e2ee::encode_bounded_jpeg_thumbnail(&path).ok()
}

/// Captures a bounded, privacy-checked JPEG snapshot for a real cloud push event.
///
/// Battery cameras use the exact event thumbnail or a short warm cache and never wake.
pub(super) fn capture_event_jpeg_for_cloud_push(
    state: &ServerState,
    event_id: &str,
    camera_id: &str,
) -> Option<Vec<u8>> {
    let camera = state.camera(camera_id)?;
    let permit = verify_privacy_or_evict(state, &camera).ok()?;
    if let Some(events) = state.events.as_ref()
        && let Some(jpeg) = read_stored_event_thumbnail(events, event_id, camera_id)
    {
        return permit.deliver(|| jpeg);
    }
    let max_bytes = crate::notifications::cloud_e2ee::MAX_SNAPSHOT_JPEG_BYTES;
    let now = Instant::now();
    let fresh_window = if camera.sleep_when_idle {
        CLOUD_PUSH_BATTERY_CACHE_FRESH_WINDOW
    } else {
        CLOUD_PUSH_WIRED_CACHE_FRESH_WINDOW
    };
    if let Some(cached) = state.camera_snapshots.get_fresh_within_budget(
        &camera.info.id,
        CLOUD_PUSH_SNAPSHOT_MAX_DIMENSION,
        max_bytes,
        now,
        fresh_window,
        camera.sleep_when_idle,
    ) {
        return permit.deliver(|| cached.payload);
    }
    if camera.sleep_when_idle {
        return None;
    }
    let deadline = now + CLOUD_PUSH_EVENT_CAPTURE_TIMEOUT;
    let frame =
        mcp_snapshot::capture_live_frame(state, &camera, deadline, state.shutdown_token()).ok()?;
    let (processed, _) = encode_for_control(
        &frame.jpeg_bytes,
        CLOUD_PUSH_SNAPSHOT_MAX_DIMENSION,
        max_bytes,
    )
    .ok()?;
    permit.deliver(|| processed.jpeg_bytes)
}

pub(super) fn spawn_battery_snapshot_refresher(
    state: ServerState,
    shutdown: Shutdown,
) -> anyhow::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("battery-snapshot-refresher".to_owned())
        .spawn(move || run_battery_refresher(&state, &shutdown))
        .map_err(|error| anyhow::anyhow!("failed to start battery snapshot refresher: {error}"))
}

fn validate_source_id(raw: &str) -> Result<&str, ControlCommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "source_id must contain 1 to 256 printable bytes",
        ));
    }
    Ok(trimmed)
}

fn normalize_max_dimension(requested: Option<u32>) -> u32 {
    requested
        .unwrap_or(DEFAULT_DASHBOARD_MAX_DIMENSION)
        .clamp(MIN_DASHBOARD_MAX_DIMENSION, MAX_DASHBOARD_MAX_DIMENSION)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureStrategy {
    EventThenLive,
    LiveThenEvent,
    LiveOnly,
}

const fn rpc_cache_fresh_window(camera: &CameraEntry) -> Duration {
    if is_battery_camera(camera) {
        BATTERY_RPC_CACHE_FRESH_WINDOW
    } else {
        WIRED_RPC_CACHE_FRESH_WINDOW
    }
}

fn get_or_capture(
    state: &ServerState,
    camera: &CameraEntry,
    max_dimension: u32,
    max_bytes: usize,
    now: Instant,
    deadline: Instant,
) -> Result<(CachedSnapshot, bool, MediaPermit), ControlCommandError> {
    let battery = is_battery_camera(camera);
    let fresh_window = rpc_cache_fresh_window(camera);
    let strategy = if battery {
        CaptureStrategy::EventThenLive
    } else {
        CaptureStrategy::LiveThenEvent
    };
    let mut permit = verify_privacy_or_evict(state, camera)?;
    if let Some(cached) = state.camera_snapshots.get_fresh_within_budget(
        &camera.info.id,
        max_dimension,
        max_bytes,
        now,
        fresh_window,
        battery,
    ) {
        return Ok((cached, true, permit));
    }
    for _ in 0..MAX_JOIN_ATTEMPTS {
        match state.camera_snapshots.acquire_or_join(&camera.info.id) {
            AcquireOutcome::Leader(mut guard) => {
                if let Some(cached) = state.camera_snapshots.get_fresh_within_budget(
                    &camera.info.id,
                    max_dimension,
                    max_bytes,
                    Instant::now(),
                    fresh_window,
                    battery,
                ) {
                    guard.finish(Ok(()));
                    return Ok((cached, true, permit));
                }
                let result = capture_and_store(
                    state,
                    camera,
                    &permit,
                    SnapshotBudget {
                        max_dimension,
                        max_bytes,
                    },
                    deadline,
                    strategy,
                    state.shutdown_token(),
                );
                guard.finish(result.as_ref().map(|_| ()));
                let captured = result?;
                return Ok((captured, false, permit));
            }
            AcquireOutcome::Follower(signal) => {
                match wait_for_signal(&signal, deadline) {
                    None => {
                        return Err(ControlCommandError::new(
                            proto::ErrorCode::Unavailable,
                            504,
                            "snapshot capture timed out waiting for in-flight request",
                        ));
                    }
                    Some(Err(leader_error)) => return Err(leader_error),
                    Some(Ok(())) => {}
                }
                permit = verify_privacy_or_evict(state, camera)?;
                if let Some(cached) = state.camera_snapshots.get_fresh_within_budget(
                    &camera.info.id,
                    max_dimension,
                    max_bytes,
                    Instant::now(),
                    fresh_window,
                    battery,
                ) {
                    return Ok((cached, true, permit));
                }
                mcp_snapshot::remaining_budget(deadline)?;
            }
            AcquireOutcome::CapacityExhausted => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    503,
                    "snapshot capture capacity exceeded; retry later",
                ));
            }
        }
    }
    Err(ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        "snapshot capture could not acquire single-flight slot",
    ))
}

fn capture_frame_with_strategy(
    state: &ServerState,
    camera: &CameraEntry,
    deadline: Instant,
    strategy: CaptureStrategy,
    shutdown: Option<&Shutdown>,
) -> Result<mcp_snapshot::CapturedFrame, ControlCommandError> {
    mcp_snapshot::remaining_budget(deadline)?;
    match strategy {
        CaptureStrategy::EventThenLive => {
            if let Ok(frame) = mcp_snapshot::capture_latest_event_frame(state, &camera.info.id) {
                return Ok(frame);
            }
            mcp_snapshot::remaining_budget(deadline)?;
            mcp_snapshot::capture_live_frame(state, camera, deadline, shutdown)
        }
        CaptureStrategy::LiveThenEvent => {
            match mcp_snapshot::capture_live_frame(state, camera, deadline, shutdown) {
                Ok(frame) => Ok(frame),
                Err(error) if error._http_status == 504 => Err(error),
                Err(live_error) => {
                    mcp_snapshot::remaining_budget(deadline)?;
                    mcp_snapshot::capture_latest_event_frame(state, &camera.info.id)
                        .map_err(|_| live_error)
                }
            }
        }
        CaptureStrategy::LiveOnly => {
            mcp_snapshot::capture_live_frame(state, camera, deadline, shutdown)
        }
    }
}

#[derive(Clone, Copy)]
struct SnapshotBudget {
    max_dimension: u32,
    max_bytes: usize,
}

fn capture_and_store(
    state: &ServerState,
    camera: &CameraEntry,
    permit: &MediaPermit,
    budget: SnapshotBudget,
    deadline: Instant,
    strategy: CaptureStrategy,
    shutdown: Option<&Shutdown>,
) -> Result<CachedSnapshot, ControlCommandError> {
    let frame = capture_frame_with_strategy(state, camera, deadline, strategy, shutdown)?;
    if permit.deliver(|| ()).is_none() {
        state.camera_snapshots.evict(&camera.info.id);
        return Err(privacy_active_error());
    }
    let (processed, effective_max_dimension) =
        encode_for_control(&frame.jpeg_bytes, budget.max_dimension, budget.max_bytes)?;
    let now = Instant::now();
    let captured_at_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let snapshot = CachedSnapshot {
        payload: processed.jpeg_bytes,
        width: processed.width,
        height: processed.height,
        max_dimension: effective_max_dimension,
        captured_at: now,
        captured_at_ms,
    };
    state
        .camera_snapshots
        .store(&camera.info.id, snapshot.clone());
    Ok(snapshot)
}

fn encode_for_control(
    raw_jpeg: &[u8],
    max_dimension: u32,
    max_bytes: usize,
) -> Result<(mcp_snapshot::ProcessedSnapshot, u32), ControlCommandError> {
    let policy = mcp_snapshot::McpSnapshotPolicy {
        allow_snapshots: true,
        max_bytes,
        max_dimension,
        min_interval_secs: 0,
    };
    match mcp_snapshot::process_snapshot_jpeg(raw_jpeg, &policy) {
        Ok(processed) => Ok((processed, max_dimension)),
        Err(error)
            if error._http_status == 413 && max_dimension > DEFAULT_DASHBOARD_MAX_DIMENSION =>
        {
            let fallback_policy = mcp_snapshot::McpSnapshotPolicy {
                max_dimension: DEFAULT_DASHBOARD_MAX_DIMENSION,
                ..policy
            };
            mcp_snapshot::process_snapshot_jpeg(raw_jpeg, &fallback_policy)
                .map(|processed| (processed, DEFAULT_DASHBOARD_MAX_DIMENSION))
        }
        Err(error) => Err(error),
    }
}

fn encode_snapshot_delivery(
    source_id: &str,
    snapshot: CachedSnapshot,
    cached: bool,
    permit: MediaPermit,
    allow_chunking: bool,
) -> Result<(proto::CameraSnapshotResult, Vec<OutboundDataMessage>), ControlCommandError> {
    if !allow_chunking || snapshot.payload.len() <= MAX_CONTROL_SNAPSHOT_BYTES {
        return Ok((
            proto::CameraSnapshotResult {
                source_id: source_id.to_owned(),
                content_type: "image/jpeg".to_owned(),
                payload: snapshot.payload,
                width: snapshot.width,
                height: snapshot.height,
                captured_at_ms: snapshot.captured_at_ms,
                cached,
                transfer_id: None,
                chunk_count: None,
                total_bytes: None,
            },
            Vec::new(),
        ));
    }

    let transfer_id = uuid::Uuid::new_v4().to_string();
    let total_bytes = u64::try_from(snapshot.payload.len()).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "snapshot payload size overflow",
        )
    })?;
    let chunk_count = u32::try_from(snapshot.payload.len().div_ceil(DATA_MESSAGE_CHUNK_BYTES))
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                "snapshot chunk count overflow",
            )
        })?;
    let messages = snapshot
        .payload
        .chunks(DATA_MESSAGE_CHUNK_BYTES)
        .enumerate()
        .map(|(index, chunk)| OutboundDataMessage {
            permit: Some(permit.clone()),
            target: DataChannelTarget::Reliable,
            group: format!("snapshot:{transfer_id}"),
            message: proto::Message {
                message: Some(proto::message::Message::CameraSnapshot(
                    proto::CameraSnapshotMessage {
                        message: Some(proto::camera_snapshot_message::Message::Chunk(
                            proto::CameraSnapshotChunk {
                                transfer_id: transfer_id.clone(),
                                chunk_index: index as u32,
                                chunk_count,
                                payload: chunk.to_vec(),
                            },
                        )),
                    },
                )),
            },
        })
        .collect();
    Ok((
        proto::CameraSnapshotResult {
            source_id: source_id.to_owned(),
            content_type: "image/jpeg".to_owned(),
            payload: Vec::new(),
            width: snapshot.width,
            height: snapshot.height,
            captured_at_ms: snapshot.captured_at_ms,
            cached,
            transfer_id: Some(transfer_id),
            chunk_count: Some(chunk_count),
            total_bytes: Some(total_bytes),
        },
        messages,
    ))
}

fn verify_privacy_or_evict(
    state: &ServerState,
    camera: &CameraEntry,
) -> Result<MediaPermit, ControlCommandError> {
    let now = chrono::Utc::now();
    let by_id = state.privacy.decision(&camera.info.id, now);
    let by_ip = state.privacy.decision(&camera.info.ip, now);
    let (Ok((id_active, _)), Ok((ip_active, _))) = (by_id, by_ip) else {
        state.camera_snapshots.evict(&camera.info.id);
        return Err(privacy_unavailable_error());
    };
    if id_active || ip_active {
        state.camera_snapshots.evict(&camera.info.id);
        return Err(privacy_active_error());
    }
    let Some(permit) = state.privacy.media_permit(camera.info.id.as_str().into()) else {
        state.camera_snapshots.evict(&camera.info.id);
        return Err(privacy_unavailable_error());
    };
    Ok(permit)
}

fn privacy_active_error() -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::Rejected, 403, "camera privacy is active")
}

fn privacy_unavailable_error() -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        "camera privacy policy is unavailable",
    )
}

fn wait_for_signal(
    signal: &InFlightSignal,
    deadline: Instant,
) -> Option<Result<(), ControlCommandError>> {
    let mut state = signal
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !state.finished {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let (guard, result) = signal
            .wake
            .wait_timeout(state, remaining.min(IN_FLIGHT_WAIT_TIMEOUT))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state = guard;
        if result.timed_out() && !state.finished {
            return None;
        }
    }
    Some(
        state
            .outcome
            .clone()
            .unwrap_or(Ok(()))
            .map_err(SnapshotErrorSummary::into_error),
    )
}

fn run_battery_refresher(state: &ServerState, shutdown: &Shutdown) {
    let mut active_workers: Vec<(String, JoinHandle<()>)> = Vec::new();
    while !shutdown.is_cancelled() {
        prune_finished_workers(&mut active_workers);
        refresh_due_battery_cameras(state, shutdown, &mut active_workers);
        let _ = shutdown.wait_timeout(REFRESHER_POLL_INTERVAL);
    }
    for (_, handle) in active_workers {
        let _ = handle.join();
    }
}

fn prune_finished_workers(active_workers: &mut Vec<(String, JoinHandle<()>)>) {
    let mut index = 0;
    while index < active_workers.len() {
        if active_workers[index].1.is_finished() {
            let (_, handle) = active_workers.swap_remove(index);
            let _ = handle.join();
        } else {
            index += 1;
        }
    }
}

fn due_battery_cameras(
    state: &ServerState,
    active_workers: &[(String, JoinHandle<()>)],
) -> Vec<CameraEntry> {
    let accesses = state.active_snapshot_session_camera_access();
    if accesses.is_empty() {
        return Vec::new();
    }
    let now = Instant::now();
    let mut seen_ips = HashSet::new();
    let mut due = Vec::new();
    for camera in state.camera_entries() {
        if !is_battery_camera(&camera)
            || !accesses.iter().any(|access| access.allows(&camera.info.id))
            || !state
                .camera_snapshots
                .has_recent_client_request(&camera.info.id, now)
            || !seen_ips.insert(camera.configuration.ip)
        {
            continue;
        }
        if active_workers.iter().any(|(id, _)| id == &camera.info.id) {
            continue;
        }
        if !state
            .webrtc
            .live_video_sources(camera.configuration.ip)
            .is_empty()
        {
            continue;
        }
        if state
            .camera_snapshots
            .get_fresh(
                &camera.info.id,
                DEFAULT_DASHBOARD_MAX_DIMENSION,
                now,
                BACKGROUND_REFRESH_INTERVAL,
                true,
            )
            .is_some()
        {
            continue;
        }
        if !state
            .camera_snapshots
            .can_attempt_background(&camera.info.id, now)
        {
            continue;
        }
        due.push(camera);
    }
    due
}

fn refresh_due_battery_cameras(
    state: &ServerState,
    shutdown: &Shutdown,
    active_workers: &mut Vec<(String, JoinHandle<()>)>,
) {
    for camera in due_battery_cameras(state, active_workers) {
        if shutdown.is_cancelled() || active_workers.len() >= MAX_BACKGROUND_REFRESH_WORKERS {
            return;
        }
        let camera_id = camera.info.id.clone();
        let worker_state = state.clone();
        let worker_shutdown = shutdown.clone();
        if let Ok(handle) = thread::Builder::new()
            .name(format!("battery-snapshot-{}", camera.info.id))
            .spawn(move || refresh_one_battery_camera(&worker_state, &camera, &worker_shutdown))
        {
            active_workers.push((camera_id, handle));
        }
    }
}

const fn is_battery_camera(camera: &CameraEntry) -> bool {
    camera.sleep_when_idle
}

const fn background_refresh_strategy(has_cached_entry: bool) -> CaptureStrategy {
    if has_cached_entry {
        CaptureStrategy::LiveOnly
    } else {
        CaptureStrategy::EventThenLive
    }
}

fn refresh_one_battery_camera(state: &ServerState, camera: &CameraEntry, shutdown: &Shutdown) {
    if shutdown.is_cancelled()
        || !state
            .webrtc
            .live_video_sources(camera.configuration.ip)
            .is_empty()
    {
        return;
    }
    let now = Instant::now();
    if !state
        .camera_snapshots
        .has_recent_client_request(&camera.info.id, now)
    {
        return;
    }
    if state
        .camera_snapshots
        .get_fresh(
            &camera.info.id,
            DEFAULT_DASHBOARD_MAX_DIMENSION,
            now,
            BACKGROUND_REFRESH_INTERVAL,
            true,
        )
        .is_some()
    {
        return;
    }
    let Ok(permit) = verify_privacy_or_evict(state, camera) else {
        return;
    };
    if !state
        .camera_snapshots
        .can_attempt_background(&camera.info.id, now)
    {
        return;
    }
    let AcquireOutcome::Leader(mut guard) = state.camera_snapshots.acquire_or_join(&camera.info.id)
    else {
        return;
    };
    if state
        .camera_snapshots
        .get_fresh(
            &camera.info.id,
            DEFAULT_DASHBOARD_MAX_DIMENSION,
            Instant::now(),
            BACKGROUND_REFRESH_INTERVAL,
            true,
        )
        .is_some()
    {
        guard.finish(Ok(()));
        return;
    }
    let strategy =
        background_refresh_strategy(state.camera_snapshots.has_cached_entry(&camera.info.id));
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let result = capture_and_store(
        state,
        camera,
        &permit,
        SnapshotBudget {
            max_dimension: DEFAULT_DASHBOARD_MAX_DIMENSION,
            max_bytes: MAX_CONTROL_SNAPSHOT_BYTES,
        },
        deadline,
        strategy,
        Some(shutdown),
    );
    guard.finish(result.as_ref().map(|_| ()));
    match result {
        Ok(snapshot) => {
            state
                .camera_snapshots
                .record_background_success(&camera.info.id);
            tracing::debug!(
                camera_id = %camera.info.id,
                width = snapshot.width,
                height = snapshot.height,
                bytes = snapshot.payload.len(),
                "refreshed battery camera dashboard snapshot",
            );
        }
        Err(error) => {
            state
                .camera_snapshots
                .record_background_failure(&camera.info.id, Instant::now());
            tracing::debug!(
                camera_id = %camera.info.id,
                reason = %error.message,
                "battery camera dashboard snapshot refresh skipped or failed",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};

    fn sample_jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut image = RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = Rgb([
                u8::try_from((x * 3) % 256).unwrap_or(0),
                u8::try_from((y * 5) % 256).unwrap_or(0),
                128,
            ]);
        }
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 85);
        encoder
            .encode_image(&image)
            .expect("sample JPEG should encode");
        out
    }

    #[test]
    fn encode_for_control_caps_dimensions_and_byte_budget() {
        let raw = sample_jpeg(1920, 1080);
        let (processed, effective_dim) = encode_for_control(
            &raw,
            DEFAULT_DASHBOARD_MAX_DIMENSION,
            MAX_CONTROL_SNAPSHOT_BYTES,
        )
        .expect("encode succeeds");
        assert_eq!(effective_dim, DEFAULT_DASHBOARD_MAX_DIMENSION);
        assert!(processed.width <= DEFAULT_DASHBOARD_MAX_DIMENSION);
        assert!(processed.height <= DEFAULT_DASHBOARD_MAX_DIMENSION);
        assert!(processed.jpeg_bytes.len() <= MAX_CONTROL_SNAPSHOT_BYTES);
    }

    #[test]
    fn cache_enforces_single_flight_and_ttl() {
        let cache = CameraSnapshotCache::default();
        let AcquireOutcome::Leader(mut guard) = cache.acquire_or_join("192.0.2.142") else {
            panic!("first caller should acquire leader slot");
        };
        assert!(matches!(
            cache.acquire_or_join("192.0.2.142"),
            AcquireOutcome::Follower(_)
        ));

        let now = Instant::now();
        cache.store(
            "192.0.2.142",
            CachedSnapshot {
                payload: vec![0xFF, 0xD8, 0xFF, 0xD9],
                width: 640,
                height: 360,
                max_dimension: DEFAULT_DASHBOARD_MAX_DIMENSION,
                captured_at: now,
                captured_at_ms: 1_700_000_000_000,
            },
        );
        guard.finish(Ok(()));

        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    now,
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_some()
        );
        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    now + BATTERY_RPC_CACHE_FRESH_WINDOW,
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_none()
        );
        cache.evict("192.0.2.142");
        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    now,
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_none()
        );
    }

    #[test]
    fn get_camera_snapshot_enforces_camera_access_and_privacy() {
        let state = super::super::tests::media_test_state();
        let principal = ApiPrincipal::local(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let unknown = handle_get_camera_snapshot(
            &state,
            &principal,
            proto::GetCameraSnapshot {
                source_id: "198.51.100.99".to_owned(),
                max_dimension: None,
                allow_data_channel_chunking: None,
            },
        );
        assert!(unknown.is_err());

        let camera = state.camera_entries().remove(0);
        let access_restricted = ApiPrincipal {
            identity: super::super::ApiPrincipalIdentity::Credential {
                id: uuid::Uuid::new_v4(),
                revision: 1,
            },
            display_name: "Restricted".to_owned(),
            role: crate::access::AccessRole::User,
            credential_expires_at_ms: None,
        };
        let denied_access = handle_get_camera_snapshot(
            &state,
            &access_restricted,
            proto::GetCameraSnapshot {
                source_id: camera.info.id.clone(),
                max_dimension: None,
                allow_data_channel_chunking: None,
            },
        );
        assert_eq!(denied_access.unwrap_err()._http_status, 403);

        state
            .privacy
            .set_alias(camera.info.id.clone(), camera.info.id.clone());
        let mut schedules = std::collections::BTreeMap::new();
        schedules.insert(
            camera.info.id.clone(),
            crate::privacy::PrivacySchedule {
                enabled: true,
                timezone: "UTC".to_owned(),
                windows: vec![
                    crate::privacy::PrivacyWindow {
                        weekdays: (1..=7).collect(),
                        start: "00:00".to_owned(),
                        end: "12:00".to_owned(),
                    },
                    crate::privacy::PrivacyWindow {
                        weekdays: (1..=7).collect(),
                        start: "12:00".to_owned(),
                        end: "00:00".to_owned(),
                    },
                ],
                temporary_override: None,
                keep_camera_connected: true,
            },
        );
        state.privacy.replace_schedules(schedules).unwrap();
        let denied_privacy = handle_get_camera_snapshot(
            &state,
            &principal,
            proto::GetCameraSnapshot {
                source_id: camera.info.id,
                max_dimension: Some(640),
                allow_data_channel_chunking: None,
            },
        )
        .unwrap_err();
        assert_eq!(denied_privacy._http_status, 403);
        assert!(super::super::is_privacy_denial(&denied_privacy.message));
    }

    #[test]
    fn get_camera_snapshot_chunks_large_payload_when_enabled_and_keeps_small_inline() {
        let state = super::super::tests::media_test_state();
        let principal = ApiPrincipal::local(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let camera = state.camera_entries().remove(0);
        let mut raw = sample_jpeg(1280, 720);
        if raw.len() <= MAX_CONTROL_SNAPSHOT_BYTES {
            // Pad JPEG comment/tail cleanly or verify encode_snapshot_delivery directly too;
            // keep a valid JPEG above MAX_CONTROL_SNAPSHOT_BYTES for cache re-encode tests.
            let padding = MAX_CONTROL_SNAPSHOT_BYTES + 8_192 - raw.len();
            raw.extend(std::iter::repeat_n(0_u8, padding));
        }
        state.camera_snapshots.store(
            &camera.info.id,
            CachedSnapshot {
                payload: raw.clone(),
                width: 1280,
                height: 720,
                max_dimension: 1280,
                captured_at: Instant::now(),
                captured_at_ms: 1_700_000_000_000,
            },
        );

        let (chunked_ok, chunk_messages) = handle_get_camera_snapshot(
            &state,
            &principal,
            proto::GetCameraSnapshot {
                source_id: camera.info.id.clone(),
                max_dimension: Some(1280),
                allow_data_channel_chunking: Some(true),
            },
        )
        .expect("chunked snapshot should succeed");
        let control_ok::Result::CameraSnapshotResult(chunked_result) = chunked_ok else {
            panic!("expected CameraSnapshotResult");
        };
        assert!(chunked_result.payload.is_empty());
        let transfer_id = chunked_result
            .transfer_id
            .expect("transfer_id must be set for chunked delivery");
        let chunk_count = chunked_result
            .chunk_count
            .expect("chunk_count must be set for chunked delivery");
        assert_eq!(
            chunked_result.total_bytes,
            Some(u64::try_from(raw.len()).unwrap())
        );
        assert_eq!(chunk_messages.len(), usize::try_from(chunk_count).unwrap());
        let mut reassembled = Vec::new();
        for (expected_idx, msg) in chunk_messages.into_iter().enumerate() {
            assert_eq!(msg.target, DataChannelTarget::Reliable);
            assert!(msg.permit.is_some());
            assert_eq!(msg.group, format!("snapshot:{transfer_id}"));
            let Some(proto::message::Message::CameraSnapshot(proto::CameraSnapshotMessage {
                message: Some(proto::camera_snapshot_message::Message::Chunk(chunk)),
            })) = msg.message.message
            else {
                panic!("expected CameraSnapshotChunk");
            };
            assert_eq!(chunk.transfer_id, transfer_id);
            assert_eq!(chunk.chunk_index, u32::try_from(expected_idx).unwrap());
            assert_eq!(chunk.chunk_count, chunk_count);
            reassembled.extend_from_slice(&chunk.payload);
        }
        assert_eq!(reassembled, raw);

        // Non-chunked caller must still get a valid inline JPEG <= MAX_CONTROL_SNAPSHOT_BYTES.
        let (processed_small, _) =
            encode_for_control(&sample_jpeg(640, 360), 640, MAX_CONTROL_SNAPSHOT_BYTES)
                .expect("small sample JPEG should fit control budget");
        let small = processed_small.jpeg_bytes;
        let small_len = small.len();
        assert!(small_len <= MAX_CONTROL_SNAPSHOT_BYTES);
        state.camera_snapshots.store(
            &camera.info.id,
            CachedSnapshot {
                payload: small.clone(),
                width: 640,
                height: 360,
                max_dimension: 640,
                captured_at: Instant::now(),
                captured_at_ms: 1_700_000_000_001,
            },
        );
        let (inline_ok, inline_messages) = handle_get_camera_snapshot(
            &state,
            &principal,
            proto::GetCameraSnapshot {
                source_id: camera.info.id,
                max_dimension: Some(640),
                allow_data_channel_chunking: Some(true),
            },
        )
        .expect("small snapshot should use inline fast path");
        assert!(inline_messages.is_empty());
        let control_ok::Result::CameraSnapshotResult(inline_result) = inline_ok else {
            panic!("expected inline CameraSnapshotResult");
        };
        assert_eq!(inline_result.payload, small);
        assert!(inline_result.transfer_id.is_none());
        assert!(inline_result.chunk_count.is_none());
        assert!(inline_result.total_bytes.is_none());
    }

    #[test]
    fn seed_from_jpeg_populates_ten_minute_cache_and_ignores_invalid_bytes() {
        let cache = CameraSnapshotCache::default();
        cache.seed_from_jpeg("192.0.2.142", b"not-a-jpeg");
        let now = Instant::now();
        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    now,
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_none()
        );

        let raw = sample_jpeg(1280, 720);
        cache.seed_from_jpeg("192.0.2.142", &raw);
        let seeded = cache
            .get_fresh(
                "192.0.2.142",
                DEFAULT_DASHBOARD_MAX_DIMENSION,
                Instant::now(),
                BATTERY_RPC_CACHE_FRESH_WINDOW,
                true,
            )
            .expect("seeded JPEG should populate the cache");
        assert!(seeded.width <= DEFAULT_DASHBOARD_MAX_DIMENSION);
        assert!(seeded.height <= DEFAULT_DASHBOARD_MAX_DIMENSION);
        assert!(seeded.payload.len() <= MAX_CONTROL_SNAPSHOT_BYTES);
        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    seeded.captured_at + Duration::from_secs(600),
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_some()
        );
    }

    #[test]
    fn acquire_or_join_overflow_rejects_immediately_and_leader_error_propagates() {
        let cache = CameraSnapshotCache::default();
        let mut guards = Vec::new();
        for idx in 0..MAX_IN_FLIGHT_CAMERAS {
            let AcquireOutcome::Leader(guard) = cache.acquire_or_join(&format!("cam-{idx}")) else {
                panic!("expected leader slot {idx}");
            };
            guards.push(guard);
        }
        assert!(matches!(
            cache.acquire_or_join("overflow-cam"),
            AcquireOutcome::CapacityExhausted
        ));
        assert_eq!(guards.len(), MAX_IN_FLIGHT_CAMERAS);
        drop(guards);

        let AcquireOutcome::Leader(mut leader) = cache.acquire_or_join("err-cam") else {
            panic!("expected leader");
        };
        let AcquireOutcome::Follower(signal) = cache.acquire_or_join("err-cam") else {
            panic!("expected follower");
        };
        leader.finish(Err(&ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            504,
            "timed out",
        )));
        let waited = wait_for_signal(&signal, Instant::now() + Duration::from_secs(2))
            .expect("signal should complete");
        assert_eq!(waited.unwrap_err()._http_status, 504);
    }

    #[test]
    fn get_fresh_downscales_larger_cached_resolution_and_scopes_wired_vs_battery_ttl() {
        let cache = CameraSnapshotCache::default();
        let raw = sample_jpeg(1280, 720);
        let (processed, effective_dim) =
            encode_for_control(&raw, 1280, MAX_CONTROL_SNAPSHOT_BYTES).unwrap();
        let now = Instant::now();
        cache.store(
            "192.0.2.142",
            CachedSnapshot {
                payload: processed.jpeg_bytes,
                width: processed.width,
                height: processed.height,
                max_dimension: effective_dim,
                captured_at: now,
                captured_at_ms: 1_700_000_000_000,
            },
        );
        let downscaled = cache
            .get_fresh(
                "192.0.2.142",
                320,
                now,
                BATTERY_RPC_CACHE_FRESH_WINDOW,
                false,
            )
            .expect("smaller dimension should reuse and downscale cached snapshot");
        assert!(downscaled.width <= 320);
        assert!(downscaled.height <= 320);
        assert_eq!(downscaled.max_dimension, 320);

        let state = super::super::tests::media_test_state();
        let mut wired = state.camera_entries().remove(0);
        wired.battery_uid = Some("P2P_WIRED_UID".to_owned());
        assert!(!wired.sleep_when_idle);
        assert!(!is_battery_camera(&wired));
        assert_eq!(rpc_cache_fresh_window(&wired), WIRED_RPC_CACHE_FRESH_WINDOW);
        let mut battery = wired;
        battery.sleep_when_idle = true;
        battery.battery_uid = None;
        assert!(is_battery_camera(&battery));
        assert_eq!(
            rpc_cache_fresh_window(&battery),
            BATTERY_RPC_CACHE_FRESH_WINDOW
        );
    }

    #[test]
    fn background_failure_backoff_scales_exponentially_to_cap_and_resets_on_success() {
        let cache = CameraSnapshotCache::default();
        let t0 = Instant::now();
        assert!(cache.can_attempt_background("cam-1", t0));

        cache.record_background_failure("cam-1", t0);
        assert!(!cache.can_attempt_background("cam-1", t0 + Duration::from_secs(14)));
        assert!(cache.can_attempt_background("cam-1", t0 + Duration::from_secs(15)));

        let t1 = t0 + Duration::from_secs(15);
        cache.record_background_failure("cam-1", t1);
        assert!(!cache.can_attempt_background("cam-1", t1 + Duration::from_secs(29)));
        assert!(cache.can_attempt_background("cam-1", t1 + Duration::from_secs(30)));

        let t2 = t1 + Duration::from_secs(30);
        cache.record_background_failure("cam-1", t2);
        assert!(!cache.can_attempt_background("cam-1", t2 + Duration::from_secs(59)));
        assert!(cache.can_attempt_background("cam-1", t2 + Duration::from_secs(60)));

        for _ in 0..5 {
            cache.record_background_failure("cam-1", t2);
        }
        assert!(!cache.can_attempt_background("cam-1", t2 + Duration::from_secs(299)));
        assert!(cache.can_attempt_background("cam-1", t2 + Duration::from_secs(300)));

        cache.record_background_success("cam-1");
        assert!(cache.can_attempt_background("cam-1", t2));
    }

    #[test]
    fn expired_deadline_propagates_504_and_cold_battery_prefers_recent_event_without_waking() {
        use crate::storage::metadata::{EventSource, TimelineEvent};
        let state = super::super::tests::media_test_state();
        let mut camera = state.camera_entries().remove(0);
        camera.sleep_when_idle = true;
        let past = Instant::now() - Duration::from_secs(1);
        let err = capture_frame_with_strategy(
            &state,
            &camera,
            past,
            CaptureStrategy::LiveThenEvent,
            None,
        )
        .err()
        .expect("expired deadline must fail with 504");
        assert_eq!(err._http_status, 504);

        let dir = std::env::temp_dir().join(format!("snap-event-prefer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let catalog = crate::storage::RecordingCatalog::open(&dir.join("catalog.db")).unwrap();
        let events = crate::storage::events::EventStore::new(
            catalog.handle(),
            &dir.join("thumbs"),
            1024 * 1024,
        )
        .unwrap();
        let raw = sample_jpeg(640, 360);
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let event_id = "evt-cold-battery";
        events
            .insert(TimelineEvent {
                id: event_id.to_owned(),
                revision: 1,
                camera_id: camera.info.id.clone(),
                stream: Some("main".to_owned()),
                source: EventSource::Camera,
                kind: "person".to_owned(),
                start_time_ms: now_ms - 5_000,
                end_time_ms: Some(now_ms),
                confidence: Some(0.9),
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "person".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
        events
            .save_thumbnail(&camera.info.id, event_id, &raw)
            .unwrap();
        let state = state.with_event_store(events);
        let frame = capture_frame_with_strategy(
            &state,
            &camera,
            Instant::now() + Duration::from_secs(5),
            CaptureStrategy::EventThenLive,
            None,
        )
        .expect("cold battery camera should reuse recent event still without waking");
        assert_eq!(frame.source, "latest_event");

        // Also verify publish_camera_event evicts and skips seeding when privacy is active.
        state.camera_snapshots.seed_from_jpeg(&camera.info.id, &raw);
        assert!(
            state
                .camera_snapshots
                .get_fresh(
                    &camera.info.id,
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    Instant::now(),
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_some()
        );
        state
            .privacy
            .replace_profile_overrides(std::iter::once((camera.info.id.clone(), true)).collect())
            .unwrap();
        state.publish_camera_event(&TimelineEvent {
            id: "evt-private".to_owned(),
            revision: 1,
            camera_id: camera.info.id.clone(),
            stream: Some("main".to_owned()),
            source: EventSource::Camera,
            kind: "person".to_owned(),
            start_time_ms: now_ms,
            end_time_ms: None,
            confidence: None,
            bbox: None,
            bbox_attachment_id: None,
            zone: None,
            text: None,
            payload: None,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: "person".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        });
        assert!(
            state
                .camera_snapshots
                .get_fresh(
                    &camera.info.id,
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    Instant::now(),
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_none()
        );

        drop(state);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn battery_cache_serves_clamped_entry_and_gates_background_refresh_on_recent_request() {
        use crate::storage::metadata::{EventSource, TimelineEvent};

        let cache = CameraSnapshotCache::default();
        let raw = sample_jpeg(1280, 720);
        let now = Instant::now();
        cache.store(
            "192.0.2.142",
            CachedSnapshot {
                payload: raw.clone(),
                width: 640,
                height: 360,
                max_dimension: DEFAULT_DASHBOARD_MAX_DIMENSION,
                captured_at: now,
                captured_at_ms: 1_700_000_000_000,
            },
        );
        assert!(
            cache
                .get_fresh(
                    "192.0.2.142",
                    MAX_DASHBOARD_MAX_DIMENSION,
                    now,
                    WIRED_RPC_CACHE_FRESH_WINDOW,
                    false,
                )
                .is_none(),
            "wired cameras should still miss when requesting higher max_dimension"
        );
        let battery_hit = cache
            .get_fresh(
                "192.0.2.142",
                MAX_DASHBOARD_MAX_DIMENSION,
                now,
                BATTERY_RPC_CACHE_FRESH_WINDOW,
                true,
            )
            .expect("battery camera must reuse fresh 640-clamped entry for 1280 request");
        assert_eq!(battery_hit.max_dimension, DEFAULT_DASHBOARD_MAX_DIMENSION);

        assert_eq!(
            background_refresh_strategy(false),
            CaptureStrategy::EventThenLive
        );
        assert_eq!(background_refresh_strategy(true), CaptureStrategy::LiveOnly);

        // Client request map stays bounded by MAX_CACHED_CAMERAS.
        let t0 = Instant::now();
        for index in 0..=MAX_CACHED_CAMERAS {
            cache.record_client_request(
                &format!("cam-{index}"),
                t0 + Duration::from_secs(index as u64),
            );
        }
        assert_eq!(
            cache.client_requests.lock().unwrap().len(),
            MAX_CACHED_CAMERAS
        );
        assert!(!cache.has_recent_client_request("cam-0", t0 + Duration::from_secs(1)));

        // due_battery_cameras requires BOTH an active session and a recent GetCameraSnapshot request.
        let state = super::super::tests::media_test_state();
        let mut camera = state.camera_entries().remove(0);
        camera.sleep_when_idle = true;
        state.upsert_camera(camera.clone());
        state.api_session_owners.lock().unwrap().insert(
            crate::webrtc::SessionId::from_u64(42),
            super::super::tests::local_test_session(),
        );

        assert!(
            due_battery_cameras(&state, &[]).is_empty(),
            "active session alone must not wake battery camera without recent GetCameraSnapshot"
        );

        let dir = std::env::temp_dir().join(format!("snap-cold-refresh-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let catalog = crate::storage::RecordingCatalog::open(&dir.join("catalog.db")).unwrap();
        let events = crate::storage::events::EventStore::new(
            catalog.handle(),
            &dir.join("thumbs"),
            1024 * 1024,
        )
        .unwrap();
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let event_id = "evt-cold-refresh";
        events
            .insert(TimelineEvent {
                id: event_id.to_owned(),
                revision: 1,
                camera_id: camera.info.id.clone(),
                stream: Some("main".to_owned()),
                source: EventSource::Camera,
                kind: "person".to_owned(),
                start_time_ms: now_ms - 5_000,
                end_time_ms: Some(now_ms),
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "person".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
        events
            .save_thumbnail(&camera.info.id, event_id, &raw)
            .unwrap();
        let state = state.with_event_store(events);
        state
            .camera_snapshots
            .record_client_request(&camera.info.id, Instant::now());

        let due = due_battery_cameras(&state, &[]);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].info.id, camera.info.id);

        let shutdown = Shutdown::new();
        refresh_one_battery_camera(&state, &camera, &shutdown);
        assert!(
            state
                .camera_snapshots
                .get_fresh(
                    &camera.info.id,
                    DEFAULT_DASHBOARD_MAX_DIMENSION,
                    Instant::now(),
                    BATTERY_RPC_CACHE_FRESH_WINDOW,
                    true,
                )
                .is_some(),
            "cold-start background refresh must populate cache from recent event without waking camera"
        );

        drop(state);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn homekit_snapshot_clamps_bounds_preserves_aspect_ratio_and_denies_privacy() {
        assert_eq!(
            clamp_homekit_snapshot_dimensions(16, 12),
            (HOMEKIT_SNAPSHOT_MIN_WIDTH, HOMEKIT_SNAPSHOT_MIN_HEIGHT)
        );
        assert_eq!(
            clamp_homekit_snapshot_dimensions(4_096, 2_160),
            (HOMEKIT_SNAPSHOT_MAX_WIDTH, HOMEKIT_SNAPSHOT_MAX_HEIGHT)
        );
        assert_eq!(clamp_homekit_snapshot_dimensions(640, 360), (640, 360));

        let wide_jpeg = sample_jpeg(1_920, 1_080);
        let resized = mcp_snapshot::process_snapshot_jpeg_for_bounds(
            &wide_jpeg,
            640,
            480,
            MAX_HOMEKIT_SNAPSHOT_BYTES,
        )
        .unwrap();
        assert_eq!(resized.width, 640);
        assert_eq!(resized.height, 360);
        assert!(resized.jpeg_bytes.len() <= MAX_HOMEKIT_SNAPSHOT_BYTES);

        let tall_jpeg = sample_jpeg(600, 1_200);
        let resized_tall = mcp_snapshot::process_snapshot_jpeg_for_bounds(
            &tall_jpeg,
            640,
            300,
            MAX_HOMEKIT_SNAPSHOT_BYTES,
        )
        .unwrap();
        assert_eq!(resized_tall.width, 150);
        assert_eq!(resized_tall.height, 300);

        let state = super::super::tests::media_test_state();
        let camera = state.camera_entries().remove(0);
        state
            .camera_snapshots
            .seed_from_jpeg(&camera.info.id, &wide_jpeg);

        let snapshot = capture_camera_jpeg_for_homekit(&state, &camera.info.id, 320, 240).unwrap();
        assert!(snapshot.cached);
        assert_eq!(snapshot.width, 320);
        assert_eq!(snapshot.height, 180);
        assert!(snapshot.jpeg_bytes.len() <= MAX_HOMEKIT_SNAPSHOT_BYTES);

        state
            .privacy
            .replace_profile_overrides([(camera.info.id.clone(), true)].into())
            .unwrap();
        let denied = capture_camera_jpeg_for_homekit(&state, &camera.info.id, 320, 240)
            .expect_err("active privacy must deny HomeKit snapshot");
        assert_eq!(denied._http_status, 403);
        assert!(!state.camera_snapshots.has_cached_entry(&camera.info.id));
    }

    #[test]
    fn cloud_push_event_snapshot_uses_event_store_skips_stale_battery_and_denies_privacy() {
        use crate::storage::metadata::{EventSource, TimelineEvent};

        let state = super::super::tests::media_test_state();
        let mut camera = state.camera_entries().remove(0);
        camera.sleep_when_idle = true;
        state.upsert_camera(camera.clone());

        let dir = std::env::temp_dir().join(format!("snap-cloud-push-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let catalog = crate::storage::RecordingCatalog::open(&dir.join("catalog.db")).unwrap();
        let events = crate::storage::events::EventStore::new(
            catalog.handle(),
            &dir.join("thumbs"),
            1024 * 1024,
        )
        .unwrap();
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let raw = sample_jpeg(640, 360);
        events
            .insert(TimelineEvent {
                id: "evt-current".to_owned(),
                revision: 1,
                camera_id: camera.info.id.clone(),
                stream: Some("main".to_owned()),
                source: EventSource::Camera,
                kind: "person".to_owned(),
                start_time_ms: now_ms - 1_000,
                end_time_ms: None,
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: Vec::new(),
                canonical_attachment_id: None,
                icon_key: "person".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
        events
            .save_thumbnail(&camera.info.id, "evt-current", &raw)
            .unwrap();
        let state = state.with_event_store(events);

        let captured =
            capture_event_jpeg_for_cloud_push(&state, "evt-current", &camera.info.id).unwrap();
        assert!(!captured.is_empty());
        assert!(captured.len() <= crate::notifications::cloud_e2ee::MAX_SNAPSHOT_JPEG_BYTES);
        assert!(
            capture_event_jpeg_for_cloud_push(&state, "evt-other", &camera.info.id).is_none(),
            "battery camera must not fall back to another event's thumbnail"
        );

        state.camera_snapshots.seed_from_jpeg(&camera.info.id, &raw);
        state
            .privacy
            .replace_profile_overrides([(camera.info.id.clone(), true)].into())
            .unwrap();
        assert!(
            capture_event_jpeg_for_cloud_push(&state, "evt-current", &camera.info.id).is_none()
        );
        assert!(!state.camera_snapshots.has_cached_entry(&camera.info.id));

        drop(state);
        catalog.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
