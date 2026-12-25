//! Shared process-wide UDP port 20005 listener for Tapo doorbell ring pulses.
//!
//! Starts at most one UDP 20005 listener per process, and only when a Tapo camera sets
//! `doorbell_listen_udp = Some(true)`. Tags emitted events and diagnostics as
//! `unauthenticated_best_effort`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{
    Arc, Mutex, OnceLock, RwLock, Weak,
    atomic::{AtomicBool, Ordering},
    mpsc::{SyncSender, TrySendError},
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, json};

use crate::camera_events::Registry;
use crate::cameras::Camera;
use crate::cameras::events::EventMode;
use crate::keeppeek::KeepPeekEvent;
use crate::shutdown::Shutdown;
use crate::storage::StorageHandle;
use crate::storage::metadata::{EventSource, TimelineEvent, event_icon};

/// Standard TP-Link Tapo unauthenticated doorbell ring UDP port.
pub const DOORBELL_UDP_PORT: u16 = 20005;

/// Explicit trust tag attached to all UDP 20005 events and diagnostics.
pub const UNTRUSTED_RING_TAG: &str = "unauthenticated_best_effort";

const MAX_DATAGRAM_BYTES: usize = 2048;
const MAX_OPTED_IN_CAMERAS: usize = 1024;
const MAX_PACKETS_PER_TICK: usize = 64;
const PER_IP_RATE_LIMIT: Duration = Duration::from_secs(2);
const SOCKET_POLL_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_TEXT_SUMMARY_BYTES: usize = 128;

const _: () = {
    assert!(DOORBELL_UDP_PORT == 20005);
    assert!(MAX_DATAGRAM_BYTES >= 256 && MAX_DATAGRAM_BYTES <= 65_535);
    assert!(MAX_OPTED_IN_CAMERAS > 0 && MAX_PACKETS_PER_TICK > 0);
};

#[derive(Clone, Debug)]
struct OptedInCamera {
    camera_id: String,
    last_ring_at: Option<Instant>,
}

static PROCESS_SHARED_20005: OnceLock<Mutex<Option<Weak<DoorbellWorker>>>> = OnceLock::new();

fn process_shared_slot() -> &'static Mutex<Option<Weak<DoorbellWorker>>> {
    PROCESS_SHARED_20005.get_or_init(|| Mutex::new(None))
}

/// Reports whether `camera` explicitly opts in to the UDP 20005 doorbell listener.
#[must_use]
pub fn is_doorbell_udp_opted_in(camera: &Camera) -> bool {
    super::is_tapo_camera(camera)
        && camera.config.events.mode != EventMode::Disabled
        && camera
            .config
            .tapo
            .as_ref()
            .is_some_and(|cfg| cfg.doorbell_listen_udp == Some(true))
}

struct DoorbellWorker {
    local_addr: SocketAddr,
    cameras: Arc<RwLock<HashMap<IpAddr, OptedInCamera>>>,
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl DoorbellWorker {
    fn shutdown_and_join(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            && handle.join().is_err()
        {
            tracing::warn!(
                trust = UNTRUSTED_RING_TAG,
                "Tapo UDP doorbell thread panicked"
            );
        }
    }
}

impl Drop for DoorbellWorker {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

/// Shared UDP doorbell listener handle that cleanly stops its socket on drop.
pub struct DoorbellListener {
    worker: Arc<DoorbellWorker>,
}

impl std::fmt::Debug for DoorbellListener {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DoorbellListener")
            .field("local_addr", &self.worker.local_addr)
            .field("opted_in_count", &self.opted_in_count())
            .finish()
    }
}

impl DoorbellListener {
    /// Binds a shared UDP doorbell listener on `bind_addr` (for tests or port `20005`).
    ///
    /// # Errors
    /// Returns an error if binding the UDP socket or spawning the listener thread fails.
    pub fn bind(
        bind_addr: SocketAddr,
        tx: SyncSender<KeepPeekEvent>,
        storage: Option<StorageHandle>,
        events: Option<Registry>,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        let worker = spawn_worker(bind_addr, tx, storage, events, shutdown)?;
        Ok(Self { worker })
    }

    /// Acquires the single process-wide UDP `20005` listener or reuses the active one.
    ///
    /// # Errors
    /// Returns an error if binding UDP port `20005` fails.
    pub fn acquire_process_shared(
        tx: SyncSender<KeepPeekEvent>,
        storage: Option<StorageHandle>,
        events: Option<Registry>,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        let mut slot = process_shared_slot()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref().and_then(Weak::upgrade)
            && !existing.stop.load(Ordering::Acquire)
        {
            return Ok(Self { worker: existing });
        }
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DOORBELL_UDP_PORT);
        let worker = spawn_worker(bind_addr, tx, storage, events, shutdown)?;
        *slot = Some(Arc::downgrade(&worker));
        Ok(Self { worker })
    }

    /// Returns the bound local socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.worker.local_addr
    }

    /// Returns the number of opted-in Tapo cameras routed by this listener.
    #[must_use]
    pub fn opted_in_count(&self) -> usize {
        self.worker
            .cameras
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Registers an opted-in Tapo camera IP with this listener.
    ///
    /// # Errors
    /// Rejects non-opted-in cameras or capacity overflow above `MAX_OPTED_IN_CAMERAS`.
    pub fn register_camera(&self, camera: &Camera) -> anyhow::Result<()> {
        anyhow::ensure!(
            is_doorbell_udp_opted_in(camera),
            "camera did not opt in to doorbell_listen_udp"
        );
        let ip = canonical_ip(camera.config.ip);
        let mut map = self
            .worker
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        anyhow::ensure!(
            map.contains_key(&ip) || map.len() < MAX_OPTED_IN_CAMERAS,
            "Tapo UDP doorbell camera registry capacity exceeded"
        );
        map.insert(
            ip,
            OptedInCamera {
                camera_id: ip.to_string(),
                last_ring_at: None,
            },
        );
        Ok(())
    }

    /// Unregisters a camera IP from this listener.
    pub fn unregister_camera(&self, ip: IpAddr) {
        let ip = canonical_ip(ip);
        self.worker
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ip);
    }

    /// Stops and joins the UDP listener thread.
    pub fn stop(self) {
        self.worker.shutdown_and_join();
    }
}

/// Manages the lifecycle of the shared UDP 20005 listener for `KeepPeekLoop`.
///
/// Starts the listener only when a camera sets `doorbell_listen_udp = Some(true)`.
/// Stops it as soon as all opted-in cameras stop or leave the inventory.
pub struct DoorbellManager {
    bind_addr: Option<SocketAddr>,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    shutdown: Shutdown,
    opted_in: HashMap<IpAddr, Camera>,
    listener: Option<DoorbellListener>,
}

impl std::fmt::Debug for DoorbellManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DoorbellManager")
            .field("opted_in_count", &self.opted_in.len())
            .field("active", &self.listener.is_some())
            .finish()
    }
}

impl DoorbellManager {
    /// Creates a dormant manager that binds UDP `20005` only upon opt-in.
    #[must_use]
    pub fn new(
        tx: SyncSender<KeepPeekEvent>,
        storage: Option<StorageHandle>,
        events: Option<Registry>,
        shutdown: Shutdown,
    ) -> Self {
        Self {
            bind_addr: None,
            tx,
            storage,
            events,
            shutdown,
            opted_in: HashMap::new(),
            listener: None,
        }
    }

    /// Overrides the bind socket address (used by deterministic loopback tests).
    pub const fn set_bind_addr(&mut self, addr: SocketAddr) {
        self.bind_addr = Some(addr);
    }

    /// Updates the event registry used for diagnostic counters.
    pub fn set_events_registry(&mut self, events: Registry) {
        self.events = Some(events);
    }

    /// Returns whether the shared UDP listener is currently running.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.listener.is_some()
    }

    /// Returns the bound local socket address when active.
    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.listener.as_ref().map(DoorbellListener::local_addr)
    }

    /// Updates registration for `camera`, starting or stopping the shared listener as needed.
    pub fn sync_camera(&mut self, camera: &Camera) {
        let ip = canonical_ip(camera.config.ip);
        if is_doorbell_udp_opted_in(camera) {
            if self.opted_in.len() >= MAX_OPTED_IN_CAMERAS && !self.opted_in.contains_key(&ip) {
                tracing::warn!(camera_ip = %ip, trust = UNTRUSTED_RING_TAG, "doorbell opt-in cap reached");
                return;
            }
            self.opted_in.insert(ip, camera.clone());
            self.ensure_started();
            if let Some(listener) = &self.listener
                && let Err(error) = listener.register_camera(camera)
            {
                tracing::warn!(camera_ip = %ip, %error, trust = UNTRUSTED_RING_TAG, "unable to register doorbell camera");
            }
        } else {
            self.remove_camera(ip);
        }
    }

    /// Removes `ip` and stops the shared listener when no opted-in cameras remain.
    pub fn remove_camera(&mut self, ip: IpAddr) {
        let ip = canonical_ip(ip);
        self.opted_in.remove(&ip);
        if let Some(listener) = &self.listener {
            listener.unregister_camera(ip);
        }
        if self.opted_in.is_empty() {
            self.stop();
        }
    }

    /// Stops the shared UDP listener if running.
    pub fn stop(&mut self) {
        if let Some(listener) = self.listener.take() {
            drop(listener);
        }
    }

    fn ensure_started(&mut self) {
        if self.listener.is_some() || self.shutdown.is_cancelled() {
            return;
        }
        let result = match self.bind_addr {
            Some(addr) => DoorbellListener::bind(
                addr,
                self.tx.clone(),
                self.storage.clone(),
                self.events.clone(),
                self.shutdown.clone(),
            ),
            None => DoorbellListener::acquire_process_shared(
                self.tx.clone(),
                self.storage.clone(),
                self.events.clone(),
                self.shutdown.clone(),
            ),
        };
        match result {
            Ok(listener) => {
                for camera in self.opted_in.values() {
                    let _ = listener.register_camera(camera);
                }
                self.listener = Some(listener);
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    port = self.bind_addr.map_or(DOORBELL_UDP_PORT, |a| a.port()),
                    trust = UNTRUSTED_RING_TAG,
                    "unable to start shared Tapo UDP doorbell listener"
                );
            }
        }
    }
}

impl Drop for DoorbellManager {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_worker(
    bind_addr: SocketAddr,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    shutdown: Shutdown,
) -> anyhow::Result<Arc<DoorbellWorker>> {
    let socket = UdpSocket::bind(bind_addr)?;
    socket.set_read_timeout(Some(SOCKET_POLL_TIMEOUT))?;
    let local_addr = socket.local_addr()?;
    let cameras = Arc::new(RwLock::new(HashMap::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let worker_cameras = Arc::clone(&cameras);
    let worker_stop = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name(format!("tapo-doorbell-{}", local_addr.port()))
        .spawn(move || {
            run_udp_loop(
                socket,
                worker_cameras,
                tx,
                storage,
                events,
                shutdown,
                worker_stop,
            );
        })?;
    tracing::info!(
        %local_addr,
        trust = UNTRUSTED_RING_TAG,
        "started shared Tapo UDP doorbell listener"
    );
    Ok(Arc::new(DoorbellWorker {
        local_addr,
        cameras,
        stop,
        handle: Mutex::new(Some(handle)),
    }))
}

struct MarkStopped<'a>(&'a AtomicBool);

impl Drop for MarkStopped<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn run_udp_loop(
    socket: UdpSocket,
    cameras: Arc<RwLock<HashMap<IpAddr, OptedInCamera>>>,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    events: Option<Registry>,
    shutdown: Shutdown,
    stop: Arc<AtomicBool>,
) {
    let _mark_stopped = MarkStopped(&stop);
    let mut buf = [0_u8; MAX_DATAGRAM_BYTES];
    while !shutdown.is_cancelled() && !stop.load(Ordering::Acquire) {
        for _ in 0..MAX_PACKETS_PER_TICK {
            if shutdown.is_cancelled() || stop.load(Ordering::Acquire) {
                return;
            }
            match socket.recv_from(&mut buf) {
                Ok((len, peer)) => {
                    if len == 0 || len > MAX_DATAGRAM_BYTES {
                        continue;
                    }
                    handle_datagram(
                        peer.ip(),
                        &buf[..len],
                        &cameras,
                        &tx,
                        storage.as_ref(),
                        events.as_ref(),
                    );
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                            | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    break;
                }
                Err(err) => {
                    tracing::warn!(%err, trust = UNTRUSTED_RING_TAG, "Tapo UDP doorbell recv failed");
                    break;
                }
            }
        }
    }
}

fn handle_datagram(
    peer_ip: IpAddr,
    payload: &[u8],
    cameras: &RwLock<HashMap<IpAddr, OptedInCamera>>,
    tx: &SyncSender<KeepPeekEvent>,
    storage: Option<&StorageHandle>,
    events: Option<&Registry>,
) {
    let source_ip = canonical_ip(peer_ip);
    let now = Instant::now();
    let camera_id = {
        let mut map = cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = map.get_mut(&source_ip) else {
            return;
        };
        if entry
            .last_ring_at
            .is_some_and(|prev| now.saturating_duration_since(prev) < PER_IP_RATE_LIMIT)
        {
            return;
        }
        entry.last_ring_at = Some(now);
        entry.camera_id.clone()
    };

    let now_ms = unix_now_ms();
    let event = build_ring_event(&camera_id, source_ip, payload, now_ms);
    let event_id = event.id.clone();
    if let Some(storage) = storage {
        storage.note_camera_event(&camera_id);
    }
    if let Some(registry) = events {
        registry.record_kind(source_ip, "doorbell_press");
        registry.update_vendor(source_ip, UNTRUSTED_RING_TAG, |ev| {
            ev.state = "observed";
            ev.notifications = ev.notifications.saturating_add(1);
        });
    }
    tracing::info!(
        camera_ip = %source_ip,
        bytes = payload.len(),
        trust = UNTRUSTED_RING_TAG,
        "accepted Tapo UDP doorbell ring pulse"
    );
    send_pulse(tx, event, &event_id, now_ms, source_ip, events);
}

fn send_pulse(
    tx: &SyncSender<KeepPeekEvent>,
    event: TimelineEvent,
    event_id: &str,
    now_ms: i64,
    source_ip: IpAddr,
    events: Option<&Registry>,
) {
    let started = KeepPeekEvent::TimelineEventStarted {
        event: Box::new(event),
    };
    let ended = KeepPeekEvent::TimelineEventEnded {
        id: event_id.to_owned(),
        end_time_ms: now_ms,
    };
    for msg in [started, ended] {
        if matches!(
            tx.try_send(msg),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_))
        ) {
            if let Some(registry) = events {
                registry.update_vendor(source_ip, UNTRUSTED_RING_TAG, |ev| {
                    ev.dropped = ev.dropped.saturating_add(1);
                });
            }
            break;
        }
    }
}

fn build_ring_event(
    camera_id: &str,
    source_ip: IpAddr,
    raw_bytes: &[u8],
    now_ms: i64,
) -> TimelineEvent {
    let icon = event_icon(Some("doorbell"), "doorbell_press");
    let mut payload = Map::new();
    payload.insert("trust".to_owned(), json!(UNTRUSTED_RING_TAG));
    payload.insert("unauthenticated_best_effort".to_owned(), json!(true));
    payload.insert("transport".to_owned(), json!("udp_20005"));
    payload.insert("source_ip".to_owned(), json!(source_ip.to_string()));
    payload.insert("packet_bytes".to_owned(), json!(raw_bytes.len()));
    if let Some(summary) = bounded_packet_summary(raw_bytes) {
        payload.insert("packet_summary".to_owned(), json!(summary));
    }
    TimelineEvent {
        id: format!("tapo-udp-ring-{}", uuid::Uuid::new_v4()),
        revision: 1,
        camera_id: camera_id.to_owned(),
        stream: None,
        source: EventSource::Camera,
        kind: "doorbell_press".to_owned(),
        start_time_ms: now_ms,
        end_time_ms: Some(now_ms),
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

fn bounded_packet_summary(raw_bytes: &[u8]) -> Option<String> {
    let slice = &raw_bytes[..raw_bytes.len().min(MAX_TEXT_SUMMARY_BYTES)];
    let text = std::str::from_utf8(slice).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    Some(
        text.chars()
            .map(|ch| {
                if ch.is_ascii_graphic() || ch == ' ' {
                    ch
                } else {
                    '?'
                }
            })
            .collect(),
    )
}

const fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

fn unix_now_ms() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}
