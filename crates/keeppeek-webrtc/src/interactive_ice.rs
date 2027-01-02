//! Interactive Full-ICE + trickle-ICE + STUN/TURN runtime for optional relay sessions.
//!
//! Runs inside the existing per-session `polling::Poller` thread with zero extra threads.
//! Direct HTTP sessions (`POST /create` / `POST /delete`) continue using ICE Lite untouched.

use crate::{PolledSocket, udp_mux::MuxSession};
use keeppeek_ice_client::{
    StunDiscoveryClient, TcpFrame, TcpFramer, TurnClient, TurnConfig, TurnInputResult, TurnState,
    TurnTransport, is_channel_data, is_stun_message,
};
use polling::{Event as PollEvent, Poller};
use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::Candidate;

/// Maximum trickle ICE candidates permitted per direction in one negotiation.
pub const MAX_CANDIDATES_PER_DIRECTION: usize = 64;

/// STUN/TURN server descriptor passed to interactive Full-ICE sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

/// Validates a STUN/TURN URI and blocks private/loopback/link-local targets unless tests opt in.
pub fn validate_turn_uri_ssrf(
    uri: &str,
    allow_private_for_tests: bool,
) -> anyhow::Result<SocketAddr> {
    validate_ice_uri_ssrf(uri, allow_private_for_tests, false)
}

fn validate_ice_uri_ssrf(
    uri: &str,
    allow_private_for_tests: bool,
    prefer_ipv4: bool,
) -> anyhow::Result<SocketAddr> {
    let trimmed = uri.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (scheme_len, default_port) = if lower.starts_with("turns:") {
        (6, 5349u16)
    } else if lower.starts_with("turn:") || lower.starts_with("stun:") {
        (5, 3478u16)
    } else {
        anyhow::bail!("unsupported ICE URI scheme");
    };
    let rest = &trimmed[scheme_len..];
    let host_port = rest.split('?').next().unwrap_or(rest).trim();
    let addr = if let Ok(ip) = host_port.parse::<IpAddr>() {
        SocketAddr::new(ip, default_port)
    } else if let Ok(sock) = host_port.parse::<SocketAddr>() {
        sock
    } else {
        let (host, port) = if let Some((h, p)) = host_port.rsplit_once(':')
            && let Ok(parsed_port) = p.parse::<u16>()
        {
            (h.trim_matches(|c| c == '[' || c == ']'), parsed_port)
        } else {
            (
                host_port.trim_matches(|c| c == '[' || c == ']'),
                default_port,
            )
        };
        let resolved: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
        let chosen = if prefer_ipv4 {
            resolved.iter().copied().find(SocketAddr::is_ipv4)
        } else {
            None
        }
        .or_else(|| resolved.first().copied());
        chosen.ok_or_else(|| anyhow::anyhow!("ICE server host did not resolve"))?
    };
    if !allow_private_for_tests && is_disallowed_relay_ip(addr.ip()) {
        anyhow::bail!("ICE server IP {} is blocked by SSRF guard", addr.ip());
    }
    Ok(addr)
}

#[must_use]
fn is_disallowed_relay_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_relay_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || v6.is_unique_local()
        }
    }
}

/// Poller key for the optional non-blocking TURN TCP socket.
pub const TURN_TCP_EVENT_KEY: usize = 2;

/// Poller key for the optional per-session non-blocking TURN UDP socket.
pub const TURN_UDP_EVENT_KEY: usize = 3;

/// Maximum buffered bytes in the TURN TCP write queue before dropping RTP packets.
pub const TURN_TCP_TX_CAP_BYTES: usize = 256 * 1024;

/// Maximum MTU configured for interactive relayed sessions to leave headroom for TURN framing.
pub const INTERACTIVE_ICE_MTU: usize = 1180;

const TURN_TCP_READ_BUF_BYTES: usize = 8 * 1024;
const TURN_UDP_READ_BUF_BYTES: usize = 2_048;
const MAX_TURN_UDP_DATAGRAMS_PER_WAKE: usize = 256;
const MAX_STUN_CLIENTS: usize = 4;

/// Transport mode selected for an API WebRTC session.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTransport {
    DirectUdp,
    InteractiveIce,
}

/// Callback invoked as local host, `srflx`, and `relay` candidates are gathered.
///
/// `None` signals end-of-candidates (`ice_end`).
pub type IceCandidateSink = Arc<dyn Fn(Option<Candidate>) + Send + Sync>;

struct QueuedTcpChunk {
    bytes: Vec<u8>,
    offset: usize,
    is_rtp_droppable: bool,
}

/// Bounded non-blocking TCP write ring prioritizing DTLS/STUN/TURN control over RTP.
pub struct BoundedTcpTxRing {
    queue: VecDeque<QueuedTcpChunk>,
    queued_bytes: usize,
    cap_bytes: usize,
}

impl BoundedTcpTxRing {
    pub(crate) const fn new(cap_bytes: usize) -> Self {
        Self {
            queue: VecDeque::new(),
            queued_bytes: 0,
            cap_bytes,
        }
    }

    pub(crate) fn push(&mut self, bytes: Vec<u8>, is_rtp_droppable: bool) -> bool {
        if bytes.is_empty() {
            return true;
        }
        if bytes.len() > self.cap_bytes {
            return false;
        }
        while self.queued_bytes + bytes.len() > self.cap_bytes {
            let Some(pos) = self.queue.iter().position(|c| c.is_rtp_droppable) else {
                return false;
            };
            if let Some(dropped) = self.queue.remove(pos) {
                self.queued_bytes = self
                    .queued_bytes
                    .saturating_sub(dropped.bytes.len() - dropped.offset);
            }
        }
        self.queued_bytes += bytes.len();
        self.queue.push_back(QueuedTcpChunk {
            bytes,
            offset: 0,
            is_rtp_droppable,
        });
        true
    }

    pub(crate) fn flush(&mut self, stream: &mut TcpStream) -> std::io::Result<bool> {
        while let Some(front) = self.queue.front_mut() {
            match stream.write(&front.bytes[front.offset..]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        ErrorKind::WriteZero,
                        "TURN TCP socket closed during write",
                    ));
                }
                Ok(n) => {
                    front.offset += n;
                    self.queued_bytes = self.queued_bytes.saturating_sub(n);
                    if front.offset >= front.bytes.len() {
                        self.queue.pop_front();
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::NotConnected) => {
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    #[cfg(test)]
    pub(crate) const fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }
}

/// Returns true for likely RTP/SRTP packets (`0x80..=0xBF`) that may be dropped under backpressure.
/// Preserves STUN (`0x00..=0x3F`), `ChannelData` carrying DTLS (`20..=25`), and TURN control.
#[must_use]
pub fn is_droppable_rtp_payload(payload: &[u8]) -> bool {
    payload.first().is_some_and(|&b| (0x80..=0xBF).contains(&b))
}

fn is_droppable_turn_frame(frame: &[u8]) -> bool {
    if let Some(&first) = frame.first() {
        if is_channel_data(first) && frame.len() > 4 {
            return is_droppable_rtp_payload(&frame[4..]);
        }
        if is_stun_message(frame) {
            return false;
        }
    }
    false
}

/// Per-session state driving STUN discovery, TURN-UDP, and TURN-TCP allocations.
pub struct InteractiveIceRuntime {
    local_base_addr: SocketAddr,
    known_srflx: Option<SocketAddr>,
    sink: IceCandidateSink,
    stun_clients: Vec<StunDiscoveryClient>,
    turn_udp: Option<TurnClient>,
    turn_udp_socket: Option<PolledSocket>,
    turn_udp_read_buf: Vec<u8>,
    turn_tcp: Option<TurnClient>,
    turn_tcp_stream: Option<TcpStream>,
    turn_tcp_poller: Arc<Poller>,
    turn_tcp_framer: TcpFramer,
    turn_tcp_tx: BoundedTcpTxRing,
    turn_tcp_read_buf: Vec<u8>,
    emitted_srflx: bool,
    emitted_relay_udp: bool,
    emitted_relay_tcp: bool,
    end_emitted: bool,
    started_at: Instant,
}

impl Drop for InteractiveIceRuntime {
    fn drop(&mut self) {
        if let Some(stream) = self.turn_tcp_stream.take() {
            let _ = self.turn_tcp_poller.delete(&stream);
        }
        // `PolledSocket::drop` deregisters `turn_udp_socket` automatically.
    }
}

impl InteractiveIceRuntime {
    /// Initializes STUN/TURN clients from `ice_servers` after SSRF validation.
    pub(crate) fn new(
        local_base_addr: SocketAddr,
        known_srflx: Option<SocketAddr>,
        ice_servers: &[IceServerConfig],
        sink: IceCandidateSink,
        allow_private_for_tests: bool,
        poller: &Arc<Poller>,
        now: Instant,
    ) -> Self {
        let mut stun_clients = Vec::new();
        let mut turn_udp = None;
        let mut turn_udp_socket = None;
        let mut turn_tcp = None;
        let mut turn_tcp_stream = None;

        for server in ice_servers {
            for raw_url in &server.urls {
                let lower = raw_url.trim().to_ascii_lowercase();
                let is_stun = lower.starts_with("stun:");
                // UdpMux is IPv4-only, so resolve STUN discovery hosts to IPv4 when available.
                let Ok(addr) = validate_ice_uri_ssrf(raw_url, allow_private_for_tests, is_stun)
                else {
                    tracing::warn!(uri = %raw_url, "rejected ICE server URI by SSRF guard");
                    continue;
                };
                if is_stun && addr.is_ipv4() && stun_clients.len() < MAX_STUN_CLIENTS {
                    let mut tx_id = [0u8; 12];
                    rand::fill(&mut tx_id);
                    let mut client = StunDiscoveryClient::new(addr, tx_id);
                    client.start(now);
                    stun_clients.push(client);
                } else if lower.starts_with("turn:") {
                    let (Some(user), Some(pass)) = (&server.username, &server.credential) else {
                        continue;
                    };
                    let wants_tcp = lower.contains("transport=tcp");
                    if wants_tcp && turn_tcp.is_none() {
                        if let Ok(stream) = connect_nonblocking_turn_tcp(addr) {
                            // SAFETY: `InteractiveIceRuntime` owns `turn_tcp_stream` and deletes
                            // it from `turn_tcp_poller` in `shutdown()` or `Drop` before drop.
                            let _ =
                                unsafe { poller.add(&stream, PollEvent::all(TURN_TCP_EVENT_KEY)) };
                            let mut seed = [0u8; 4];
                            rand::fill(&mut seed);
                            let mut client = TurnClient::new(
                                TurnConfig {
                                    server_addr: addr,
                                    transport: TurnTransport::Tcp,
                                    username: user.clone(),
                                    password: pass.clone(),
                                    allow_sha256: true,
                                },
                                seed,
                            );
                            client.start(now);
                            turn_tcp = Some(client);
                            turn_tcp_stream = Some(stream);
                        }
                    } else if !wants_tcp && turn_udp.is_none() {
                        // TURN allocates per client 5-tuple (RFC 8656), so each session needs
                        // its own ephemeral UDP socket instead of sharing the muxed port.
                        if let Ok(polled) = bind_turn_udp_socket(addr, Arc::clone(poller)) {
                            let mut seed = [0u8; 4];
                            rand::fill(&mut seed);
                            let mut client = TurnClient::new(
                                TurnConfig {
                                    server_addr: addr,
                                    transport: TurnTransport::Udp,
                                    username: user.clone(),
                                    password: pass.clone(),
                                    allow_sha256: true,
                                },
                                seed,
                            );
                            client.start(now);
                            turn_udp = Some(client);
                            turn_udp_socket = Some(polled);
                        }
                    }
                }
            }
        }

        let turn_udp_read_buf = if turn_udp_socket.is_some() {
            vec![0u8; TURN_UDP_READ_BUF_BYTES]
        } else {
            Vec::new()
        };

        Self {
            local_base_addr,
            known_srflx,
            sink,
            stun_clients,
            turn_udp,
            turn_udp_socket,
            turn_udp_read_buf,
            turn_tcp,
            turn_tcp_stream,
            turn_tcp_poller: Arc::clone(poller),
            turn_tcp_framer: TcpFramer::new(),
            turn_tcp_tx: BoundedTcpTxRing::new(TURN_TCP_TX_CAP_BYTES),
            turn_tcp_read_buf: vec![0u8; TURN_TCP_READ_BUF_BYTES],
            emitted_srflx: false,
            emitted_relay_udp: false,
            emitted_relay_tcp: false,
            end_emitted: false,
            started_at: now,
        }
    }

    /// Emits queued STUN and TURN-UDP datagrams and flushes TURN-TCP frames.
    pub(crate) fn flush_outputs(&mut self, mux: &MuxSession, poller: &Poller) {
        for client in &mut self.stun_clients {
            while let Some(out) = client.poll_output() {
                let _ = mux.send_stun_discovery(&out.data, out.destination);
            }
        }
        if let (Some(turn), Some(sock)) = (&mut self.turn_udp, &self.turn_udp_socket) {
            while let Some(out) = turn.poll_output() {
                let _ = sock.socket().send_to(&out.data, out.destination);
            }
        }
        if let Some(turn) = &mut self.turn_tcp {
            while let Some(out) = turn.poll_output() {
                let droppable = is_droppable_turn_frame(&out.data);
                let _ = self.turn_tcp_tx.push(out.data, droppable);
            }
        }
        self.flush_tcp_tx(poller);
    }

    /// Routes an outbound `str0m` packet via TURN-UDP or TURN-TCP if `source` matches a relay address.
    /// Returns `true` when consumed by a TURN allocation.
    pub(crate) fn try_send_relayed(
        &mut self,
        source: SocketAddr,
        destination: SocketAddr,
        payload: &[u8],
        poller: &Poller,
        now: Instant,
    ) -> bool {
        if let (Some(turn), Some(sock)) = (&mut self.turn_udp, &self.turn_udp_socket)
            && turn.relay_addr() == Some(source)
        {
            if turn.send_to_peer(now, destination, payload).is_ok() {
                while let Some(out) = turn.poll_output() {
                    let _ = sock.socket().send_to(&out.data, out.destination);
                }
            }
            return true;
        }
        if let Some(turn) = &mut self.turn_tcp
            && turn.relay_addr() == Some(source)
        {
            if turn.send_to_peer(now, destination, payload).is_ok() {
                while let Some(out) = turn.poll_output() {
                    let droppable = is_droppable_turn_frame(&out.data);
                    let _ = self.turn_tcp_tx.push(out.data, droppable);
                }
                self.flush_tcp_tx(poller);
            }
            return true;
        }
        false
    }

    /// Handles STUN discovery responses arriving on the shared multiplexed UDP socket.
    ///
    /// Returns `true` when consumed by a STUN discovery client.
    pub(crate) fn handle_stun_packet(&mut self, packet: &[u8], rtc: &mut str0m::Rtc) -> bool {
        if !is_stun_message(packet) {
            return false;
        }
        for stun in &mut self.stun_clients {
            if stun.handle_packet(packet) {
                if let Some(mapped) = stun.mapped_address()
                    && !self.emitted_srflx
                {
                    self.emitted_srflx = true;
                    if self.known_srflx != Some(mapped)
                        && let Ok(cand) =
                            Candidate::server_reflexive(mapped, self.local_base_addr, "udp")
                    {
                        let _ = rtc.add_local_candidate(cand.clone());
                        (self.sink)(Some(cand));
                    }
                }
                return true;
            }
        }
        false
    }

    /// Drains readable datagrams from the per-session TURN UDP socket and returns peer packets.
    pub(crate) fn handle_turn_udp_event(
        &mut self,
        rtc: &mut str0m::Rtc,
        poller: &Poller,
        now: Instant,
    ) -> Vec<(SocketAddr, SocketAddr, Vec<u8>)> {
        let mut peer_packets = Vec::new();
        let (Some(turn), Some(sock)) = (&mut self.turn_udp, &self.turn_udp_socket) else {
            return peer_packets;
        };
        assert_eq!(
            self.turn_udp_read_buf.len(),
            TURN_UDP_READ_BUF_BYTES,
            "TURN UDP receive buffer length invariant violated"
        );
        for _ in 0..MAX_TURN_UDP_DATAGRAMS_PER_WAKE {
            let len = match sock.socket().recv_from(&mut self.turn_udp_read_buf) {
                Ok((len, _)) => len,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if is_transient_turn_udp_error(&error) => continue,
                Err(error) => {
                    tracing::debug!(%error, "TURN UDP read failed");
                    break;
                }
            };
            let packet = &self.turn_udp_read_buf[..len];
            let relay_opt = turn.relay_addr();
            match turn.handle_packet(now, packet) {
                TurnInputResult::Allocated { relay_addr, .. } => {
                    if !self.emitted_relay_udp {
                        self.emitted_relay_udp = true;
                        if let Ok(cand) =
                            Candidate::relayed(relay_addr, self.local_base_addr, "udp")
                        {
                            let _ = rtc.add_local_candidate(cand.clone());
                            (self.sink)(Some(cand));
                        }
                    }
                }
                TurnInputResult::Data { peer, payload } => {
                    let dest = relay_opt.unwrap_or(self.local_base_addr);
                    peer_packets.push((peer, dest, payload));
                }
                TurnInputResult::NotTurn => {}
                _ => {}
            }
        }
        while let Some(out) = turn.poll_output() {
            let _ = sock.socket().send_to(&out.data, out.destination);
        }
        if !poller.supports_level() {
            let _ = poller.modify(sock.socket(), PollEvent::readable(TURN_UDP_EVENT_KEY));
        }
        peer_packets
    }

    /// Drains readable bytes from the TURN TCP socket and returns unwrapped peer packets.
    pub(crate) fn handle_tcp_event(
        &mut self,
        rtc: &mut str0m::Rtc,
        poller: &Poller,
        now: Instant,
    ) -> Vec<(SocketAddr, SocketAddr, Vec<u8>)> {
        let mut peer_packets = Vec::new();
        self.flush_tcp_tx(poller);
        let Some(stream) = self.turn_tcp_stream.as_mut() else {
            return peer_packets;
        };
        loop {
            match stream.read(&mut self.turn_tcp_read_buf) {
                Ok(0) => {
                    let _ = poller.delete(stream);
                    self.turn_tcp_stream = None;
                    break;
                }
                Ok(n) => {
                    if self
                        .turn_tcp_framer
                        .push(&self.turn_tcp_read_buf[..n])
                        .is_err()
                    {
                        let _ = poller.delete(stream);
                        self.turn_tcp_stream = None;
                        break;
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::NotConnected) => {
                    break;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "TURN TCP read failed");
                    let _ = poller.delete(stream);
                    self.turn_tcp_stream = None;
                    break;
                }
            }
        }
        while let Ok(Some(frame)) = self.turn_tcp_framer.next_frame() {
            let raw = match frame {
                TcpFrame::Stun(bytes) => bytes,
                TcpFrame::ChannelData { channel, payload } => {
                    let mut out = Vec::with_capacity(4 + payload.len());
                    out.extend_from_slice(&channel.to_be_bytes());
                    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                    out.extend_from_slice(&payload);
                    out
                }
            };
            if let Some(turn) = &mut self.turn_tcp {
                let relay_opt = turn.relay_addr();
                match turn.handle_packet(now, &raw) {
                    TurnInputResult::Allocated { relay_addr, .. } => {
                        if !self.emitted_relay_tcp {
                            self.emitted_relay_tcp = true;
                            if let Ok(cand) =
                                Candidate::relayed(relay_addr, self.local_base_addr, "udp")
                            {
                                let _ = rtc.add_local_candidate(cand.clone());
                                (self.sink)(Some(cand));
                            }
                        }
                    }
                    TurnInputResult::Data { peer, payload } => {
                        let dest = relay_opt.unwrap_or(self.local_base_addr);
                        peer_packets.push((peer, dest, payload));
                    }
                    _ => {}
                }
            }
        }
        if let Some(stream) = &self.turn_tcp_stream {
            let interest = if self.turn_tcp_tx.is_empty() {
                PollEvent::readable(TURN_TCP_EVENT_KEY)
            } else {
                PollEvent::all(TURN_TCP_EVENT_KEY)
            };
            let _ = poller.modify(stream, interest);
        }
        peer_packets
    }

    /// Advances STUN/TURN timers and emits `ice_end` once gathering completes or times out.
    pub(crate) fn handle_timeout(&mut self, mux: &MuxSession, poller: &Poller, now: Instant) {
        for stun in &mut self.stun_clients {
            stun.handle_timeout(now);
        }
        if let Some(turn) = &mut self.turn_udp {
            turn.handle_timeout(now);
        }
        if let Some(turn) = &mut self.turn_tcp {
            turn.handle_timeout(now);
        }
        self.flush_outputs(mux, poller);
        if !self.end_emitted && self.is_gathering_done(now) {
            self.end_emitted = true;
            (self.sink)(None);
        }
    }

    /// Earliest timer deadline across STUN and TURN clients.
    pub(crate) fn next_timeout(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for stun in &self.stun_clients {
            if let Some(t) = stun.poll_timeout() {
                earliest = Some(earliest.map_or(t, |e| e.min(t)));
            }
        }
        if let Some(turn) = &self.turn_udp
            && let Some(t) = turn.poll_timeout()
        {
            earliest = Some(earliest.map_or(t, |e| e.min(t)));
        }
        if let Some(turn) = &self.turn_tcp
            && let Some(t) = turn.poll_timeout()
        {
            earliest = Some(earliest.map_or(t, |e| e.min(t)));
        }
        if !self.end_emitted {
            let gather_cap = self.started_at + Duration::from_secs(3);
            earliest = Some(earliest.map_or(gather_cap, |e| e.min(gather_cap)));
        }
        earliest
    }

    /// Sends `Refresh(0)` for active TURN allocations during session shutdown.
    pub(crate) fn shutdown(&mut self, poller: &Poller, now: Instant) {
        if let (Some(turn), Some(sock)) = (&mut self.turn_udp, self.turn_udp_socket.take()) {
            turn.close(now);
            while let Some(out) = turn.poll_output() {
                let _ = sock.socket().send_to(&out.data, out.destination);
            }
            let _ = sock.delete();
        }
        if let Some(turn) = &mut self.turn_tcp {
            turn.close(now);
            while let Some(out) = turn.poll_output() {
                let _ = self.turn_tcp_tx.push(out.data, false);
            }
            self.flush_tcp_tx(poller);
            if let Some(stream) = self.turn_tcp_stream.take() {
                let _ = poller.delete(&stream);
            }
        }
    }

    fn is_gathering_done(&self, now: Instant) -> bool {
        if now.saturating_duration_since(self.started_at) >= Duration::from_secs(3) {
            return true;
        }
        let stun_done = self
            .stun_clients
            .iter()
            .all(|s| !matches!(s.state(), keeppeek_ice_client::StunDiscoveryState::Pending));
        let udp_done = self
            .turn_udp
            .as_ref()
            .is_none_or(|t| !matches!(t.state(), TurnState::Allocating | TurnState::Idle));
        let tcp_done = self
            .turn_tcp
            .as_ref()
            .is_none_or(|t| !matches!(t.state(), TurnState::Allocating | TurnState::Idle));
        stun_done && udp_done && tcp_done
    }

    fn flush_tcp_tx(&mut self, poller: &Poller) {
        if let Some(stream) = self.turn_tcp_stream.as_mut() {
            if let Err(e) = self.turn_tcp_tx.flush(stream) {
                tracing::warn!(error = %e, "TURN TCP write failed");
                let _ = poller.delete(stream);
                self.turn_tcp_stream = None;
                return;
            }
            let interest = if self.turn_tcp_tx.is_empty() {
                PollEvent::readable(TURN_TCP_EVENT_KEY)
            } else {
                PollEvent::all(TURN_TCP_EVENT_KEY)
            };
            let _ = poller.modify(stream, interest);
        }
    }
}

fn is_transient_turn_udp_error(error: &std::io::Error) -> bool {
    let transient_kind = matches!(
        error.kind(),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused | ErrorKind::Interrupted
    );
    #[cfg(windows)]
    {
        transient_kind || error.raw_os_error() == Some(10_040)
    }
    #[cfg(not(windows))]
    {
        transient_kind
    }
}

fn bind_turn_udp_socket(
    target_addr: SocketAddr,
    poller: Arc<Poller>,
) -> std::io::Result<PolledSocket> {
    let bind_addr: SocketAddr = if target_addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    let socket = UdpSocket::bind(bind_addr)?;
    crate::configure_webrtc_udp_socket(&socket)?;
    PolledSocket::register(socket, poller, TURN_UDP_EVENT_KEY)
}

fn connect_nonblocking_turn_tcp(addr: SocketAddr) -> std::io::Result<TcpStream> {
    let domain = if addr.is_ipv4() {
        socket2::Domain::IPV4
    } else {
        socket2::Domain::IPV6
    };
    let sock = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?;
    sock.set_nonblocking(true)?;
    sock.set_tcp_nodelay(true)?;
    match sock.connect(&addr.into()) {
        Ok(()) => {}
        Err(e)
            if e.kind() == ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc_einprogress()) => {}
        Err(e) => return Err(e),
    }
    Ok(sock.into())
}

const fn libc_einprogress() -> i32 {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        36
    }
    #[cfg(target_os = "linux")]
    {
        115
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_tx_ring_drops_rtp_before_dtls_and_control() {
        let mut ring = BoundedTcpTxRing::new(100);
        // ChannelData carrying RTP (0x80)
        let rtp = vec![0x40, 0x00, 0x00, 56, 0x80, 96, 0, 1];
        let mut rtp_full = rtp;
        rtp_full.resize(60, 0);
        assert!(ring.push(rtp_full, true));

        // ChannelData carrying DTLS (22) must survive and evict RTP
        let mut dtls = vec![0x40, 0x00, 0x00, 56, 22, 0xFE, 0xFD, 0];
        dtls.resize(60, 1);
        assert!(ring.push(dtls, false));
        assert_eq!(ring.queued_bytes(), 60);
        assert!(!ring.queue.front().unwrap().is_rtp_droppable);
    }

    #[test]
    fn droppable_rtp_detection_preserves_stun_and_dtls() {
        assert!(is_droppable_rtp_payload(&[0x80, 96, 0, 1]));
        assert!(!is_droppable_rtp_payload(&[22, 0xFE, 0xFD]));
        assert!(!is_droppable_rtp_payload(&[0x00, 0x01]));
        assert!(!is_droppable_turn_frame(&[0x00, 0x03, 0x00, 0x00]));
        assert!(is_droppable_turn_frame(&[
            0x40, 0x00, 0x00, 0x04, 0x80, 0, 0, 0
        ]));
    }
}
