//! Single-port UDP multiplexer for concurrent WebRTC sessions.
//!
//! Demultiplexes RFC 7983 traffic on one bound UDP socket using:
//! - STUN request `USERNAME` (`<local_ufrag>:<remote_ufrag>`) to route initial checks and roaming
//! - STUN response 96-bit transaction IDs to route STUN discovery and peer connectivity replies
//! - Learned remote `SocketAddr` entries to route DTLS, SRTP, and SRTCP packets

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use keeppeek_ice_client::stun::{ATTR_USERNAME, STUN_HEADER_LEN, StunMessage, is_stun_message};
use polling::{Event as PollEvent, Events, PollMode, Poller};
use std::{
    collections::{HashMap, VecDeque},
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::JoinHandle,
};

const MUX_SOCKET_EVENT_KEY: usize = 1;
const MUX_RECV_BUFFER_BYTES: usize = 2_048;
const MAX_MUX_DATAGRAMS_PER_WAKE: usize = 512;
const MAX_SESSION_INBOUND_QUEUE: usize = 512;
const MAX_MUX_PEER_ROUTES: usize = 4_096;
const MAX_MUX_TX_ID_ROUTES: usize = 4_096;

const STUN_CLASS_MASK: u16 = 0x0110;
const STUN_CLASS_REQUEST: u16 = 0x0000;
const STUN_CLASS_INDICATION: u16 = 0x0010;
const STUN_CLASS_SUCCESS: u16 = 0x0100;
const STUN_CLASS_ERROR: u16 = 0x0110;

/// Inbound datagram delivered to one multiplexed WebRTC session.
pub struct InboundDatagram {
    pub source: SocketAddr,
    pub data: Vec<u8>,
}

struct RegisteredSession {
    tx: Sender<InboundDatagram>,
    poller: Arc<Poller>,
    ufrag: String,
}

#[derive(Default)]
struct MuxRoutes {
    sessions: HashMap<u64, RegisteredSession>,
    by_ufrag: HashMap<String, u64>,
    by_peer: HashMap<SocketAddr, u64>,
    peer_order: VecDeque<SocketAddr>,
    by_tx_id: HashMap<[u8; 12], u64>,
    tx_id_order: VecDeque<[u8; 12]>,
}

impl MuxRoutes {
    fn bind_peer(&mut self, peer: SocketAddr, session_id: u64) {
        if self.by_peer.get(&peer) == Some(&session_id) {
            return;
        }
        if self.by_peer.insert(peer, session_id).is_none() {
            self.peer_order.push_back(peer);
        }
        while self.by_peer.len() > MAX_MUX_PEER_ROUTES {
            let Some(oldest) = self.peer_order.pop_front() else {
                break;
            };
            self.by_peer.remove(&oldest);
        }
        assert!(self.by_peer.len() <= MAX_MUX_PEER_ROUTES);
    }

    fn record_tx_id(&mut self, tx_id: [u8; 12], session_id: u64) {
        if self.by_tx_id.insert(tx_id, session_id).is_none() {
            self.tx_id_order.push_back(tx_id);
        }
        while self.by_tx_id.len() > MAX_MUX_TX_ID_ROUTES {
            let Some(oldest) = self.tx_id_order.pop_front() else {
                break;
            };
            self.by_tx_id.remove(&oldest);
        }
        assert!(self.by_tx_id.len() <= MAX_MUX_TX_ID_ROUTES);
    }

    fn remove_session(&mut self, session_id: u64) {
        if let Some(removed) = self.sessions.remove(&session_id)
            && self.by_ufrag.get(&removed.ufrag) == Some(&session_id)
        {
            self.by_ufrag.remove(&removed.ufrag);
        }
        self.by_peer.retain(|_, id| *id != session_id);
        self.by_tx_id.retain(|_, id| *id != session_id);
        if self.peer_order.len() > MAX_MUX_PEER_ROUTES * 2 {
            self.peer_order
                .retain(|addr| self.by_peer.contains_key(addr));
        }
        if self.tx_id_order.len() > MAX_MUX_TX_ID_ROUTES * 2 {
            self.tx_id_order
                .retain(|tx_id| self.by_tx_id.contains_key(tx_id));
        }
    }
}

struct UdpMuxState {
    socket: UdpSocket,
    local_port: u16,
    reader_poller: Arc<Poller>,
    shutdown: AtomicBool,
    next_session_id: AtomicU64,
    routes: RwLock<MuxRoutes>,
}

/// Shared single-port UDP listener and demultiplexer for WebRTC sessions.
pub struct UdpMux {
    state: Arc<UdpMuxState>,
    reader_thread: Mutex<Option<JoinHandle<()>>>,
}

impl UdpMux {
    /// Binds one non-blocking UDP socket on `0.0.0.0:port` and starts the reader thread.
    pub fn bind(port: u16) -> std::io::Result<Arc<Self>> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
        crate::configure_webrtc_udp_socket(&socket)?;
        let local_port = socket.local_addr()?.port();
        assert!(local_port != 0);

        let reader_poller = Arc::new(Poller::new()?);
        let mode = if reader_poller.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        };
        // SAFETY: The reader thread removes `socket` from `reader_poller` before `UdpMuxState`
        // drops, and `UdpMux::drop` joins the reader thread first.
        unsafe {
            reader_poller.add_with_mode(
                &socket,
                PollEvent::readable(MUX_SOCKET_EVENT_KEY),
                mode,
            )?;
        }

        let state = Arc::new(UdpMuxState {
            socket,
            local_port,
            reader_poller,
            shutdown: AtomicBool::new(false),
            next_session_id: AtomicU64::new(1),
            routes: RwLock::new(MuxRoutes::default()),
        });

        let thread_state = Arc::clone(&state);
        let reader_thread = std::thread::Builder::new()
            .name(format!("webrtc-udp-mux-{local_port}"))
            .spawn(move || run_mux_reader(&thread_state))?;

        Ok(Arc::new(Self {
            state,
            reader_thread: Mutex::new(Some(reader_thread)),
        }))
    }

    pub fn local_port(&self) -> u16 {
        self.state.local_port
    }

    /// Registers a WebRTC session by its local ICE `ufrag` and returns a RAII socket handle.
    pub fn register_session(
        self: &Arc<Self>,
        local_ufrag: String,
        poller: Arc<Poller>,
    ) -> MuxSession {
        assert!(!local_ufrag.is_empty());
        let id = self.state.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = bounded(MAX_SESSION_INBOUND_QUEUE);
        {
            let mut routes = self
                .state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.by_ufrag.insert(local_ufrag.clone(), id);
            routes.sessions.insert(
                id,
                RegisteredSession {
                    tx,
                    poller: Arc::clone(&poller),
                    ufrag: local_ufrag,
                },
            );
        }
        MuxSession {
            id,
            mux: Arc::clone(self),
            rx,
            poller,
            last_bound_peer: Mutex::new(None),
        }
    }

    /// Stops the reader thread and releases the bound UDP port.
    pub fn shutdown(&self) {
        self.state.shutdown.store(true, Ordering::Release);
        let _ = self.state.reader_poller.notify();
        let handle = self
            .reader_thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for UdpMux {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Per-session handle over the shared [`UdpMux`] socket.
///
/// Dropping this handle removes the session from all demux tables.
pub struct MuxSession {
    id: u64,
    mux: Arc<UdpMux>,
    rx: Receiver<InboundDatagram>,
    poller: Arc<Poller>,
    last_bound_peer: Mutex<Option<SocketAddr>>,
}

impl MuxSession {
    pub fn local_port(&self) -> u16 {
        self.mux.local_port()
    }

    pub const fn poller(&self) -> &Arc<Poller> {
        &self.poller
    }

    pub fn try_recv(&self) -> Option<InboundDatagram> {
        self.rx.try_recv().ok()
    }

    pub fn is_empty(&self) -> bool {
        self.rx.is_empty()
    }

    /// Sends a WebRTC peer datagram (STUN, DTLS, SRTP, or SRTCP) through the shared socket.
    pub fn send_to(&self, bytes: &[u8], destination: SocketAddr) -> std::io::Result<usize> {
        let tx_id = extract_stun_request_tx_id(bytes);
        let needs_peer_bind = {
            let last = self
                .last_bound_peer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *last != Some(destination)
        };
        if tx_id.is_some() || needs_peer_bind {
            let mut routes = self
                .mux
                .state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(id) = tx_id {
                routes.record_tx_id(id, self.id);
            }
            routes.bind_peer(destination, self.id);
            drop(routes);
            *self
                .last_bound_peer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(destination);
        }
        self.mux.state.socket.send_to(bytes, destination)
    }

    /// Sends a STUN Binding Discovery request without binding the shared STUN server peer address.
    pub fn send_stun_discovery(
        &self,
        bytes: &[u8],
        destination: SocketAddr,
    ) -> std::io::Result<usize> {
        if let Some(tx_id) = extract_stun_request_tx_id(bytes) {
            let mut routes = self
                .mux
                .state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.record_tx_id(tx_id, self.id);
        }
        self.mux.state.socket.send_to(bytes, destination)
    }
}

impl Drop for MuxSession {
    fn drop(&mut self) {
        let mut routes = self
            .mux
            .state
            .routes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        routes.remove_session(self.id);
    }
}

/// Extracts the first `a=ice-ufrag:<value>` token from an SDP offer or answer.
pub fn extract_sdp_ice_ufrag(sdp: &str) -> Option<String> {
    sdp.lines().find_map(|line| {
        let value = line.strip_prefix("a=ice-ufrag:")?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

fn extract_stun_request_tx_id(bytes: &[u8]) -> Option<[u8; 12]> {
    if !is_stun_message(bytes) {
        return None;
    }
    let msg_type = u16::from_be_bytes([bytes[0], bytes[1]]);
    if (msg_type & STUN_CLASS_MASK) != STUN_CLASS_REQUEST {
        return None;
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&bytes[8..STUN_HEADER_LEN]);
    Some(tx_id)
}

fn run_mux_reader(state: &UdpMuxState) {
    let mut events = Events::new();
    let mut recv_buf = vec![0u8; MUX_RECV_BUFFER_BYTES];
    while !state.shutdown.load(Ordering::Acquire) {
        events.clear();
        if let Err(error) = state.reader_poller.wait(&mut events, None) {
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            tracing::warn!(%error, "WebRTC UDP mux poller wait failed");
            break;
        }
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        if events.iter().any(|event| event.key == MUX_SOCKET_EVENT_KEY) {
            drain_mux_socket(state, &mut recv_buf);
        }
    }
    let _ = state.reader_poller.delete(&state.socket);
}

fn drain_mux_socket(state: &UdpMuxState, recv_buf: &mut [u8]) {
    assert_eq!(recv_buf.len(), MUX_RECV_BUFFER_BYTES);
    let mut hit_budget = false;
    for received in 0..MAX_MUX_DATAGRAMS_PER_WAKE {
        let (len, source) = match state.socket.recv_from(recv_buf) {
            Ok(pair) => pair,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionRefused
                        | ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => {
                tracing::debug!(%error, "WebRTC UDP mux recv_from error");
                break;
            }
        };
        dispatch_datagram(state, source, &recv_buf[..len]);
        if received + 1 == MAX_MUX_DATAGRAMS_PER_WAKE {
            hit_budget = true;
        }
    }
    if !state.reader_poller.supports_level() {
        let _ = state
            .reader_poller
            .modify(&state.socket, PollEvent::readable(MUX_SOCKET_EVENT_KEY));
    } else if hit_budget {
        let _ = state.reader_poller.notify();
    }
}

fn dispatch_datagram(state: &UdpMuxState, source: SocketAddr, packet: &[u8]) {
    if packet.is_empty() {
        return;
    }
    let target = resolve_target_session(state, source, packet);
    let Some(session_id) = target else {
        return;
    };
    let delivery = {
        let routes = state
            .routes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        routes
            .sessions
            .get(&session_id)
            .map(|session| (session.tx.clone(), Arc::clone(&session.poller)))
    };
    if let Some((tx, poller)) = delivery {
        match tx.try_send(InboundDatagram {
            source,
            data: packet.to_vec(),
        }) {
            Ok(()) => {
                let _ = poller.notify();
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }
}

fn resolve_target_session(state: &UdpMuxState, source: SocketAddr, packet: &[u8]) -> Option<u64> {
    if is_stun_message(packet) {
        let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
        match msg_type & STUN_CLASS_MASK {
            STUN_CLASS_REQUEST => return route_stun_request(state, source, packet),
            STUN_CLASS_SUCCESS | STUN_CLASS_ERROR => {
                return route_stun_response(state, source, packet);
            }
            STUN_CLASS_INDICATION => {
                if let Some(id) = route_stun_request(state, source, packet) {
                    return Some(id);
                }
            }
            _ => {}
        }
    }
    let routes = state
        .routes
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    routes.by_peer.get(&source).copied()
}

fn route_stun_request(state: &UdpMuxState, source: SocketAddr, packet: &[u8]) -> Option<u64> {
    let msg = StunMessage::decode(packet).ok()?;
    let local_ufrag = msg
        .text_attr(ATTR_USERNAME)
        .map(|username| username.split(':').next().unwrap_or(username))
        .filter(|ufrag| !ufrag.is_empty());

    if let Some(ufrag) = local_ufrag {
        let session_id = {
            let routes = state
                .routes
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.by_ufrag.get(ufrag).copied()
        }?;
        // Update peer route on every valid ICE ufrag match so roaming peers rebind immediately.
        let already_bound = {
            let routes = state
                .routes
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.by_peer.get(&source) == Some(&session_id)
        };
        if !already_bound {
            let mut routes = state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if routes.sessions.contains_key(&session_id) {
                routes.bind_peer(source, session_id);
            }
        }
        return Some(session_id);
    }

    let routes = state
        .routes
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    routes.by_peer.get(&source).copied()
}

fn route_stun_response(state: &UdpMuxState, source: SocketAddr, packet: &[u8]) -> Option<u64> {
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&packet[8..STUN_HEADER_LEN]);
    let routes = state
        .routes
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    routes
        .by_tx_id
        .get(&tx_id)
        .copied()
        .or_else(|| routes.by_peer.get(&source).copied())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keeppeek_ice_client::stun::{METHOD_BINDING_REQUEST, METHOD_BINDING_SUCCESS, StunEncoder};
    use std::time::{Duration, Instant};

    fn wait_for_datagram(session: &MuxSession, timeout: Duration) -> InboundDatagram {
        let deadline = Instant::now() + timeout;
        let mut events = Events::new();
        loop {
            if let Some(dgram) = session.try_recv() {
                return dgram;
            }
            let now = Instant::now();
            assert!(now < deadline, "timed out waiting for mux datagram");
            events.clear();
            let _ = session
                .poller()
                .wait(&mut events, Some(deadline.saturating_duration_since(now)));
        }
    }

    #[test]
    fn demuxes_stun_requests_dtls_and_roaming_for_two_sessions_on_one_port() {
        let mux = UdpMux::bind(0).expect("bind ephemeral mux port");
        let mux_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), mux.local_port());

        let poller_a = Arc::new(Poller::new().expect("poller a"));
        let poller_b = Arc::new(Poller::new().expect("poller b"));
        let session_a = mux.register_session("ufragA".to_owned(), poller_a);
        let session_b = mux.register_session("ufragB".to_owned(), poller_b);

        let peer_a = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer a");
        let peer_b = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer b");
        let peer_a_roamed = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer a roamed");

        let mut req_a = StunEncoder::new(METHOD_BINDING_REQUEST, [1u8; 12]);
        req_a.add_text(ATTR_USERNAME, "ufragA:remoteA");
        peer_a
            .send_to(&req_a.finish(), mux_addr)
            .expect("send req a");

        let mut req_b = StunEncoder::new(METHOD_BINDING_REQUEST, [2u8; 12]);
        req_b.add_text(ATTR_USERNAME, "ufragB:remoteB");
        peer_b
            .send_to(&req_b.finish(), mux_addr)
            .expect("send req b");

        let got_a = wait_for_datagram(&session_a, Duration::from_secs(2));
        let got_b = wait_for_datagram(&session_b, Duration::from_secs(2));
        assert_eq!(got_a.source, peer_a.local_addr().unwrap());
        assert_eq!(got_b.source, peer_b.local_addr().unwrap());

        // Subsequent DTLS and SRTP packets route by learned peer address without STUN ufrag.
        let dtls_a = [22u8, 0xFE, 0xFD, 0xAA];
        let srtp_b = [0x80u8, 0x60, 0x00, 0x01, 0xBB];
        peer_a.send_to(&dtls_a, mux_addr).expect("send dtls a");
        peer_b.send_to(&srtp_b, mux_addr).expect("send srtp b");

        assert_eq!(
            wait_for_datagram(&session_a, Duration::from_secs(2)).data,
            dtls_a
        );
        assert_eq!(
            wait_for_datagram(&session_b, Duration::from_secs(2)).data,
            srtp_b
        );

        // Peer A roams to a new UDP port and sends a STUN Binding Request.
        let mut roam_req = StunEncoder::new(METHOD_BINDING_REQUEST, [3u8; 12]);
        roam_req.add_text(ATTR_USERNAME, "ufragA:remoteA");
        peer_a_roamed
            .send_to(&roam_req.finish(), mux_addr)
            .expect("send roam req");
        let got_roam = wait_for_datagram(&session_a, Duration::from_secs(2));
        assert_eq!(got_roam.source, peer_a_roamed.local_addr().unwrap());

        let srtp_roamed = [0x80u8, 0x60, 0x00, 0x02, 0xCC];
        peer_a_roamed
            .send_to(&srtp_roamed, mux_addr)
            .expect("send roamed srtp");
        assert_eq!(
            wait_for_datagram(&session_a, Duration::from_secs(2)).data,
            srtp_roamed
        );
    }

    #[test]
    fn demuxes_stun_discovery_responses_from_shared_stun_server_by_tx_id() {
        let mux = UdpMux::bind(0).expect("bind mux");
        let stun_server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("fake stun server");
        stun_server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let stun_addr = stun_server.local_addr().unwrap();

        let session_a = mux.register_session("ufrag1".to_owned(), Arc::new(Poller::new().unwrap()));
        let session_b = mux.register_session("ufrag2".to_owned(), Arc::new(Poller::new().unwrap()));

        let tx_a = [0x11u8; 12];
        let tx_b = [0x22u8; 12];
        let req_a = StunEncoder::new(METHOD_BINDING_REQUEST, tx_a).finish();
        let req_b = StunEncoder::new(METHOD_BINDING_REQUEST, tx_b).finish();

        session_a
            .send_stun_discovery(&req_a, stun_addr)
            .expect("send stun a");
        session_b
            .send_stun_discovery(&req_b, stun_addr)
            .expect("send stun b");

        let mut buf = [0u8; 256];
        for _ in 0..2 {
            let (len, from) = stun_server.recv_from(&mut buf).expect("recv stun req");
            let msg = StunMessage::decode(&buf[..len]).expect("decode req");
            let resp = StunEncoder::new(METHOD_BINDING_SUCCESS, msg.transaction_id).finish();
            stun_server.send_to(&resp, from).expect("send stun resp");
        }

        let got_a = wait_for_datagram(&session_a, Duration::from_secs(2));
        let got_b = wait_for_datagram(&session_b, Duration::from_secs(2));
        assert_eq!(
            StunMessage::decode(&got_a.data).unwrap().transaction_id,
            tx_a
        );
        assert_eq!(
            StunMessage::decode(&got_b.data).unwrap().transaction_id,
            tx_b
        );
    }

    #[test]
    fn drop_unregisters_session_routes() {
        let mux = UdpMux::bind(0).expect("bind mux");
        let session =
            mux.register_session("ufragDrop".to_owned(), Arc::new(Poller::new().unwrap()));
        let dummy_peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
        let req = StunEncoder::new(METHOD_BINDING_REQUEST, [9u8; 12]).finish();
        let _ = session.send_to(&req, dummy_peer);
        drop(session);

        let routes = mux
            .state
            .routes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(routes.sessions.is_empty());
        assert!(routes.by_ufrag.is_empty());
        assert!(routes.by_peer.is_empty());
        assert!(routes.by_tx_id.is_empty());
    }
}
