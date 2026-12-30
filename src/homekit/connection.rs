//! Per-accessory HAP TCP listener, encrypted session transport, and HTTP router.
//!
//! Accepts bounded concurrent HAP TCP connections, drives Pair Setup, Pair Verify,
//! Pairings administration, Accessories, Characteristics, Resource snapshots,
//! Identify, and lock-free coalesced `EVENT/1.0` notifications.

use crate::homekit::{
    media::MediaSlotManager,
    state::{HomeKitStateError, HomeKitStateStore},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hap_video::{
    http::{
        ContentType, Endpoint, MAX_BODY_BYTES, MAX_HEADER_BYTES, Method, ParseResult, Request,
        Response, Status, encode_event,
    },
    model::{
        AccessoryDatabase, CameraAccessoryConfig, CharacteristicWriteItem,
        CharacteristicWriteRequest, CharacteristicWriteResult, encode_event_body,
        encode_streaming_status_base64, encode_write_response, format_short_hap_type, hap_status,
        hap_types, iids, parse_characteristics_query,
    },
    pair_setup::{
        PairSetup, PairSetupInput, PairSetupOutput, PairSetupState, PairingStoreResult,
        busy_response,
    },
    pair_verify::{
        AccessoryIdentity, ControllerPairing, PairVerify, PairVerifyInput, PairVerifyOutput,
        PairVerifyState,
    },
    pairings::{Pairings, PairingsInput, PairingsOutput, PairingsStoreResult},
    record::{DecodeResult, RecordDecoder, RecordEncoder, SessionKeys},
};
use rand::{TryRng as _, rngs::SysRng};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{ErrorKind, Read as _, Write as _},
    net::{IpAddr, Shutdown as NetShutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Maximum simultaneous TCP connections permitted per camera accessory.
pub const MAX_CONNECTIONS_PER_ACCESSORY: usize = 8;
/// Maximum coalesced pending `EVENT/1.0` notifications per connection.
pub const MAX_EVENTS_PER_CONNECTION: usize = 64;

const HANDSHAKE_STAGE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const CONNECTION_READ_POLL_INTERVAL: Duration = Duration::from_millis(25);
const CONNECTION_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PLAIN_BUFFER_BYTES: usize = MAX_HEADER_BYTES + MAX_BODY_BYTES + 1_024;
const MAX_CIPHER_BUFFER_BYTES: usize = MAX_PLAIN_BUFFER_BYTES + 16 * 1_024;
const MAX_WRITE_ITEMS: usize = 64;
const SOCKET_READ_CHUNK_BYTES: usize = 8 * 1_024;

const _: () = {
    assert!(MAX_CONNECTIONS_PER_ACCESSORY > 0);
    assert!(MAX_EVENTS_PER_CONNECTION == 64);
    assert!(HANDSHAKE_STAGE_TIMEOUT.as_secs() == 5);
    assert!(MAX_WRITE_ITEMS > 0);
};

/// Reason `/resource` rejected or failed a snapshot request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    /// Request parameters are malformed or unsupported (`422`).
    InvalidRequest,
    /// Snapshot is unavailable, timed out, or blocked by privacy (`503`).
    Unavailable,
}

/// Callback fetching a bounded resized JPEG snapshot for `/resource`.
pub type SnapshotProvider = Arc<dyn Fn(u32, u32) -> Result<Vec<u8>, SnapshotError> + Send + Sync>;

/// Callback invoked when the accessory's paired status changes (`sf` flag).
pub type PairingsChangedCallback = Arc<dyn Fn(bool) + Send + Sync>;

#[derive(Debug, Clone, Copy)]
struct DynamicCharacteristics {
    motion_detected: bool,
    event_snapshots_active: bool,
    homekit_camera_active: bool,
    periodic_snapshots_active: bool,
}

impl Default for DynamicCharacteristics {
    fn default() -> Self {
        Self {
            motion_detected: false,
            event_snapshots_active: true,
            homekit_camera_active: true,
            periodic_snapshots_active: true,
        }
    }
}

/// Bounded 64-slot coalescing queue for outbound `EVENT/1.0` notifications.
struct CoalescingEventQueue {
    items: Mutex<VecDeque<((u64, u64), serde_json::Value)>>,
}

impl CoalescingEventQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::with_capacity(MAX_EVENTS_PER_CONNECTION)),
        }
    }

    fn push(&self, aid: u64, iid: u64, value: serde_json::Value) {
        let mut queue = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = (aid, iid);
        if let Some(existing) = queue.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = value;
            return;
        }
        if queue.len() >= MAX_EVENTS_PER_CONNECTION {
            let _ = queue.pop_front();
        }
        queue.push_back((key, value));
    }

    fn drain_all(&self) -> Vec<((u64, u64), serde_json::Value)> {
        let mut queue = self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.drain(..).collect()
    }
}

struct ConnectionHandle {
    controller_id: Option<Vec<u8>>,
    subscriptions: HashSet<(u64, u64)>,
    events: Arc<CoalescingEventQueue>,
    disconnect: Arc<AtomicBool>,
    stream_closer: Option<TcpStream>,
}

/// Shared state accessed by all TCP connections belonging to one camera accessory.
pub struct AccessoryRuntime {
    profile_identity: String,
    state_store: HomeKitStateStore,
    camera_config: RwLock<CameraAccessoryConfig>,
    cached_database: RwLock<AccessoryDatabase>,
    media: Arc<MediaSlotManager>,
    snapshot_provider: SnapshotProvider,
    on_pairings_changed: PairingsChangedCallback,
    dynamic: Mutex<DynamicCharacteristics>,
    connections: Mutex<HashMap<u64, ConnectionHandle>>,
    pair_setup_owner: Mutex<Option<u64>>,
    next_connection_id: AtomicU64,
    stopped: AtomicBool,
}

impl AccessoryRuntime {
    /// Creates a new shared runtime for one standalone camera accessory.
    ///
    /// # Errors
    /// Returns an error if the initial accessory database configuration is invalid.
    pub fn new(
        profile_identity: String,
        state_store: HomeKitStateStore,
        camera_config: CameraAccessoryConfig,
        media: Arc<MediaSlotManager>,
        snapshot_provider: SnapshotProvider,
        on_pairings_changed: PairingsChangedCallback,
    ) -> anyhow::Result<Self> {
        let database = AccessoryDatabase::standalone_camera(&camera_config)
            .map_err(|error| anyhow::anyhow!("invalid HomeKit accessory database: {error}"))?;
        Ok(Self {
            profile_identity,
            state_store,
            camera_config: RwLock::new(camera_config),
            cached_database: RwLock::new(database),
            media,
            snapshot_provider,
            on_pairings_changed,
            dynamic: Mutex::new(DynamicCharacteristics::default()),
            connections: Mutex::new(HashMap::new()),
            pair_setup_owner: Mutex::new(None),
            next_connection_id: AtomicU64::new(1),
            stopped: AtomicBool::new(false),
        })
    }

    /// Updates the camera accessory model (name, audio, or motion flags) in place.
    ///
    /// # Errors
    /// Returns an error if the new accessory configuration fails validation.
    pub fn update_camera_config(&self, next: CameraAccessoryConfig) -> anyhow::Result<String> {
        let database = AccessoryDatabase::standalone_camera(&next)
            .map_err(|error| anyhow::anyhow!("invalid HomeKit accessory database: {error}"))?;
        let fingerprint = database
            .fingerprint()
            .map_err(|error| anyhow::anyhow!("accessory database fingerprint failed: {error}"))?;
        *self
            .camera_config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        *self
            .cached_database
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = database;
        Ok(fingerprint)
    }

    /// Updates `MotionDetected` and broadcasts `EVENT/1.0` to subscribed controllers.
    pub fn set_motion_detected(&self, active: bool) {
        let enabled = self
            .camera_config
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .motion_enabled;
        if !enabled {
            return;
        }
        let changed = {
            let mut dyn_state = self
                .dynamic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if dyn_state.motion_detected == active {
                false
            } else {
                dyn_state.motion_detected = active;
                true
            }
        };
        if changed {
            self.broadcast_event(
                iids::CAMERA_AID,
                iids::MOTION_DETECTED,
                serde_json::Value::Bool(active),
                None,
            );
        }
    }

    /// Broadcasts a `StreamingStatus` update for `slot_index` (`0` or `1`).
    pub fn broadcast_streaming_status(
        &self,
        slot_index: usize,
        status: hap_video::model::StreamingStatus,
    ) {
        let iid = match slot_index {
            0 => iids::SLOT0_STREAMING_STATUS,
            1 => iids::SLOT1_STREAMING_STATUS,
            _ => return,
        };
        self.broadcast_event(
            iids::CAMERA_AID,
            iid,
            serde_json::Value::String(encode_streaming_status_base64(status)),
            None,
        );
    }

    /// Returns the number of currently active HAP TCP connections.
    #[must_use]
    pub fn active_connection_count(&self) -> usize {
        self.connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Disconnects all active TCP connections and stops all media streams.
    pub fn disconnect_all_connections(&self) {
        self.media.shutdown_all();
        let closers: Vec<(Arc<AtomicBool>, Option<TcpStream>)> = {
            let mut conns = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            conns
                .values_mut()
                .map(|entry| (Arc::clone(&entry.disconnect), entry.stream_closer.take()))
                .collect()
        };
        for (flag, stream) in closers {
            flag.store(true, Ordering::Release);
            if let Some(s) = stream {
                let _ = s.shutdown(NetShutdown::Both);
            }
        }
    }

    /// Disconnects active TCP connections matching `controller_id`, optionally keeping `except_conn_id`.
    pub fn disconnect_controller(&self, controller_id: &[u8], except_conn_id: Option<u64>) {
        let targets: Vec<(u64, Arc<AtomicBool>, Option<TcpStream>)> = {
            let mut conns = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            conns
                .iter_mut()
                .filter(|(id, entry)| {
                    except_conn_id != Some(**id)
                        && entry.controller_id.as_deref() == Some(controller_id)
                })
                .map(|(id, entry)| {
                    (
                        *id,
                        Arc::clone(&entry.disconnect),
                        entry.stream_closer.take(),
                    )
                })
                .collect()
        };
        for (conn_id, flag, stream) in targets {
            flag.store(true, Ordering::Release);
            if let Some(s) = stream {
                let _ = s.shutdown(NetShutdown::Both);
            }
            self.media.end_sessions_for_connection(conn_id);
        }
    }

    fn disconnect_all_except(&self, except_conn_id: u64) {
        let targets: Vec<(u64, Arc<AtomicBool>, Option<TcpStream>)> = {
            let mut conns = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            conns
                .iter_mut()
                .filter(|(id, _)| **id != except_conn_id)
                .map(|(id, entry)| {
                    (
                        *id,
                        Arc::clone(&entry.disconnect),
                        entry.stream_closer.take(),
                    )
                })
                .collect()
        };
        for (conn_id, flag, stream) in targets {
            flag.store(true, Ordering::Release);
            if let Some(s) = stream {
                let _ = s.shutdown(NetShutdown::Both);
            }
            self.media.end_sessions_for_connection(conn_id);
        }
    }

    /// Snapshots subscribed connection queues under a short lock and pushes outside the lock.
    fn broadcast_event(
        &self,
        aid: u64,
        iid: u64,
        value: serde_json::Value,
        exclude_conn_id: Option<u64>,
    ) {
        let targets: Vec<Arc<CoalescingEventQueue>> = {
            let conns = self
                .connections
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            conns
                .iter()
                .filter(|(id, entry)| {
                    exclude_conn_id != Some(**id)
                        && entry.controller_id.is_some()
                        && entry.subscriptions.contains(&(aid, iid))
                })
                .map(|(_, entry)| Arc::clone(&entry.events))
                .collect()
        };
        for queue in targets {
            queue.push(aid, iid, value.clone());
        }
    }

    fn register_connection(
        &self,
        stream: &TcpStream,
    ) -> Option<(u64, Arc<CoalescingEventQueue>, Arc<AtomicBool>)> {
        let mut conns = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if conns.len() >= MAX_CONNECTIONS_PER_ACCESSORY {
            return None;
        }
        let id = self.next_connection_id.fetch_add(1, Ordering::Relaxed);
        let events = Arc::new(CoalescingEventQueue::new());
        let disconnect = Arc::new(AtomicBool::new(false));
        conns.insert(
            id,
            ConnectionHandle {
                controller_id: None,
                subscriptions: HashSet::new(),
                events: Arc::clone(&events),
                disconnect: Arc::clone(&disconnect),
                stream_closer: stream.try_clone().ok(),
            },
        );
        Some((id, events, disconnect))
    }

    fn mark_verified(&self, conn_id: u64, controller_id: Vec<u8>) {
        let mut conns = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = conns.get_mut(&conn_id) {
            entry.controller_id = Some(controller_id);
        }
    }

    fn set_subscription(&self, conn_id: u64, aid: u64, iid: u64, enabled: bool) {
        let mut conns = self
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = conns.get_mut(&conn_id) {
            if enabled {
                entry.subscriptions.insert((aid, iid));
            } else {
                entry.subscriptions.remove(&(aid, iid));
            }
        }
    }

    fn is_subscribed(&self, conn_id: u64, aid: u64, iid: u64) -> bool {
        self.connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&conn_id)
            .is_some_and(|entry| entry.subscriptions.contains(&(aid, iid)))
    }

    fn unregister_connection(&self, conn_id: u64) {
        self.release_pair_setup(conn_id);
        self.connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&conn_id);
        self.media.end_sessions_for_connection(conn_id);
    }

    fn try_claim_pair_setup(&self, conn_id: u64) -> bool {
        let mut owner = self
            .pair_setup_owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        owner.map_or_else(
            || {
                *owner = Some(conn_id);
                true
            },
            |current| current == conn_id,
        )
    }

    fn release_pair_setup(&self, conn_id: u64) {
        let mut owner = self
            .pair_setup_owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *owner == Some(conn_id) {
            *owner = None;
        }
    }

    fn load_accessory_identity(&self) -> anyhow::Result<AccessoryIdentity> {
        let state = self
            .state_store
            .get_accessory(&self.profile_identity)?
            .ok_or_else(|| anyhow::anyhow!("accessory state missing"))?;
        AccessoryIdentity::new(state.accessory_id.as_bytes().to_vec(), *state.signing_seed)
            .map_err(|error| anyhow::anyhow!("invalid accessory Ed25519 identity: {error}"))
    }

    fn load_setup_credentials(&self) -> anyhow::Result<(String, u32)> {
        let state = self
            .state_store
            .get_accessory(&self.profile_identity)?
            .ok_or_else(|| anyhow::anyhow!("accessory state missing"))?;
        Ok((state.setup_code.to_string(), state.failed_pair_attempts))
    }

    fn is_paired(&self) -> bool {
        self.state_store
            .list_pairings(&self.profile_identity)
            .map(|list| !list.is_empty())
            .unwrap_or(false)
    }
}

/// Running TCP accept loop for one HomeKit camera accessory.
pub struct AccessoryTcpServer {
    local_addr: SocketAddr,
    runtime: Arc<AccessoryRuntime>,
    accept_thread: Option<JoinHandle<()>>,
}

impl AccessoryTcpServer {
    /// Binds a TCP listener on `(bind_ip, port)` and spawns its accept loop.
    ///
    /// # Errors
    /// Returns an error if the TCP socket cannot bind or the accept thread fails to start.
    pub fn start(
        bind_ip: IpAddr,
        port: u16,
        runtime: Arc<AccessoryRuntime>,
    ) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(bind_ip, port))?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let thread_runtime = Arc::clone(&runtime);
        let accept_thread = thread::Builder::new()
            .name(format!("homekit-hap-{port}"))
            .spawn(move || run_accept_loop(listener, thread_runtime))?;
        Ok(Self {
            local_addr,
            runtime,
            accept_thread: Some(accept_thread),
        })
    }

    /// Returns the actual bound TCP socket address.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops accepting new connections, closes active connections, and joins all threads.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.runtime.stopped.store(true, Ordering::Release);
        self.runtime.disconnect_all_connections();
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AccessoryTcpServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn run_accept_loop(listener: TcpListener, runtime: Arc<AccessoryRuntime>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !runtime.stopped.load(Ordering::Acquire) {
        workers.retain(|handle| !handle.is_finished());
        match listener.accept() {
            Ok((stream, _peer)) => {
                let Some((conn_id, events, disconnect)) = runtime.register_connection(&stream)
                else {
                    drop(stream);
                    continue;
                };
                let conn_runtime = Arc::clone(&runtime);
                match thread::Builder::new()
                    .name(format!("homekit-conn-{conn_id}"))
                    .spawn(move || {
                        run_connection(stream, conn_id, events, disconnect, conn_runtime);
                    }) {
                    Ok(handle) => workers.push(handle),
                    Err(_) => runtime.unregister_connection(conn_id),
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => {
                tracing::debug!(%error, "HomeKit TCP accept loop exited");
                break;
            }
        }
    }
    runtime.disconnect_all_connections();
    for worker in workers {
        let _ = worker.join();
    }
}

struct ConnectionSession<'a> {
    conn_id: u64,
    local_ip: IpAddr,
    identity: &'a AccessoryIdentity,
    runtime: Arc<AccessoryRuntime>,
    disconnect: Arc<AtomicBool>,
    encoder: Option<RecordEncoder>,
    decoder: Option<RecordDecoder>,
    verified_controller: Option<ControllerPairing>,
    pair_setup: Option<PairSetup<'a>>,
    pair_verify: Option<PairVerify<'a>>,
    last_activity: Instant,
}

impl ConnectionSession<'_> {
    const fn is_verified(&self) -> bool {
        self.encoder.is_some() && self.decoder.is_some() && self.verified_controller.is_some()
    }

    fn should_disconnect(&self) -> bool {
        self.runtime.stopped.load(Ordering::Acquire) || self.disconnect.load(Ordering::Acquire)
    }
}

struct RouteOutcome {
    response: Response,
    upgrade_session: Option<(SessionKeys, ControllerPairing)>,
    close_after_send: bool,
}

impl RouteOutcome {
    const fn plain(response: Response) -> Self {
        Self {
            response,
            upgrade_session: None,
            close_after_send: false,
        }
    }
}

fn run_connection(
    mut stream: TcpStream,
    conn_id: u64,
    events: Arc<CoalescingEventQueue>,
    disconnect: Arc<AtomicBool>,
    runtime: Arc<AccessoryRuntime>,
) {
    let Ok(identity) = runtime.load_accessory_identity() else {
        runtime.unregister_connection(conn_id);
        return;
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(CONNECTION_READ_POLL_INTERVAL));
    let _ = stream.set_write_timeout(Some(CONNECTION_WRITE_TIMEOUT));

    let local_ip = stream
        .local_addr()
        .map_or_else(|_| IpAddr::from([127, 0, 0, 1]), |addr| addr.ip());

    let mut session = ConnectionSession {
        conn_id,
        local_ip,
        identity: &identity,
        runtime: Arc::clone(&runtime),
        disconnect,
        encoder: None,
        decoder: None,
        verified_controller: None,
        pair_setup: None,
        pair_verify: None,
        last_activity: Instant::now(),
    };

    let mut cipher_buf = Vec::new();
    let mut plain_buf = Vec::new();
    let mut chunk = [0_u8; SOCKET_READ_CHUNK_BYTES];

    while !session.should_disconnect() {
        if session.is_verified() && !flush_pending_events(&mut stream, &mut session, &events) {
            break;
        }
        if !session.is_verified() && session.last_activity.elapsed() >= HANDSHAKE_STAGE_TIMEOUT {
            break;
        }

        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(len) => {
                if session.should_disconnect() {
                    break;
                }
                session.last_activity = Instant::now();
                if !ingest_socket_bytes(
                    &chunk[..len],
                    &mut session,
                    &mut cipher_buf,
                    &mut plain_buf,
                ) {
                    break;
                }
                if !process_plaintext_requests(&mut stream, &mut session, &mut plain_buf) {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }

    drop(session);
    runtime.unregister_connection(conn_id);
}

fn ingest_socket_bytes(
    bytes: &[u8],
    session: &mut ConnectionSession<'_>,
    cipher_buf: &mut Vec<u8>,
    plain_buf: &mut Vec<u8>,
) -> bool {
    let Some(decoder) = session.decoder.as_mut() else {
        if plain_buf.len().saturating_add(bytes.len()) > MAX_PLAIN_BUFFER_BYTES {
            return false;
        }
        plain_buf.extend_from_slice(bytes);
        return true;
    };

    if cipher_buf.len().saturating_add(bytes.len()) > MAX_CIPHER_BUFFER_BYTES {
        return false;
    }
    cipher_buf.extend_from_slice(bytes);

    loop {
        match decoder.decode(cipher_buf) {
            Ok(DecodeResult::NeedMore { .. }) => return true,
            Ok(DecodeResult::Decoded {
                plaintext,
                consumed,
            }) => {
                cipher_buf.drain(..consumed);
                if plain_buf.len().saturating_add(plaintext.len()) > MAX_PLAIN_BUFFER_BYTES {
                    return false;
                }
                plain_buf.extend_from_slice(&plaintext);
            }
            Err(_) => return false,
        }
    }
}

fn process_plaintext_requests(
    stream: &mut TcpStream,
    session: &mut ConnectionSession<'_>,
    plain_buf: &mut Vec<u8>,
) -> bool {
    loop {
        if session.should_disconnect() {
            return false;
        }
        match Request::parse(plain_buf) {
            Ok(ParseResult::NeedMore { .. }) => return true,
            Ok(ParseResult::Complete { request, consumed }) => {
                plain_buf.drain(..consumed);
                let outcome = route_request(session, request);
                if let Some((_, controller)) = outcome.upgrade_session.as_ref() {
                    session
                        .runtime
                        .mark_verified(session.conn_id, controller.identifier.clone());
                }
                let wire = outcome
                    .response
                    .encode_with_connection_close(outcome.close_after_send);
                if !write_hap_bytes(stream, session.encoder.as_mut(), &wire) {
                    return false;
                }
                if let Some((keys, controller)) = outcome.upgrade_session {
                    session.encoder = Some(keys.encoder());
                    session.decoder = Some(keys.decoder());
                    session.verified_controller = Some(controller);
                }
                if outcome.close_after_send {
                    return false;
                }
            }
            Err(_) => {
                let wire = Response::empty(Status::BadRequest).encode_with_connection_close(true);
                let _ = write_hap_bytes(stream, session.encoder.as_mut(), &wire);
                return false;
            }
        }
    }
}

fn flush_pending_events(
    stream: &mut TcpStream,
    session: &mut ConnectionSession<'_>,
    events: &CoalescingEventQueue,
) -> bool {
    let pending = events.drain_all();
    for ((aid, iid), value) in pending {
        let Ok(body) = encode_event_body(aid, iid, value) else {
            continue;
        };
        let frame = encode_event(&body);
        if !write_hap_bytes(stream, session.encoder.as_mut(), &frame) {
            return false;
        }
    }
    true
}

fn write_hap_bytes(
    stream: &mut TcpStream,
    encoder: Option<&mut RecordEncoder>,
    plaintext: &[u8],
) -> bool {
    let bytes = match encoder {
        Some(enc) => match enc.encode(plaintext) {
            Ok(encoded) => encoded,
            Err(_) => return false,
        },
        None => plaintext.to_vec(),
    };
    stream.write_all(&bytes).is_ok() && stream.flush().is_ok()
}

fn route_request(session: &mut ConnectionSession<'_>, request: Request) -> RouteOutcome {
    match request.endpoint {
        Endpoint::PairSetup => {
            if request.method != Method::Post {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            handle_pair_setup(session, &request.body)
        }
        Endpoint::PairVerify => {
            if request.method != Method::Post {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            handle_pair_verify(session, &request.body)
        }
        Endpoint::Identify => {
            if request.method != Method::Post {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            if !session.is_verified() && session.runtime.is_paired() {
                return RouteOutcome::plain(Response::empty(Status::BadRequest));
            }
            RouteOutcome::plain(Response::empty(Status::NoContent))
        }
        Endpoint::Pairings
        | Endpoint::Accessories
        | Endpoint::Characteristics
        | Endpoint::Resource
        | Endpoint::Prepare => {
            if !session.is_verified() {
                return RouteOutcome::plain(Response::empty(
                    Status::ConnectionAuthorizationRequired,
                ));
            }
            route_verified_request(session, request)
        }
        Endpoint::Unknown => RouteOutcome::plain(Response::empty(Status::NotFound)),
    }
}

fn route_verified_request(session: &ConnectionSession<'_>, request: Request) -> RouteOutcome {
    match request.endpoint {
        Endpoint::Pairings => {
            if request.method != Method::Post {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            handle_pairings(session, &request.body)
        }
        Endpoint::Accessories => {
            if request.method != Method::Get {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            handle_get_accessories(session)
        }
        Endpoint::Characteristics => match request.method {
            Method::Get => handle_get_characteristics(session, &request.target),
            Method::Put => handle_put_characteristics(session, &request.body),
            Method::Post => RouteOutcome::plain(Response::empty(Status::MethodNotAllowed)),
        },
        Endpoint::Resource => {
            if request.method != Method::Post {
                return RouteOutcome::plain(Response::empty(Status::MethodNotAllowed));
            }
            handle_post_resource(session, &request.body)
        }
        Endpoint::Prepare | Endpoint::Unknown => {
            RouteOutcome::plain(Response::empty(Status::NotFound))
        }
        Endpoint::PairSetup | Endpoint::PairVerify | Endpoint::Identify => {
            RouteOutcome::plain(Response::empty(Status::BadRequest))
        }
    }
}

fn handle_pair_setup(session: &mut ConnectionSession<'_>, body: &[u8]) -> RouteOutcome {
    if !session.runtime.try_claim_pair_setup(session.conn_id) {
        return RouteOutcome::plain(Response::new(
            Status::Ok,
            ContentType::PairingTlv8,
            busy_response(),
        ));
    }

    if session.pair_setup.is_none() {
        let Ok((setup_code, failed_attempts)) = session.runtime.load_setup_credentials() else {
            session.runtime.release_pair_setup(session.conn_id);
            return RouteOutcome::plain(Response::empty(Status::InternalServerError));
        };
        let already_paired = session.runtime.is_paired();
        let Ok((salt, srp_private)) = random_pair_setup_material() else {
            session.runtime.release_pair_setup(session.conn_id);
            return RouteOutcome::plain(Response::empty(Status::InternalServerError));
        };
        let Ok(machine) = PairSetup::new(
            session.identity,
            &setup_code,
            salt,
            srp_private,
            already_paired,
            failed_attempts,
        ) else {
            session.runtime.release_pair_setup(session.conn_id);
            return RouteOutcome::plain(Response::empty(Status::InternalServerError));
        };
        session.pair_setup = Some(machine);
    }

    let Some(machine) = session.pair_setup.as_mut() else {
        session.runtime.release_pair_setup(session.conn_id);
        return RouteOutcome::plain(Response::empty(Status::InternalServerError));
    };
    if machine.handle_input(PairSetupInput::Message(body)).is_err() {
        session.pair_setup = None;
        session.runtime.release_pair_setup(session.conn_id);
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    }

    let mut response_body = None;
    let mut paired_now = false;
    loop {
        match machine.poll_output() {
            PairSetupOutput::Idle => break,
            PairSetupOutput::Response(bytes) => response_body = Some(bytes),
            PairSetupOutput::StorePairing { pairing } => {
                let result = match session.runtime.state_store.add_pairing(
                    &session.runtime.profile_identity,
                    &pairing.identifier,
                    pairing.public_key,
                    true,
                ) {
                    Ok(_) => PairingStoreResult::Stored,
                    Err(HomeKitStateError::MaxPairingsReached) => PairingStoreResult::MaxPeers,
                    Err(_) => PairingStoreResult::Failed,
                };
                if machine
                    .handle_input(PairSetupInput::PairingStored(result))
                    .is_err()
                {
                    session.pair_setup = None;
                    session.runtime.release_pair_setup(session.conn_id);
                    return RouteOutcome::plain(Response::empty(Status::InternalServerError));
                }
            }
            PairSetupOutput::Paired { response, .. } => {
                response_body = Some(response);
                paired_now = true;
            }
        }
    }

    let finished = machine.state() == PairSetupState::Complete;
    let auth_failed = machine.auth_failed();
    if finished {
        session.pair_setup = None;
        session.runtime.release_pair_setup(session.conn_id);
    }
    if auth_failed {
        let _ = session
            .runtime
            .state_store
            .record_failed_pair_attempt(&session.runtime.profile_identity);
    }
    if paired_now {
        let _ = session
            .runtime
            .state_store
            .reset_failed_pair_attempts(&session.runtime.profile_identity);
        (session.runtime.on_pairings_changed)(true);
    }

    response_body.map_or_else(
        || RouteOutcome::plain(Response::empty(Status::BadRequest)),
        |bytes| RouteOutcome::plain(Response::new(Status::Ok, ContentType::PairingTlv8, bytes)),
    )
}

fn handle_pair_verify(session: &mut ConnectionSession<'_>, body: &[u8]) -> RouteOutcome {
    if session.pair_verify.is_none() {
        let Ok(ephemeral_secret) = random_32_bytes() else {
            return RouteOutcome::plain(Response::empty(Status::InternalServerError));
        };
        session.pair_verify = Some(PairVerify::new(session.identity, ephemeral_secret));
    }

    let Some(machine) = session.pair_verify.as_mut() else {
        return RouteOutcome::plain(Response::empty(Status::InternalServerError));
    };
    if machine
        .handle_input(PairVerifyInput::Message(body))
        .is_err()
    {
        session.pair_verify = None;
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    }

    let mut response_body = None;
    let mut verified_upgrade = None;
    loop {
        match machine.poll_output() {
            PairVerifyOutput::Idle => break,
            PairVerifyOutput::Response(bytes) => response_body = Some(bytes),
            PairVerifyOutput::PairingRequired { identifier } => {
                let record = session
                    .runtime
                    .state_store
                    .get_pairing(&session.runtime.profile_identity, &identifier)
                    .ok()
                    .flatten()
                    .map(|row| ControllerPairing {
                        identifier: row.controller_id,
                        public_key: row.ltpk,
                        administrator: row.is_admin,
                    });
                if machine
                    .handle_input(PairVerifyInput::Pairing(record.as_ref()))
                    .is_err()
                {
                    session.pair_verify = None;
                    return RouteOutcome::plain(Response::empty(Status::InternalServerError));
                }
            }
            PairVerifyOutput::Verified {
                response,
                session_keys,
                controller,
            } => {
                response_body = Some(response);
                verified_upgrade = Some((session_keys, controller));
            }
        }
    }

    if machine.state() == PairVerifyState::Complete {
        session.pair_verify = None;
    }

    response_body.map_or_else(
        || RouteOutcome::plain(Response::empty(Status::BadRequest)),
        |bytes| RouteOutcome {
            response: Response::new(Status::Ok, ContentType::PairingTlv8, bytes),
            upgrade_session: verified_upgrade,
            close_after_send: false,
        },
    )
}

fn handle_pairings(session: &ConnectionSession<'_>, body: &[u8]) -> RouteOutcome {
    let Some(controller) = session.verified_controller.as_ref() else {
        return RouteOutcome::plain(Response::empty(Status::ConnectionAuthorizationRequired));
    };
    let mut machine = Pairings::new(controller.administrator);
    if machine.handle_input(PairingsInput::Message(body)).is_err() {
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    }

    let mut removed_target: Option<Vec<u8>> = None;
    let mut response_body = None;
    let mut remove_all_pairings = false;

    loop {
        match machine.poll_output() {
            PairingsOutput::Idle => break,
            PairingsOutput::AddPairing { pairing } => {
                let result = match session.runtime.state_store.add_pairing(
                    &session.runtime.profile_identity,
                    &pairing.identifier,
                    pairing.public_key,
                    pairing.administrator,
                ) {
                    Ok(_) => PairingsStoreResult::Stored,
                    Err(HomeKitStateError::AuthenticationFailed) => {
                        PairingsStoreResult::AuthenticationFailed
                    }
                    Err(HomeKitStateError::MaxPairingsReached) => PairingsStoreResult::MaxPeers,
                    Err(_) => PairingsStoreResult::Failed,
                };
                if machine
                    .handle_input(PairingsInput::StoreResult(result))
                    .is_err()
                {
                    return RouteOutcome::plain(Response::empty(Status::InternalServerError));
                }
            }
            PairingsOutput::RemovePairing { identifier } => {
                let result = match session
                    .runtime
                    .state_store
                    .remove_pairing(&session.runtime.profile_identity, &identifier)
                {
                    Ok(outcome) if outcome.final_admin_removed => {
                        removed_target = Some(identifier);
                        PairingsStoreResult::RemovedFinalAdmin
                    }
                    Ok(outcome) => {
                        if outcome.removed {
                            removed_target = Some(identifier);
                        }
                        PairingsStoreResult::Stored
                    }
                    Err(_) => PairingsStoreResult::Failed,
                };
                if machine
                    .handle_input(PairingsInput::StoreResult(result))
                    .is_err()
                {
                    return RouteOutcome::plain(Response::empty(Status::InternalServerError));
                }
            }
            PairingsOutput::ListPairings => {
                let list: Vec<ControllerPairing> = session
                    .runtime
                    .state_store
                    .list_pairings(&session.runtime.profile_identity)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|row| ControllerPairing {
                        identifier: row.controller_id,
                        public_key: row.ltpk,
                        administrator: row.is_admin,
                    })
                    .collect();
                if machine
                    .handle_input(PairingsInput::PairingList(&list))
                    .is_err()
                {
                    return RouteOutcome::plain(Response::empty(Status::InternalServerError));
                }
            }
            PairingsOutput::Response {
                body,
                remove_all_pairings: cleared_all,
            } => {
                response_body = Some(body);
                remove_all_pairings = cleared_all;
            }
        }
    }

    let Some(bytes) = response_body else {
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    };

    let self_removed = removed_target
        .as_deref()
        .is_some_and(|target| target == controller.identifier.as_slice());
    let close_after_send = remove_all_pairings || self_removed;
    // Disconnect revoked peers before returning so callers see closed sessions after 200 OK.
    if remove_all_pairings {
        (session.runtime.on_pairings_changed)(false);
        session.runtime.disconnect_all_except(session.conn_id);
    } else if let Some(target) = removed_target.as_deref() {
        session
            .runtime
            .disconnect_controller(target, Some(session.conn_id));
    }

    RouteOutcome {
        response: Response::new(Status::Ok, ContentType::PairingTlv8, bytes),
        upgrade_session: None,
        close_after_send,
    }
}

fn handle_get_accessories(session: &ConnectionSession<'_>) -> RouteOutcome {
    render_live_accessories_json(&session.runtime).map_or_else(
        |_| RouteOutcome::plain(Response::empty(Status::InternalServerError)),
        |body| RouteOutcome::plain(Response::new(Status::Ok, ContentType::HapJson, body)),
    )
}

fn render_live_accessories_json(runtime: &AccessoryRuntime) -> anyhow::Result<Vec<u8>> {
    let mut root = {
        let database = runtime
            .cached_database
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        serde_json::to_value(&*database)?
    };
    let dyn_state = *runtime
        .dynamic
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(accessories) = root
        .get_mut("accessories")
        .and_then(serde_json::Value::as_array_mut)
    {
        for accessory in accessories {
            let Some(services) = accessory
                .get_mut("services")
                .and_then(serde_json::Value::as_array_mut)
            else {
                continue;
            };
            for service in services {
                let Some(characteristics) = service
                    .get_mut("characteristics")
                    .and_then(serde_json::Value::as_array_mut)
                else {
                    continue;
                };
                for characteristic in characteristics {
                    let Some(iid) = characteristic
                        .get("iid")
                        .and_then(serde_json::Value::as_u64)
                    else {
                        continue;
                    };
                    if let Some(live_value) = live_dynamic_value(&runtime.media, &dyn_state, iid)
                        && let Some(obj) = characteristic.as_object_mut()
                    {
                        obj.insert("value".to_owned(), live_value);
                    }
                }
            }
        }
    }
    Ok(serde_json::to_vec(&root)?)
}

fn live_dynamic_value(
    media: &MediaSlotManager,
    dyn_state: &DynamicCharacteristics,
    iid: u64,
) -> Option<serde_json::Value> {
    match iid {
        iids::SLOT0_STREAMING_STATUS => Some(serde_json::json!(encode_streaming_status_base64(
            media.streaming_status(0)
        ))),
        iids::SLOT1_STREAMING_STATUS => Some(serde_json::json!(encode_streaming_status_base64(
            media.streaming_status(1)
        ))),
        iids::SLOT0_SETUP_ENDPOINTS => Some(serde_json::json!(
            STANDARD.encode(media.last_setup_endpoints(0))
        )),
        iids::SLOT1_SETUP_ENDPOINTS => Some(serde_json::json!(
            STANDARD.encode(media.last_setup_endpoints(1))
        )),
        iids::SLOT0_SELECTED_RTP => Some(serde_json::json!(
            STANDARD.encode(media.last_selected_stream(0))
        )),
        iids::SLOT1_SELECTED_RTP => Some(serde_json::json!(
            STANDARD.encode(media.last_selected_stream(1))
        )),
        iids::SLOT0_ACTIVE => Some(serde_json::json!(media.active_flag(0))),
        iids::SLOT1_ACTIVE => Some(serde_json::json!(media.active_flag(1))),
        iids::MICROPHONE_MUTE => Some(serde_json::json!(media.is_microphone_muted())),
        iids::MOTION_DETECTED => Some(serde_json::json!(dyn_state.motion_detected)),
        iids::EVENT_SNAPSHOTS_ACTIVE => Some(serde_json::json!(dyn_state.event_snapshots_active)),
        iids::HOMEKIT_CAMERA_ACTIVE => Some(serde_json::json!(dyn_state.homekit_camera_active)),
        iids::PERIODIC_SNAPSHOTS_ACTIVE => {
            Some(serde_json::json!(dyn_state.periodic_snapshots_active))
        }
        _ => None,
    }
}

#[derive(Serialize)]
struct ExtendedCharacteristicReadItem {
    aid: u64,
    iid: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ev: Option<bool>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    char_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    perms: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
}

#[derive(Serialize)]
struct ExtendedReadPayload {
    characteristics: Vec<ExtendedCharacteristicReadItem>,
}

struct CharacteristicMeta {
    char_type: u32,
    perms: &'static [&'static str],
    format: &'static str,
    readable: bool,
    supports_events: bool,
}

fn handle_get_characteristics(session: &ConnectionSession<'_>, target: &str) -> RouteOutcome {
    let Ok(query) = parse_characteristics_query(target) else {
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    };
    let cfg = session
        .runtime
        .camera_config
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let dyn_state = *session
        .runtime
        .dynamic
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut items = Vec::with_capacity(query.ids.len());
    let mut has_error = false;
    for (aid, iid) in query.ids {
        let item = read_single_characteristic(
            session,
            &cfg,
            &dyn_state,
            aid,
            iid,
            query.meta,
            query.perms,
            query.include_type,
            query.ev,
        );
        if item.status.is_some_and(|code| code != hap_status::SUCCESS) {
            has_error = true;
        }
        items.push(item);
    }

    if has_error {
        for item in &mut items {
            if item.status.is_none() {
                item.status = Some(hap_status::SUCCESS);
            }
        }
    }

    let status = if has_error {
        Status::MultiStatus
    } else {
        Status::Ok
    };
    serde_json::to_vec(&ExtendedReadPayload {
        characteristics: items,
    })
    .map_or_else(
        |_| RouteOutcome::plain(Response::empty(Status::InternalServerError)),
        |body| RouteOutcome::plain(Response::new(status, ContentType::HapJson, body)),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "HAP connection worker takes explicit owned handles and per-camera callbacks"
)]
fn read_single_characteristic(
    session: &ConnectionSession<'_>,
    cfg: &CameraAccessoryConfig,
    dyn_state: &DynamicCharacteristics,
    aid: u64,
    iid: u64,
    include_meta: bool,
    include_perms: bool,
    include_type: bool,
    include_ev: bool,
) -> ExtendedCharacteristicReadItem {
    let Some(meta) = characteristic_meta(cfg, aid, iid) else {
        return ExtendedCharacteristicReadItem {
            aid,
            iid,
            value: None,
            status: Some(hap_status::RESOURCE_DOES_NOT_EXIST),
            ev: None,
            char_type: None,
            perms: None,
            format: None,
        };
    };
    if !meta.readable {
        return ExtendedCharacteristicReadItem {
            aid,
            iid,
            value: None,
            status: Some(hap_status::WRITE_ONLY),
            ev: None,
            char_type: None,
            perms: None,
            format: None,
        };
    }

    let value = read_characteristic_value(session, cfg, dyn_state, iid);
    ExtendedCharacteristicReadItem {
        aid,
        iid,
        value: Some(value),
        status: None,
        ev: include_ev.then(|| {
            meta.supports_events && session.runtime.is_subscribed(session.conn_id, aid, iid)
        }),
        char_type: include_type.then(|| format_short_hap_type(meta.char_type)),
        perms: include_perms.then(|| meta.perms.to_vec()),
        format: include_meta.then_some(meta.format),
    }
}

fn read_characteristic_value(
    session: &ConnectionSession<'_>,
    cfg: &CameraAccessoryConfig,
    dyn_state: &DynamicCharacteristics,
    iid: u64,
) -> serde_json::Value {
    if let Some(live) = live_dynamic_value(&session.runtime.media, dyn_state, iid) {
        return live;
    }
    match iid {
        iids::MANUFACTURER => serde_json::json!(cfg.information.manufacturer),
        iids::MODEL => serde_json::json!(cfg.information.model),
        iids::NAME => serde_json::json!(cfg.information.name),
        iids::SERIAL_NUMBER => serde_json::json!(cfg.information.serial_number),
        iids::FIRMWARE_REVISION => serde_json::json!(cfg.information.firmware_revision),
        iids::SLOT0_SUPPORTED_VIDEO
        | iids::SLOT0_SUPPORTED_AUDIO
        | iids::SLOT0_SUPPORTED_RTP
        | iids::SLOT1_SUPPORTED_VIDEO
        | iids::SLOT1_SUPPORTED_AUDIO
        | iids::SLOT1_SUPPORTED_RTP => static_characteristic_value(&session.runtime, iid),
        _ => serde_json::Value::Null,
    }
}

fn static_characteristic_value(runtime: &AccessoryRuntime, target_iid: u64) -> serde_json::Value {
    let Ok(bytes) = runtime
        .cached_database
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .to_json()
    else {
        return serde_json::json!("");
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return serde_json::json!("");
    };
    root["accessories"][0]["services"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|svc| svc["characteristics"].as_array())
        .flatten()
        .find(|ch| ch["iid"].as_u64() == Some(target_iid))
        .and_then(|ch| ch.get("value").cloned())
        .unwrap_or_else(|| serde_json::json!(""))
}

fn handle_put_characteristics(session: &ConnectionSession<'_>, body: &[u8]) -> RouteOutcome {
    let Ok(request) = serde_json::from_slice::<CharacteristicWriteRequest>(body) else {
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    };
    if request.characteristics.is_empty() || request.characteristics.len() > MAX_WRITE_ITEMS {
        return RouteOutcome::plain(Response::empty(Status::BadRequest));
    }
    let cfg = session
        .runtime
        .camera_config
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let mut results = Vec::with_capacity(request.characteristics.len());
    for item in request.characteristics {
        results.push(apply_characteristic_write(session, &cfg, &item));
    }

    match encode_write_response(&results) {
        Ok((Status::NoContent, None)) => RouteOutcome::plain(Response::empty(Status::NoContent)),
        Ok((status, Some(bytes))) => {
            RouteOutcome::plain(Response::new(status, ContentType::HapJson, bytes))
        }
        Ok((status, None)) => RouteOutcome::plain(Response::empty(status)),
        Err(_) => RouteOutcome::plain(Response::empty(Status::InternalServerError)),
    }
}

fn apply_characteristic_write(
    session: &ConnectionSession<'_>,
    cfg: &CameraAccessoryConfig,
    item: &CharacteristicWriteItem,
) -> CharacteristicWriteResult {
    let Some(meta) = characteristic_meta(cfg, item.aid, item.iid) else {
        return write_status(item, hap_status::RESOURCE_DOES_NOT_EXIST);
    };

    if let Some(ev) = item.ev {
        if !meta.supports_events {
            return write_status(item, hap_status::NOTIFICATION_NOT_SUPPORTED);
        }
        session
            .runtime
            .set_subscription(session.conn_id, item.aid, item.iid, ev);
    }

    let Some(value) = item.value.as_ref() else {
        return write_status(item, hap_status::SUCCESS);
    };

    if !meta.perms.contains(&"pw") {
        return write_status(item, hap_status::READ_ONLY);
    }

    write_characteristic_value(session, item, value)
}

fn write_characteristic_value(
    session: &ConnectionSession<'_>,
    item: &CharacteristicWriteItem,
    value: &serde_json::Value,
) -> CharacteristicWriteResult {
    let media = &session.runtime.media;
    match item.iid {
        iids::IDENTIFY => {
            if parse_hap_bool(value).is_some() {
                write_status(item, hap_status::SUCCESS)
            } else {
                write_status(item, hap_status::INVALID_VALUE)
            }
        }
        iids::SLOT0_SETUP_ENDPOINTS | iids::SLOT1_SETUP_ENDPOINTS => {
            let slot = usize::from(item.iid == iids::SLOT1_SETUP_ENDPOINTS);
            let Some(raw) = decode_base64_value(value) else {
                return write_status(item, hap_status::INVALID_VALUE);
            };
            media
                .handle_setup_endpoints(slot, session.conn_id, session.local_ip, &raw)
                .map_or_else(
                    |_| write_status(item, hap_status::INVALID_VALUE),
                    |resp| CharacteristicWriteResult {
                        aid: item.aid,
                        iid: item.iid,
                        status: hap_status::SUCCESS,
                        value: item
                            .r
                            .unwrap_or(false)
                            .then(|| serde_json::Value::String(STANDARD.encode(resp))),
                    },
                )
        }
        iids::SLOT0_SELECTED_RTP | iids::SLOT1_SELECTED_RTP => {
            let slot = usize::from(item.iid == iids::SLOT1_SELECTED_RTP);
            let Some(raw) = decode_base64_value(value) else {
                return write_status(item, hap_status::INVALID_VALUE);
            };
            match media.handle_selected_stream(slot, &raw) {
                Ok(()) => write_status(item, hap_status::SUCCESS),
                Err(_) => write_status(item, hap_status::INVALID_VALUE),
            }
        }
        iids::SLOT0_ACTIVE | iids::SLOT1_ACTIVE => {
            let slot = usize::from(item.iid == iids::SLOT1_ACTIVE);
            let Some(flag) = parse_hap_bool(value) else {
                return write_status(item, hap_status::INVALID_VALUE);
            };
            let numeric = u8::from(flag);
            media.set_active_flag(slot, numeric);
            session.runtime.broadcast_event(
                item.aid,
                item.iid,
                serde_json::json!(numeric),
                Some(session.conn_id),
            );
            write_status(item, hap_status::SUCCESS)
        }
        iids::MICROPHONE_MUTE => {
            let Some(muted) = parse_hap_bool(value) else {
                return write_status(item, hap_status::INVALID_VALUE);
            };
            media.set_microphone_muted(muted);
            session.runtime.broadcast_event(
                item.aid,
                item.iid,
                serde_json::Value::Bool(muted),
                Some(session.conn_id),
            );
            write_status(item, hap_status::SUCCESS)
        }
        iids::EVENT_SNAPSHOTS_ACTIVE
        | iids::HOMEKIT_CAMERA_ACTIVE
        | iids::PERIODIC_SNAPSHOTS_ACTIVE => {
            let Some(enabled) = parse_hap_bool(value) else {
                return write_status(item, hap_status::INVALID_VALUE);
            };
            {
                let mut dyn_state = session
                    .runtime
                    .dynamic
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match item.iid {
                    iids::EVENT_SNAPSHOTS_ACTIVE => dyn_state.event_snapshots_active = enabled,
                    iids::HOMEKIT_CAMERA_ACTIVE => dyn_state.homekit_camera_active = enabled,
                    iids::PERIODIC_SNAPSHOTS_ACTIVE => {
                        dyn_state.periodic_snapshots_active = enabled;
                    }
                    _ => {}
                }
            }
            session.runtime.broadcast_event(
                item.aid,
                item.iid,
                serde_json::Value::Bool(enabled),
                Some(session.conn_id),
            );
            write_status(item, hap_status::SUCCESS)
        }
        _ => write_status(item, hap_status::READ_ONLY),
    }
}

#[derive(Deserialize)]
struct ResourceRequest {
    #[serde(rename = "resource-type")]
    resource_type: String,
    #[serde(rename = "image-width")]
    image_width: u32,
    #[serde(rename = "image-height")]
    image_height: u32,
}

fn handle_post_resource(session: &ConnectionSession<'_>, body: &[u8]) -> RouteOutcome {
    let Ok(req) = serde_json::from_slice::<ResourceRequest>(body) else {
        return RouteOutcome::plain(Response::empty(Status::UnprocessableEntity));
    };
    if req.resource_type != "image" || req.image_width == 0 || req.image_height == 0 {
        return RouteOutcome::plain(Response::empty(Status::UnprocessableEntity));
    }
    match (session.runtime.snapshot_provider)(req.image_width, req.image_height) {
        Ok(jpeg) if !jpeg.is_empty() => {
            RouteOutcome::plain(Response::new(Status::Ok, ContentType::Jpeg, jpeg))
        }
        Ok(_) | Err(SnapshotError::Unavailable) => {
            RouteOutcome::plain(Response::empty(Status::ServiceUnavailable))
        }
        Err(SnapshotError::InvalidRequest) => {
            RouteOutcome::plain(Response::empty(Status::UnprocessableEntity))
        }
    }
}

fn characteristic_meta(
    cfg: &CameraAccessoryConfig,
    aid: u64,
    iid: u64,
) -> Option<CharacteristicMeta> {
    if aid != iids::CAMERA_AID {
        return None;
    }
    let (char_type, perms, format): (u32, &'static [&'static str], &'static str) = match iid {
        iids::IDENTIFY => (hap_types::CHAR_IDENTIFY, &["pw"], "bool"),
        iids::MANUFACTURER => (hap_types::CHAR_MANUFACTURER, &["pr"], "string"),
        iids::MODEL => (hap_types::CHAR_MODEL, &["pr"], "string"),
        iids::NAME => (hap_types::CHAR_NAME, &["pr"], "string"),
        iids::SERIAL_NUMBER => (hap_types::CHAR_SERIAL_NUMBER, &["pr"], "string"),
        iids::FIRMWARE_REVISION => (hap_types::CHAR_FIRMWARE_REVISION, &["pr"], "string"),
        iids::SLOT0_SUPPORTED_VIDEO | iids::SLOT1_SUPPORTED_VIDEO => (
            hap_types::CHAR_SUPPORTED_VIDEO_STREAM_CONFIGURATION,
            &["pr"],
            "tlv8",
        ),
        iids::SLOT0_SUPPORTED_AUDIO | iids::SLOT1_SUPPORTED_AUDIO => (
            hap_types::CHAR_SUPPORTED_AUDIO_STREAM_CONFIGURATION,
            &["pr"],
            "tlv8",
        ),
        iids::SLOT0_SUPPORTED_RTP | iids::SLOT1_SUPPORTED_RTP => {
            (hap_types::CHAR_SUPPORTED_RTP_CONFIGURATION, &["pr"], "tlv8")
        }
        iids::SLOT0_STREAMING_STATUS | iids::SLOT1_STREAMING_STATUS => {
            (hap_types::CHAR_STREAMING_STATUS, &["pr", "ev"], "tlv8")
        }
        iids::SLOT0_SETUP_ENDPOINTS | iids::SLOT1_SETUP_ENDPOINTS => {
            (hap_types::CHAR_SETUP_ENDPOINTS, &["pr", "pw", "wr"], "tlv8")
        }
        iids::SLOT0_SELECTED_RTP | iids::SLOT1_SELECTED_RTP => (
            hap_types::CHAR_SELECTED_RTP_STREAM_CONFIGURATION,
            &["pr", "pw"],
            "tlv8",
        ),
        iids::SLOT0_ACTIVE | iids::SLOT1_ACTIVE => {
            (hap_types::CHAR_ACTIVE, &["pr", "pw", "ev"], "uint8")
        }
        iids::MICROPHONE_MUTE if cfg.audio_enabled => {
            (hap_types::CHAR_MUTE, &["pr", "pw", "ev"], "bool")
        }
        iids::MOTION_DETECTED if cfg.motion_enabled => {
            (hap_types::CHAR_MOTION_DETECTED, &["pr", "ev"], "bool")
        }
        iids::EVENT_SNAPSHOTS_ACTIVE => (
            hap_types::CHAR_EVENT_SNAPSHOTS_ACTIVE,
            &["pr", "pw", "ev"],
            "bool",
        ),
        iids::HOMEKIT_CAMERA_ACTIVE => (
            hap_types::CHAR_HOMEKIT_CAMERA_ACTIVE,
            &["pr", "pw", "ev"],
            "bool",
        ),
        iids::PERIODIC_SNAPSHOTS_ACTIVE => (
            hap_types::CHAR_PERIODIC_SNAPSHOTS_ACTIVE,
            &["pr", "pw", "ev"],
            "bool",
        ),
        _ => return None,
    };

    Some(CharacteristicMeta {
        char_type,
        perms,
        format,
        readable: perms.contains(&"pr"),
        supports_events: perms.contains(&"ev"),
    })
}

const fn write_status(item: &CharacteristicWriteItem, status: i32) -> CharacteristicWriteResult {
    CharacteristicWriteResult {
        aid: item.aid,
        iid: item.iid,
        status,
        value: None,
    }
}

fn parse_hap_bool(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(flag) => Some(*flag),
        serde_json::Value::Number(num) => match num.as_u64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        _ => None,
    }
}

fn decode_base64_value(value: &serde_json::Value) -> Option<Vec<u8>> {
    let encoded = value.as_str()?;
    STANDARD.decode(encoded).ok()
}

fn random_pair_setup_material() -> anyhow::Result<([u8; 16], [u8; 32])> {
    let mut salt = [0_u8; 16];
    let mut srp_private = [0_u8; 32];
    SysRng
        .try_fill_bytes(&mut salt)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for SRP salt"))?;
    SysRng
        .try_fill_bytes(&mut srp_private)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for SRP secret"))?;
    Ok((salt, srp_private))
}

fn random_32_bytes() -> anyhow::Result<[u8; 32]> {
    let mut bytes = [0_u8; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalescing_event_queue_bounds_capacity_and_coalesces_duplicates() {
        let queue = CoalescingEventQueue::new();
        queue.push(1, 41, serde_json::json!(true));
        queue.push(1, 41, serde_json::json!(false));
        let drained = queue.drain_all();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0], ((1, 41), serde_json::json!(false)));

        for iid in 0..(MAX_EVENTS_PER_CONNECTION as u64 + 10) {
            queue.push(1, iid, serde_json::json!(iid));
        }
        let capped = queue.drain_all();
        assert_eq!(capped.len(), MAX_EVENTS_PER_CONNECTION);
        assert_eq!(capped[0].0, (1, 10));
    }

    #[test]
    fn get_accessories_overlays_live_motion_streaming_status_mute_and_operating_mode() {
        use crate::{
            homekit::{config::HomeKitStreamPreference, media::MediaAccessoryOptions},
            webrtc::WebRtc,
        };
        use hap_video::{
            model::{AccessoryInformation, StreamingStatus},
            tlv8::Tlv8Writer,
        };

        let dir = std::env::temp_dir().join(format!(
            "keeppeek-homekit-conn-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = HomeKitStateStore::open(&dir.join("homekit.db")).unwrap();

        let media = Arc::new(MediaSlotManager::new(
            IpAddr::from([127, 0, 0, 1]),
            WebRtc::default(),
            MediaAccessoryOptions {
                stream_preference: HomeKitStreamPreference::Auto,
                audio_enabled: true,
            },
            Arc::new(|_, _| {}),
        ));
        let runtime = Arc::new(
            AccessoryRuntime::new(
                "00000000-0000-4000-8000-000000000077".to_owned(),
                store,
                CameraAccessoryConfig {
                    information: AccessoryInformation {
                        name: "Porch".to_owned(),
                        manufacturer: "KeepPeek".to_owned(),
                        model: "TestCam".to_owned(),
                        serial_number: "SN-77".to_owned(),
                        firmware_revision: "1.0.0".to_owned(),
                    },
                    resolutions: Vec::new(),
                    audio_enabled: true,
                    motion_enabled: true,
                },
                Arc::clone(&media),
                Arc::new(|_, _| Err(SnapshotError::Unavailable)),
                Arc::new(|_| {}),
            )
            .unwrap(),
        );

        // Mutate live dynamic state: MotionDetected = true, Mute = true,
        // CameraOperatingMode flags = false, and slot 0 = InUse via SetupEndpoints.
        runtime.set_motion_detected(true);
        media.set_microphone_muted(true);
        {
            let mut dyn_state = runtime
                .dynamic
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dyn_state.homekit_camera_active = false;
        }

        let mut addr = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut addr);
            w.push_u8(1, 0);
            w.push_str(2, "127.0.0.1");
            w.push_u16(3, 50_100);
            w.push_u16(4, 50_101);
        }
        let mut srtp = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut srtp);
            w.push_u8(1, 0);
            w.push(2, &[0x11; 16]);
            w.push(3, &[0x22; 14]);
        }
        let mut setup_req = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut setup_req);
            w.push(1, &[0x55; 16]);
            w.push(3, &addr);
            w.push(4, &srtp);
            w.push(5, &srtp);
        }
        media
            .handle_setup_endpoints(0, 1, IpAddr::from([127, 0, 0, 1]), &setup_req)
            .unwrap();

        let identity = AccessoryIdentity::new(b"02:00:00:00:00:77".to_vec(), [7_u8; 32]).unwrap();
        let session = ConnectionSession {
            conn_id: 1,
            local_ip: IpAddr::from([127, 0, 0, 1]),
            identity: &identity,
            runtime: Arc::clone(&runtime),
            disconnect: Arc::new(AtomicBool::new(false)),
            encoder: None,
            decoder: None,
            verified_controller: None,
            pair_setup: None,
            pair_verify: None,
            last_activity: Instant::now(),
        };
        let outcome = handle_get_accessories(&session);
        let root: serde_json::Value = serde_json::from_slice(&outcome.response.body).unwrap();
        let find_val = |target_iid: u64| -> serde_json::Value {
            root["accessories"][0]["services"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|svc| svc["characteristics"].as_array().unwrap())
                .find(|ch| ch["iid"].as_u64() == Some(target_iid))
                .unwrap()["value"]
                .clone()
        };

        assert_eq!(find_val(iids::MOTION_DETECTED), serde_json::json!(true));
        assert_eq!(
            find_val(iids::SLOT0_STREAMING_STATUS),
            serde_json::json!(encode_streaming_status_base64(StreamingStatus::InUse))
        );
        assert_eq!(
            find_val(iids::SLOT1_STREAMING_STATUS),
            serde_json::json!(encode_streaming_status_base64(StreamingStatus::Available))
        );
        assert_eq!(find_val(iids::MICROPHONE_MUTE), serde_json::json!(true));
        assert_eq!(
            find_val(iids::HOMEKIT_CAMERA_ACTIVE),
            serde_json::json!(false)
        );

        media.shutdown_all();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hap_bool_parser_accepts_booleans_and_zero_one_integers() {
        assert_eq!(parse_hap_bool(&serde_json::json!(true)), Some(true));
        assert_eq!(parse_hap_bool(&serde_json::json!(false)), Some(false));
        assert_eq!(parse_hap_bool(&serde_json::json!(1)), Some(true));
        assert_eq!(parse_hap_bool(&serde_json::json!(0)), Some(false));
        assert_eq!(parse_hap_bool(&serde_json::json!(2)), None);
        assert_eq!(parse_hap_bool(&serde_json::json!("true")), None);
    }

    struct TempTestDir(std::path::PathBuf);

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_pairing_runtime(
        profile_id: &str,
        pairings_changed: Arc<Mutex<Vec<bool>>>,
    ) -> (TempTestDir, Arc<AccessoryRuntime>) {
        use crate::{
            homekit::{config::HomeKitStreamPreference, media::MediaAccessoryOptions},
            webrtc::WebRtc,
        };
        use hap_video::model::AccessoryInformation;

        let dir = TempTestDir(std::env::temp_dir().join(format!(
            "keeppeek-homekit-pairings-test-{}",
            uuid::Uuid::new_v4()
        )));
        std::fs::create_dir_all(&dir.0).unwrap();
        let store = HomeKitStateStore::open(&dir.0.join("homekit.db")).unwrap();
        store
            .get_or_create_accessory(profile_id, None, 50_000, 50_010, "fp-test")
            .unwrap();
        let media = Arc::new(MediaSlotManager::new(
            IpAddr::from([127, 0, 0, 1]),
            WebRtc::default(),
            MediaAccessoryOptions {
                stream_preference: HomeKitStreamPreference::Auto,
                audio_enabled: false,
            },
            Arc::new(|_, _| {}),
        ));
        let runtime = Arc::new(
            AccessoryRuntime::new(
                profile_id.to_owned(),
                store,
                CameraAccessoryConfig {
                    information: AccessoryInformation {
                        name: "Gate".to_owned(),
                        manufacturer: "KeepPeek".to_owned(),
                        model: "TestCam".to_owned(),
                        serial_number: "SN-88".to_owned(),
                        firmware_revision: "1.0.0".to_owned(),
                    },
                    resolutions: Vec::new(),
                    audio_enabled: false,
                    motion_enabled: false,
                },
                media,
                Arc::new(|_, _| Err(SnapshotError::Unavailable)),
                Arc::new(move |paired| {
                    pairings_changed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(paired);
                }),
            )
            .unwrap(),
        );
        (dir, runtime)
    }

    fn insert_tracked_conn(
        runtime: &AccessoryRuntime,
        conn_id: u64,
        controller_id: &[u8],
    ) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        runtime
            .connections
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                conn_id,
                ConnectionHandle {
                    controller_id: Some(controller_id.to_vec()),
                    subscriptions: HashSet::new(),
                    events: Arc::new(CoalescingEventQueue::new()),
                    disconnect: Arc::clone(&flag),
                    stream_closer: None,
                },
            );
        flag
    }

    fn encode_remove_pairing(controller_id: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = hap_video::tlv8::Tlv8Writer::new(&mut out);
        w.push_u8(0x06, 1);
        w.push_u8(0x00, 4);
        w.push(0x01, controller_id);
        out
    }

    #[test]
    fn remove_pairing_disconnects_target_before_returning_response() {
        let profile_id = "00000000-0000-4000-8000-000000000088";
        let pairings_changed = Arc::new(Mutex::new(Vec::new()));
        let (_dir, runtime) = test_pairing_runtime(profile_id, Arc::clone(&pairings_changed));
        let store = &runtime.state_store;
        store
            .add_pairing(profile_id, b"admin", [1; 32], true)
            .unwrap();
        store
            .add_pairing(profile_id, b"guest-a", [2; 32], false)
            .unwrap();
        store
            .add_pairing(profile_id, b"guest-b", [3; 32], false)
            .unwrap();

        let admin_disc = insert_tracked_conn(&runtime, 1, b"admin");
        let guest_a_disc = insert_tracked_conn(&runtime, 2, b"guest-a");
        let guest_b_disc = insert_tracked_conn(&runtime, 3, b"guest-b");
        let identity = AccessoryIdentity::new(b"02:00:00:00:00:88".to_vec(), [8; 32]).unwrap();
        let session = ConnectionSession {
            conn_id: 1,
            local_ip: IpAddr::from([127, 0, 0, 1]),
            identity: &identity,
            runtime: Arc::clone(&runtime),
            disconnect: Arc::clone(&admin_disc),
            encoder: None,
            decoder: None,
            verified_controller: Some(ControllerPairing {
                identifier: b"admin".to_vec(),
                public_key: [1; 32],
                administrator: true,
            }),
            pair_setup: None,
            pair_verify: None,
            last_activity: Instant::now(),
        };

        let rem_guest = handle_pairings(&session, &encode_remove_pairing(b"guest-a"));
        assert!(!rem_guest.close_after_send);
        assert!(guest_a_disc.load(Ordering::Acquire));
        assert!(!guest_b_disc.load(Ordering::Acquire));
        assert!(!admin_disc.load(Ordering::Acquire));
        assert!(pairings_changed.lock().unwrap().is_empty());

        let rem_admin = handle_pairings(&session, &encode_remove_pairing(b"admin"));
        assert!(rem_admin.close_after_send);
        assert!(guest_b_disc.load(Ordering::Acquire));
        assert!(!admin_disc.load(Ordering::Acquire));
        assert_eq!(*pairings_changed.lock().unwrap(), vec![false]);

        assert!(!session.should_disconnect());
        admin_disc.store(true, Ordering::Release);
        assert!(session.should_disconnect());
        admin_disc.store(false, Ordering::Release);
        runtime.stopped.store(true, Ordering::Release);
        assert!(session.should_disconnect());
    }
}
