//! Single-port UDP multiplexer for concurrent WebRTC sessions.
//!
//! Demultiplexes RFC 7983 traffic on one bound UDP socket using:
//! - STUN request `USERNAME` (`<local_ufrag>:<remote_ufrag>`) and `MESSAGE-INTEGRITY` to route
//!   initial checks and verified roaming
//! - STUN response 96-bit transaction IDs to route STUN discovery and peer connectivity replies
//! - Verified remote `SocketAddr` entries to route DTLS, SRTP, and SRTCP packets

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

/// Windows `WSAEMSGSIZE` when an inbound UDP datagram exceeds the receive buffer.
#[cfg(windows)]
const WSAEMSGSIZE: i32 = 10_040;

/// Inbound datagram delivered to one multiplexed WebRTC session.
pub struct InboundDatagram {
    pub source: SocketAddr,
    pub data: Vec<u8>,
}

struct RegisteredSession {
    tx: Sender<InboundDatagram>,
    poller: Arc<Poller>,
    ufrag: String,
    pwd: String,
}

#[derive(Clone, Copy)]
struct TxRoute {
    session_id: u64,
    peer_check_target: Option<SocketAddr>,
}

#[derive(Default)]
struct MuxRoutes {
    next_generation: u64,
    sessions: HashMap<u64, RegisteredSession>,
    by_ufrag: HashMap<String, u64>,
    by_peer: HashMap<SocketAddr, (u64, u64)>,
    peer_order: VecDeque<(SocketAddr, u64)>,
    by_tx_id: HashMap<[u8; 12], (TxRoute, u64)>,
    tx_id_order: VecDeque<([u8; 12], u64)>,
}

impl MuxRoutes {
    const fn next_gen(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    fn bind_peer(&mut self, peer: SocketAddr, session_id: u64) {
        if self.by_peer.get(&peer).map(|(id, _)| *id) == Some(session_id) {
            return;
        }
        let generation = self.next_gen();
        self.by_peer.insert(peer, (session_id, generation));
        self.peer_order.push_back((peer, generation));
        while self.by_peer.len() > MAX_MUX_PEER_ROUTES {
            let Some((oldest, oldest_gen)) = self.peer_order.pop_front() else {
                break;
            };
            if self.by_peer.get(&oldest).map(|(_, g)| *g) == Some(oldest_gen) {
                self.by_peer.remove(&oldest);
            }
        }
        if self.peer_order.len() > MAX_MUX_PEER_ROUTES * 2 {
            self.peer_order
                .retain(|(addr, g)| self.by_peer.get(addr).map(|(_, cur)| *cur) == Some(*g));
        }
        assert!(
            self.by_peer.len() <= MAX_MUX_PEER_ROUTES,
            "UDP mux peer route table exceeded MAX_MUX_PEER_ROUTES"
        );
    }

    fn record_tx_id(&mut self, tx_id: [u8; 12], route: TxRoute) {
        let generation = self.next_gen();
        self.by_tx_id.insert(tx_id, (route, generation));
        self.tx_id_order.push_back((tx_id, generation));
        while self.by_tx_id.len() > MAX_MUX_TX_ID_ROUTES {
            let Some((oldest, oldest_gen)) = self.tx_id_order.pop_front() else {
                break;
            };
            if self.by_tx_id.get(&oldest).map(|(_, g)| *g) == Some(oldest_gen) {
                self.by_tx_id.remove(&oldest);
            }
        }
        if self.tx_id_order.len() > MAX_MUX_TX_ID_ROUTES * 2 {
            self.tx_id_order
                .retain(|(id, g)| self.by_tx_id.get(id).map(|(_, cur)| *cur) == Some(*g));
        }
        assert!(
            self.by_tx_id.len() <= MAX_MUX_TX_ID_ROUTES,
            "UDP mux STUN transaction table exceeded MAX_MUX_TX_ID_ROUTES"
        );
    }

    fn remove_session(&mut self, session_id: u64) {
        if let Some(removed) = self.sessions.remove(&session_id)
            && self.by_ufrag.get(&removed.ufrag) == Some(&session_id)
        {
            self.by_ufrag.remove(&removed.ufrag);
        }
        self.by_peer.retain(|_, (id, _)| *id != session_id);
        self.by_tx_id
            .retain(|_, (route, _)| route.session_id != session_id);
        if self.peer_order.len() > MAX_MUX_PEER_ROUTES * 2 {
            self.peer_order
                .retain(|(addr, g)| self.by_peer.get(addr).map(|(_, cur)| *cur) == Some(*g));
        }
        if self.tx_id_order.len() > MAX_MUX_TX_ID_ROUTES * 2 {
            self.tx_id_order
                .retain(|(id, g)| self.by_tx_id.get(id).map(|(_, cur)| *cur) == Some(*g));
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
        assert!(
            local_port != 0,
            "bound UDP mux socket must have a nonzero port"
        );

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

    /// Registers a WebRTC session by its local ICE credentials and returns a RAII socket handle.
    pub fn register_session(
        self: &Arc<Self>,
        local_ufrag: String,
        local_pwd: String,
        poller: Arc<Poller>,
    ) -> MuxSession {
        assert!(
            !local_ufrag.is_empty(),
            "SDP local ICE ufrag must be nonempty"
        );
        assert!(!local_pwd.is_empty(), "SDP local ICE pwd must be nonempty");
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
                    pwd: local_pwd,
                },
            );
        }
        MuxSession {
            id,
            mux: Arc::clone(self),
            rx,
            poller,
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
        if let Some(tx_id) = extract_stun_request_tx_id(bytes) {
            // Unverified outbound STUN connectivity checks record only the transaction ID so
            // an untrusted candidate in another session cannot overwrite an active peer route.
            let mut routes = self
                .mux
                .state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            routes.record_tx_id(
                tx_id,
                TxRoute {
                    session_id: self.id,
                    peer_check_target: Some(destination),
                },
            );
        } else {
            let already_bound = {
                let routes = self
                    .mux
                    .state
                    .routes
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                routes.by_peer.get(&destination).map(|(id, _)| *id) == Some(self.id)
            };
            if !already_bound {
                let mut routes = self
                    .mux
                    .state
                    .routes
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if routes.sessions.contains_key(&self.id) {
                    routes.bind_peer(destination, self.id);
                }
            }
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
            routes.record_tx_id(
                tx_id,
                TxRoute {
                    session_id: self.id,
                    peer_check_target: None,
                },
            );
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

/// Extracts the first `(a=ice-ufrag, a=ice-pwd)` pair from an SDP offer or answer.
pub fn extract_sdp_ice_credentials(sdp: &str) -> Option<(String, String)> {
    let mut ufrag = None;
    let mut pwd = None;
    for line in sdp.lines() {
        if ufrag.is_none()
            && let Some(value) = line.strip_prefix("a=ice-ufrag:").map(str::trim)
            && !value.is_empty()
        {
            ufrag = Some(value.to_owned());
        } else if pwd.is_none()
            && let Some(value) = line.strip_prefix("a=ice-pwd:").map(str::trim)
            && !value.is_empty()
        {
            pwd = Some(value.to_owned());
        }
        if ufrag.is_some() && pwd.is_some() {
            break;
        }
    }
    Some((ufrag?, pwd?))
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

fn is_transient_udp_recv_error(error: &std::io::Error) -> bool {
    let transient_kind = matches!(
        error.kind(),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused | ErrorKind::Interrupted
    );
    #[cfg(windows)]
    {
        transient_kind || error.raw_os_error() == Some(WSAEMSGSIZE)
    }
    #[cfg(not(windows))]
    {
        transient_kind
    }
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
    assert_eq!(
        recv_buf.len(),
        MUX_RECV_BUFFER_BYTES,
        "UDP mux receive buffer length invariant violated"
    );
    let mut hit_budget = false;
    for received in 0..MAX_MUX_DATAGRAMS_PER_WAKE {
        let (len, source) = match state.socket.recv_from(recv_buf) {
            Ok(pair) => pair,
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(error) if is_transient_udp_recv_error(&error) => continue,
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
    let Some(session_id) = resolve_target_session(state, source, packet) else {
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
                return route_stun_response(state, source, packet, msg_type);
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
    routes.by_peer.get(&source).map(|(id, _)| *id)
}

fn route_stun_request(state: &UdpMuxState, source: SocketAddr, packet: &[u8]) -> Option<u64> {
    let msg = StunMessage::decode(packet).ok()?;
    let local_ufrag = msg
        .text_attr(ATTR_USERNAME)
        .map(|username| username.split(':').next().unwrap_or(username))
        .filter(|ufrag| !ufrag.is_empty());

    if let Some(ufrag) = local_ufrag {
        let (session_id, integrity_ok, already_bound) = {
            let routes = state
                .routes
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session_id = *routes.by_ufrag.get(ufrag)?;
            let session = routes.sessions.get(&session_id)?;
            let integrity_ok = msg.verify_integrity_sha1(session.pwd.as_bytes());
            let already_bound = routes.by_peer.get(&source).map(|(id, _)| *id) == Some(session_id);
            (session_id, integrity_ok, already_bound)
        };
        if integrity_ok && !already_bound {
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
    routes.by_peer.get(&source).map(|(id, _)| *id)
}

fn route_stun_response(
    state: &UdpMuxState,
    source: SocketAddr,
    packet: &[u8],
    msg_type: u16,
) -> Option<u64> {
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&packet[8..STUN_HEADER_LEN]);
    let (matched_route, peer_fallback) = {
        let routes = state
            .routes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            routes.by_tx_id.get(&tx_id).map(|(route, _)| *route),
            routes.by_peer.get(&source).map(|(id, _)| *id),
        )
    };
    if let Some(route) = matched_route {
        // Bind verified peer connectivity replies so DTLS from ICE-lite peers routes immediately,
        // without binding shared public STUN discovery servers (peer_check_target == None).
        if (msg_type & STUN_CLASS_MASK) == STUN_CLASS_SUCCESS
            && route.peer_check_target == Some(source)
        {
            let mut routes = state
                .routes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if routes.sessions.contains_key(&route.session_id) {
                routes.bind_peer(source, route.session_id);
            }
        }
        return Some(route.session_id);
    }
    peer_fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use keeppeek_ice_client::stun::{METHOD_BINDING_REQUEST, METHOD_BINDING_SUCCESS, StunEncoder};
    use std::time::{Duration, Instant};

    fn signed_binding_request(tx_id: [u8; 12], username: &str, pwd: &str) -> Vec<u8> {
        let mut req = StunEncoder::new(METHOD_BINDING_REQUEST, tx_id);
        req.add_text(ATTR_USERNAME, username);
        req.add_message_integrity_sha1(pwd.as_bytes());
        req.add_fingerprint();
        req.finish()
    }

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

        let session_a = mux.register_session(
            "ufragA".to_owned(),
            "secretPwdAAAAAAAAAAAAAAAA".to_owned(),
            Arc::new(Poller::new().expect("poller a")),
        );
        let session_b = mux.register_session(
            "ufragB".to_owned(),
            "secretPwdBBBBBBBBBBBBBBBB".to_owned(),
            Arc::new(Poller::new().expect("poller b")),
        );

        let peer_a = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer a");
        let peer_b = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer b");
        let peer_a_roamed = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("peer a roamed");

        let req_a =
            signed_binding_request([1u8; 12], "ufragA:remoteA", "secretPwdAAAAAAAAAAAAAAAA");
        peer_a.send_to(&req_a, mux_addr).expect("send req a");

        let req_b =
            signed_binding_request([2u8; 12], "ufragB:remoteB", "secretPwdBBBBBBBBBBBBBBBB");
        peer_b.send_to(&req_b, mux_addr).expect("send req b");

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

        // Peer A roams to a new UDP port and sends a verified STUN Binding Request.
        let roam_req =
            signed_binding_request([3u8; 12], "ufragA:remoteA", "secretPwdAAAAAAAAAAAAAAAA");
        peer_a_roamed
            .send_to(&roam_req, mux_addr)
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
    fn unverified_outbound_stun_and_forged_requests_cannot_hijack_active_peer_route() {
        let mux = UdpMux::bind(0).expect("bind mux");
        let mux_addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), mux.local_port());

        let session_a = mux.register_session(
            "ufragA".to_owned(),
            "secretPwdAAAAAAAAAAAAAAAA".to_owned(),
            Arc::new(Poller::new().unwrap()),
        );
        let session_b = mux.register_session(
            "ufragB".to_owned(),
            "secretPwdBBBBBBBBBBBBBBBB".to_owned(),
            Arc::new(Poller::new().unwrap()),
        );

        let peer_a = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let peer_a_addr = peer_a.local_addr().unwrap();

        // Session A establishes a verified peer binding for peer_a.
        let req_a =
            signed_binding_request([10u8; 12], "ufragA:remoteA", "secretPwdAAAAAAAAAAAAAAAA");
        peer_a.send_to(&req_a, mux_addr).unwrap();
        let _ = wait_for_datagram(&session_a, Duration::from_secs(2));

        // Session B sends an unverified outbound STUN connectivity check toward peer_a.
        let probe_b = StunEncoder::new(METHOD_BINDING_REQUEST, [11u8; 12]).finish();
        session_b.send_to(&probe_b, peer_a_addr).unwrap();

        // A forged STUN request with Session B's ufrag but wrong password also arrives from peer_a.
        let forged_b = signed_binding_request([12u8; 12], "ufragB:remoteB", "wrong-password");
        peer_a.send_to(&forged_b, mux_addr).unwrap();
        let _ = wait_for_datagram(&session_b, Duration::from_secs(2));

        // Session A must still receive peer_a's SRTP packets without hijacking.
        let srtp = [0x80u8, 0x60, 0x00, 0x09, 0xDD];
        peer_a.send_to(&srtp, mux_addr).unwrap();
        assert_eq!(
            wait_for_datagram(&session_a, Duration::from_secs(2)).data,
            srtp
        );
        assert!(session_b.try_recv().is_none());
    }

    #[test]
    fn demuxes_stun_discovery_responses_from_shared_stun_server_by_tx_id() {
        let mux = UdpMux::bind(0).expect("bind mux");
        let stun_server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("fake stun server");
        stun_server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let stun_addr = stun_server.local_addr().unwrap();

        let session_a = mux.register_session(
            "ufrag1".to_owned(),
            "pwd1111111111111111111111".to_owned(),
            Arc::new(Poller::new().unwrap()),
        );
        let session_b = mux.register_session(
            "ufrag2".to_owned(),
            "pwd2222222222222222222222".to_owned(),
            Arc::new(Poller::new().unwrap()),
        );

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
        let session = mux.register_session(
            "ufragDrop".to_owned(),
            "pwdDrop111111111111111111".to_owned(),
            Arc::new(Poller::new().unwrap()),
        );
        let dummy_peer = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 40_000);
        let req = StunEncoder::new(METHOD_BINDING_REQUEST, [9u8; 12]).finish();
        let _ = session.send_to(&req, dummy_peer);
        let _ = session.send_to(&[22u8, 0xFE, 0xFD], dummy_peer);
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
