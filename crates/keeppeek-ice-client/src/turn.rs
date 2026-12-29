// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pure sans-IO TURN client (RFC 5766 / RFC 8656) supporting UDP and TCP framing.

use crate::auth::{compute_ha1_md5, compute_ha1_sha256};
use crate::stun::{
    ATTR_CHANNEL_NUMBER, ATTR_DATA, ATTR_DONT_FRAGMENT, ATTR_LIFETIME, ATTR_NONCE,
    ATTR_PASSWORD_ALGORITHM, ATTR_REALM, ATTR_REQUESTED_TRANSPORT, ATTR_USERNAME,
    ATTR_XOR_MAPPED_ADDRESS, ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS,
    METHOD_ALLOCATE_ERROR, METHOD_ALLOCATE_REQUEST, METHOD_ALLOCATE_SUCCESS,
    METHOD_CHANNEL_BIND_ERROR, METHOD_CHANNEL_BIND_REQUEST, METHOD_CHANNEL_BIND_SUCCESS,
    METHOD_CREATE_PERMISSION_ERROR, METHOD_CREATE_PERMISSION_REQUEST,
    METHOD_CREATE_PERMISSION_SUCCESS, METHOD_DATA_INDICATION, METHOD_REFRESH_ERROR,
    METHOD_REFRESH_REQUEST, METHOD_REFRESH_SUCCESS, METHOD_SEND_INDICATION, PASSWORD_ALG_MD5,
    PASSWORD_ALG_SHA256, StunEncoder, StunMessage, is_channel_data, is_stun_message,
};
use crate::tcp::{CHANNEL_DATA_HEADER_LEN, frame_tcp_channel_data};
use std::collections::VecDeque;
use std::fmt;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

pub const DEFAULT_ALLOCATION_LIFETIME_SECS: u32 = 600;
const MIN_ALLOCATION_LIFETIME_SECS: u32 = 60;
const MAX_ALLOCATION_LIFETIME_SECS: u32 = 600;
const PERMISSION_REFRESH_SECS: u64 = 240;
const CHANNEL_BIND_REFRESH_SECS: u64 = 480;
pub const CHANNEL_BIND_MIN: u16 = 0x4000;
pub const CHANNEL_BIND_MAX: u16 = 0x7FFF;
pub const MAX_TURN_PEERS: usize = 64;
pub const MAX_ALLOCATION_RETRIES: u8 = 4;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const CLOSE_RETRANSMIT_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_TIMEOUT: Duration = Duration::from_millis(2_500);
const REQUESTED_TRANSPORT_UDP: [u8; 4] = [17, 0, 0, 0];

/// Transport used between this client and the TURN server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnTransport {
    Udp,
    Tcp,
}

/// Integrity algorithm selected for authenticated TURN requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnIntegrityAlg {
    Sha1,
    Sha256,
}

/// Configuration for a single TURN allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnConfig {
    pub server_addr: SocketAddr,
    pub transport: TurnTransport,
    pub username: String,
    pub password: String,
    pub allow_sha256: bool,
}

/// Lifecycle state of `TurnClient`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnState {
    Idle,
    Allocating,
    Ready,
    Closing,
    Closed,
    Failed,
}

/// Errors surfaced by `TurnClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnError {
    NotReady,
    TooManyPeers,
    PayloadTooLarge,
    ServerError { code: u16, reason: String },
    MissingRelayAddress,
    AuthFailed,
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReady => f.write_str("TURN allocation is not ready"),
            Self::TooManyPeers => f.write_str("TURN peer table is full"),
            Self::PayloadTooLarge => f.write_str("TURN payload exceeds 65535 bytes"),
            Self::ServerError { code, reason } => {
                write!(f, "TURN server returned error {code}: {reason}")
            }
            Self::MissingRelayAddress => {
                f.write_str("TURN Allocate response omitted XOR-RELAYED-ADDRESS")
            }
            Self::AuthFailed => f.write_str("TURN authentication failed"),
        }
    }
}

impl std::error::Error for TurnError {}

/// Wire-ready bytes emitted by `TurnClient` for the caller to send to the TURN server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutput {
    pub destination: SocketAddr,
    pub transport: TurnTransport,
    pub data: Vec<u8>,
}

/// Result of feeding an incoming TURN packet into `TurnClient::handle_packet`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnInputResult {
    Allocated {
        relay_addr: SocketAddr,
        mapped_addr: Option<SocketAddr>,
        lifetime_secs: u32,
    },
    Data {
        peer: SocketAddr,
        payload: Vec<u8>,
    },
    PermissionReady {
        peer: SocketAddr,
    },
    ChannelBound {
        peer: SocketAddr,
        channel: u16,
    },
    Closed,
    Failed(TurnError),
    Handled,
    NotTurn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingKind {
    Allocate,
    Refresh { closing: bool },
    CreatePermission { peer: SocketAddr },
    ChannelBind { peer: SocketAddr, channel: u16 },
}

#[derive(Debug, Clone)]
struct PendingTx {
    tx_id: [u8; 12],
    kind: PendingKind,
    deadline: Instant,
    retries: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingState {
    None,
    Pending,
    Bound,
}

#[derive(Debug, Clone)]
struct PeerEntry {
    addr: SocketAddr,
    channel: u16,
    permission_state: BindingState,
    permission_refresh_at: Option<Instant>,
    channel_state: BindingState,
    channel_refresh_at: Option<Instant>,
}

/// Pure sans-IO TURN client with eager `ChannelBind` and 4-byte `ChannelData`.
#[derive(Debug, Clone)]
pub struct TurnClient {
    config: TurnConfig,
    state: TurnState,
    tx_counter: u64,
    tx_seed: [u8; 4],
    realm: Option<String>,
    nonce: Option<String>,
    integrity_alg: TurnIntegrityAlg,
    ha1_md5: Option<[u8; 16]>,
    ha1_sha256: Option<[u8; 32]>,
    relay_addr: Option<SocketAddr>,
    mapped_addr: Option<SocketAddr>,
    lifetime_secs: u32,
    refresh_at: Option<Instant>,
    next_channel: u16,
    peers: Vec<PeerEntry>,
    pending: Vec<PendingTx>,
    outbox: VecDeque<TurnOutput>,
    close_deadline: Option<Instant>,
}

impl TurnClient {
    /// Creates a new TURN client using `tx_seed` to derive transaction IDs deterministically.
    #[must_use]
    pub const fn new(config: TurnConfig, tx_seed: [u8; 4]) -> Self {
        Self {
            config,
            state: TurnState::Idle,
            tx_counter: 1,
            tx_seed,
            realm: None,
            nonce: None,
            integrity_alg: TurnIntegrityAlg::Sha1,
            ha1_md5: None,
            ha1_sha256: None,
            relay_addr: None,
            mapped_addr: None,
            lifetime_secs: DEFAULT_ALLOCATION_LIFETIME_SECS,
            refresh_at: None,
            next_channel: CHANNEL_BIND_MIN,
            peers: Vec::new(),
            pending: Vec::new(),
            outbox: VecDeque::new(),
            close_deadline: None,
        }
    }

    /// Starts the TURN allocation handshake.
    pub fn start(&mut self, now: Instant) {
        if self.state != TurnState::Idle {
            return;
        }
        self.state = TurnState::Allocating;
        self.send_allocate(now, 0);
    }

    /// Returns the current client state.
    #[must_use]
    pub const fn state(&self) -> TurnState {
        self.state
    }

    /// Returns the allocated relay address once ready.
    #[must_use]
    pub const fn relay_addr(&self) -> Option<SocketAddr> {
        self.relay_addr
    }

    /// Returns the server-reflexive address learned from `Allocate` when available.
    #[must_use]
    pub const fn mapped_address(&self) -> Option<SocketAddr> {
        self.mapped_addr
    }

    /// Returns the selected integrity algorithm.
    #[must_use]
    pub const fn integrity_alg(&self) -> TurnIntegrityAlg {
        self.integrity_alg
    }

    /// Returns the configured transport (`Udp` or `Tcp`).
    #[must_use]
    pub const fn transport(&self) -> TurnTransport {
        self.config.transport
    }

    /// Returns the bound channel number for `peer`, if active.
    #[must_use]
    pub fn bound_channel(&self, peer: SocketAddr) -> Option<u16> {
        self.peers
            .iter()
            .find(|p| p.addr == peer && p.channel_state == BindingState::Bound)
            .map(|p| p.channel)
    }

    /// Triggers an immediate allocation `Refresh` request.
    pub fn refresh_now(&mut self, now: Instant) -> Result<(), TurnError> {
        if self.state != TurnState::Ready {
            return Err(TurnError::NotReady);
        }
        self.send_refresh(now, DEFAULT_ALLOCATION_LIFETIME_SECS, false, 0);
        Ok(())
    }

    /// Begins graceful teardown by sending `Refresh(LIFETIME = 0)`.
    pub fn close(&mut self, now: Instant) {
        match self.state {
            TurnState::Ready | TurnState::Allocating => {
                if self.realm.is_some() && self.nonce.is_some() && self.state == TurnState::Ready {
                    self.state = TurnState::Closing;
                    self.close_deadline = Some(now + CLOSE_TIMEOUT);
                    self.send_refresh(now, 0, true, 0);
                } else {
                    self.state = TurnState::Closed;
                    self.refresh_at = None;
                }
            }
            TurnState::Idle => self.state = TurnState::Closed,
            TurnState::Closing | TurnState::Closed | TurnState::Failed => {}
        }
    }

    /// Queues a `CreatePermission` and eager `ChannelBind` for `peer` if missing.
    pub fn ensure_peer(&mut self, now: Instant, peer: SocketAddr) -> Result<(), TurnError> {
        if self.state != TurnState::Ready {
            return Err(TurnError::NotReady);
        }
        let idx = self.get_or_insert_peer(peer)?;
        if self.peers[idx].permission_state == BindingState::None {
            self.peers[idx].permission_state = BindingState::Pending;
            self.send_create_permission(now, peer, 0);
        }
        if self.peers[idx].channel_state == BindingState::None {
            let channel = self.peers[idx].channel;
            self.peers[idx].channel_state = BindingState::Pending;
            self.send_channel_bind(now, peer, channel, 0);
        }
        Ok(())
    }

    /// Sends application bytes to `peer`, using `ChannelData` when bound.
    pub fn send_to_peer(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        payload: &[u8],
    ) -> Result<(), TurnError> {
        if self.state != TurnState::Ready {
            return Err(TurnError::NotReady);
        }
        if payload.len() > u16::MAX as usize {
            return Err(TurnError::PayloadTooLarge);
        }
        self.ensure_peer(now, peer)?;
        if let Some(channel) = self.bound_channel(peer) {
            let bytes = match self.config.transport {
                TurnTransport::Udp => encode_udp_channel_data(channel, payload),
                TurnTransport::Tcp => frame_tcp_channel_data(channel, payload),
            };
            self.push_output(bytes);
            return Ok(());
        }
        let tx_id = self.next_tx_id();
        let mut enc = StunEncoder::new(METHOD_SEND_INDICATION, tx_id);
        enc.add_xor_addr(ATTR_XOR_PEER_ADDRESS, peer, &tx_id);
        enc.add_attr(ATTR_DATA, payload);
        self.push_output(enc.finish());
        Ok(())
    }

    /// Returns the next wire-ready packet to transmit.
    pub fn poll_output(&mut self) -> Option<TurnOutput> {
        self.outbox.pop_front()
    }

    /// Returns the earliest timestamp requiring `handle_timeout`.
    #[must_use]
    pub fn poll_timeout(&self) -> Option<Instant> {
        if matches!(self.state, TurnState::Closed | TurnState::Failed) {
            return None;
        }
        let mut earliest = self.refresh_at;
        if let Some(close_at) = self.close_deadline {
            earliest = Some(earliest.map_or(close_at, |t| t.min(close_at)));
        }
        for tx in &self.pending {
            earliest = Some(earliest.map_or(tx.deadline, |t| t.min(tx.deadline)));
        }
        for peer in &self.peers {
            if let Some(at) = peer.permission_refresh_at {
                earliest = Some(earliest.map_or(at, |t| t.min(at)));
            }
            if let Some(at) = peer.channel_refresh_at {
                earliest = Some(earliest.map_or(at, |t| t.min(at)));
            }
        }
        earliest
    }

    /// Advances allocation, permission, channel-bind, and close timers.
    pub fn handle_timeout(&mut self, now: Instant) {
        if self.state == TurnState::Closing
            && self.close_deadline.is_some_and(|deadline| now >= deadline)
        {
            self.state = TurnState::Closed;
            self.close_deadline = None;
            self.pending.clear();
            return;
        }
        if self.state == TurnState::Ready && self.refresh_at.is_some_and(|at| now >= at) {
            self.refresh_at = None;
            self.send_refresh(now, DEFAULT_ALLOCATION_LIFETIME_SECS, false, 0);
        }
        self.refresh_peers(now);
        self.expire_pending_requests(now);
    }

    /// Handles a single complete STUN/TURN or `ChannelData` message from the server.
    pub fn handle_packet(&mut self, now: Instant, packet: &[u8]) -> TurnInputResult {
        let Some(&first) = packet.first() else {
            return TurnInputResult::NotTurn;
        };
        if is_channel_data(first) {
            return self.handle_channel_data(packet);
        }
        if !is_stun_message(packet) {
            return TurnInputResult::NotTurn;
        }
        let Ok(msg) = StunMessage::decode(packet) else {
            return TurnInputResult::NotTurn;
        };
        if msg.msg_type == METHOD_DATA_INDICATION {
            return self.handle_data_indication(&msg);
        }
        let Some(pos) = self
            .pending
            .iter()
            .position(|tx| tx.tx_id == msg.transaction_id)
        else {
            return TurnInputResult::NotTurn;
        };
        let tx = self.pending.swap_remove(pos);
        self.handle_response(now, tx, &msg)
    }

    fn handle_channel_data(&self, packet: &[u8]) -> TurnInputResult {
        if packet.len() < CHANNEL_DATA_HEADER_LEN {
            return TurnInputResult::NotTurn;
        }
        let channel = u16::from_be_bytes([packet[0], packet[1]]);
        let len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
        let end = CHANNEL_DATA_HEADER_LEN + len;
        if packet.len() < end {
            return TurnInputResult::NotTurn;
        }
        let Some(peer) = self.peers.iter().find(|p| p.channel == channel) else {
            return TurnInputResult::NotTurn;
        };
        TurnInputResult::Data {
            peer: peer.addr,
            payload: packet[CHANNEL_DATA_HEADER_LEN..end].to_vec(),
        }
    }

    fn handle_data_indication(&self, msg: &StunMessage<'_>) -> TurnInputResult {
        let Ok(Some(peer)) = msg.xor_addr(ATTR_XOR_PEER_ADDRESS) else {
            return TurnInputResult::Handled;
        };
        let Some(data_attr) = msg.find_attr(ATTR_DATA) else {
            return TurnInputResult::Handled;
        };
        TurnInputResult::Data {
            peer,
            payload: data_attr.value.to_vec(),
        }
    }

    fn handle_response(
        &mut self,
        now: Instant,
        tx: PendingTx,
        msg: &StunMessage<'_>,
    ) -> TurnInputResult {
        match tx.kind {
            PendingKind::Allocate => self.handle_allocate_response(now, tx.retries, msg),
            PendingKind::Refresh { closing } => {
                self.handle_refresh_response(now, closing, tx.retries, msg)
            }
            PendingKind::CreatePermission { peer } => {
                self.handle_permission_response(now, peer, tx.retries, msg)
            }
            PendingKind::ChannelBind { peer, channel } => {
                self.handle_channel_bind_response(now, peer, channel, tx.retries, msg)
            }
        }
    }

    fn handle_allocate_response(
        &mut self,
        now: Instant,
        retries: u8,
        msg: &StunMessage<'_>,
    ) -> TurnInputResult {
        match msg.msg_type {
            METHOD_ALLOCATE_SUCCESS => {
                let Ok(Some(relay_addr)) = msg.xor_addr(ATTR_XOR_RELAYED_ADDRESS) else {
                    self.state = TurnState::Failed;
                    return TurnInputResult::Failed(TurnError::MissingRelayAddress);
                };
                let mapped_addr = msg.xor_addr(ATTR_XOR_MAPPED_ADDRESS).ok().flatten();
                let lifetime_secs = msg
                    .u32_attr(ATTR_LIFETIME)
                    .unwrap_or(DEFAULT_ALLOCATION_LIFETIME_SECS)
                    .clamp(MIN_ALLOCATION_LIFETIME_SECS, MAX_ALLOCATION_LIFETIME_SECS);
                self.relay_addr = Some(relay_addr);
                self.mapped_addr = mapped_addr;
                self.lifetime_secs = lifetime_secs;
                self.schedule_refresh(now, lifetime_secs);
                self.state = TurnState::Ready;
                TurnInputResult::Allocated {
                    relay_addr,
                    mapped_addr,
                    lifetime_secs,
                }
            }
            METHOD_ALLOCATE_ERROR => {
                let Some((code, reason)) = msg.error_code() else {
                    self.state = TurnState::Failed;
                    return TurnInputResult::Failed(TurnError::AuthFailed);
                };
                if (code == 401 || code == 438)
                    && retries < MAX_ALLOCATION_RETRIES
                    && self.capture_challenge(msg)
                {
                    self.send_allocate(now, retries + 1);
                    return TurnInputResult::Handled;
                }
                self.state = TurnState::Failed;
                TurnInputResult::Failed(TurnError::ServerError {
                    code,
                    reason: reason.to_owned(),
                })
            }
            _ => TurnInputResult::Handled,
        }
    }

    fn handle_refresh_response(
        &mut self,
        now: Instant,
        closing: bool,
        retries: u8,
        msg: &StunMessage<'_>,
    ) -> TurnInputResult {
        if closing {
            if msg.msg_type == METHOD_REFRESH_ERROR
                && let Some((438, _)) = msg.error_code()
                && retries < MAX_ALLOCATION_RETRIES
                && self.capture_challenge(msg)
            {
                self.send_refresh(now, 0, true, retries + 1);
                return TurnInputResult::Handled;
            }
            self.state = TurnState::Closed;
            self.close_deadline = None;
            self.refresh_at = None;
            return TurnInputResult::Closed;
        }
        match msg.msg_type {
            METHOD_REFRESH_SUCCESS => {
                let lifetime_secs = msg
                    .u32_attr(ATTR_LIFETIME)
                    .unwrap_or(self.lifetime_secs)
                    .clamp(MIN_ALLOCATION_LIFETIME_SECS, MAX_ALLOCATION_LIFETIME_SECS);
                self.lifetime_secs = lifetime_secs;
                self.schedule_refresh(now, lifetime_secs);
                TurnInputResult::Handled
            }
            METHOD_REFRESH_ERROR => {
                if let Some((438, _)) = msg.error_code()
                    && retries < MAX_ALLOCATION_RETRIES
                    && self.capture_challenge(msg)
                {
                    self.send_refresh(now, DEFAULT_ALLOCATION_LIFETIME_SECS, false, retries + 1);
                    return TurnInputResult::Handled;
                }
                if self.state == TurnState::Ready {
                    self.refresh_at = Some(now + Duration::from_secs(15));
                }
                let (code, reason) = msg.error_code().unwrap_or((500, "refresh failed"));
                TurnInputResult::Failed(TurnError::ServerError {
                    code,
                    reason: reason.to_owned(),
                })
            }
            _ => TurnInputResult::Handled,
        }
    }

    fn handle_permission_response(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        retries: u8,
        msg: &StunMessage<'_>,
    ) -> TurnInputResult {
        match msg.msg_type {
            METHOD_CREATE_PERMISSION_SUCCESS => {
                if let Some(entry) = self.peers.iter_mut().find(|p| p.addr == peer) {
                    entry.permission_state = BindingState::Bound;
                    entry.permission_refresh_at =
                        Some(now + Duration::from_secs(PERMISSION_REFRESH_SECS));
                }
                TurnInputResult::PermissionReady { peer }
            }
            METHOD_CREATE_PERMISSION_ERROR => {
                if let Some((438, _)) = msg.error_code()
                    && retries < MAX_ALLOCATION_RETRIES
                    && self.capture_challenge(msg)
                {
                    self.send_create_permission(now, peer, retries + 1);
                    return TurnInputResult::Handled;
                }
                if let Some(entry) = self.peers.iter_mut().find(|p| p.addr == peer) {
                    entry.permission_state = BindingState::None;
                }
                let (code, reason) = msg.error_code().unwrap_or((500, "permission failed"));
                TurnInputResult::Failed(TurnError::ServerError {
                    code,
                    reason: reason.to_owned(),
                })
            }
            _ => TurnInputResult::Handled,
        }
    }

    fn handle_channel_bind_response(
        &mut self,
        now: Instant,
        peer: SocketAddr,
        channel: u16,
        retries: u8,
        msg: &StunMessage<'_>,
    ) -> TurnInputResult {
        match msg.msg_type {
            METHOD_CHANNEL_BIND_SUCCESS => {
                if let Some(entry) = self.peers.iter_mut().find(|p| p.addr == peer) {
                    entry.permission_state = BindingState::Bound;
                    entry.permission_refresh_at =
                        Some(now + Duration::from_secs(PERMISSION_REFRESH_SECS));
                    entry.channel_state = BindingState::Bound;
                    entry.channel_refresh_at =
                        Some(now + Duration::from_secs(CHANNEL_BIND_REFRESH_SECS));
                }
                TurnInputResult::ChannelBound { peer, channel }
            }
            METHOD_CHANNEL_BIND_ERROR => {
                if let Some((438, _)) = msg.error_code()
                    && retries < MAX_ALLOCATION_RETRIES
                    && self.capture_challenge(msg)
                {
                    self.send_channel_bind(now, peer, channel, retries + 1);
                    return TurnInputResult::Handled;
                }
                if let Some(entry) = self.peers.iter_mut().find(|p| p.addr == peer) {
                    entry.channel_state = BindingState::None;
                }
                TurnInputResult::Handled
            }
            _ => TurnInputResult::Handled,
        }
    }

    fn capture_challenge(&mut self, msg: &StunMessage<'_>) -> bool {
        let Some(nonce) = msg.text_attr(ATTR_NONCE) else {
            return false;
        };
        if let Some(realm) = msg.text_attr(ATTR_REALM) {
            self.realm = Some(realm.to_owned());
        }
        let Some(realm) = self.realm.clone() else {
            return false;
        };
        self.nonce = Some(nonce.to_owned());
        if self.config.allow_sha256 && msg.supports_password_alg(PASSWORD_ALG_SHA256) {
            self.integrity_alg = TurnIntegrityAlg::Sha256;
        }
        self.ha1_md5 = Some(compute_ha1_md5(
            &self.config.username,
            &realm,
            &self.config.password,
        ));
        self.ha1_sha256 = Some(compute_ha1_sha256(
            &self.config.username,
            &realm,
            &self.config.password,
        ));
        true
    }

    fn sign_request(&self, enc: &mut StunEncoder) {
        let (Some(realm), Some(nonce)) = (self.realm.as_deref(), self.nonce.as_deref()) else {
            return;
        };
        enc.add_text(ATTR_USERNAME, &self.config.username);
        enc.add_text(ATTR_REALM, realm);
        enc.add_text(ATTR_NONCE, nonce);
        match self.integrity_alg {
            TurnIntegrityAlg::Sha256 => {
                if let Some(ha1) = &self.ha1_sha256 {
                    enc.add_attr(
                        ATTR_PASSWORD_ALGORITHM,
                        &[0, PASSWORD_ALG_SHA256 as u8, 0, 0],
                    );
                    enc.add_message_integrity_sha256(ha1);
                }
            }
            TurnIntegrityAlg::Sha1 => {
                if let Some(ha1) = &self.ha1_md5 {
                    let _ = PASSWORD_ALG_MD5;
                    enc.add_message_integrity_sha1(ha1);
                }
            }
        }
    }

    fn send_allocate(&mut self, now: Instant, retries: u8) {
        let tx_id = self.next_tx_id();
        let mut enc = StunEncoder::new(METHOD_ALLOCATE_REQUEST, tx_id);
        enc.add_attr(ATTR_REQUESTED_TRANSPORT, &REQUESTED_TRANSPORT_UDP);
        enc.add_attr(ATTR_DONT_FRAGMENT, &[]);
        self.sign_request(&mut enc);
        enc.add_fingerprint();
        self.push_output(enc.finish());
        self.pending.push(PendingTx {
            tx_id,
            kind: PendingKind::Allocate,
            deadline: now + REQUEST_TIMEOUT,
            retries,
        });
    }

    fn send_refresh(&mut self, now: Instant, lifetime_secs: u32, closing: bool, retries: u8) {
        let tx_id = self.next_tx_id();
        let mut enc = StunEncoder::new(METHOD_REFRESH_REQUEST, tx_id);
        enc.add_u32(ATTR_LIFETIME, lifetime_secs);
        self.sign_request(&mut enc);
        enc.add_fingerprint();
        self.push_output(enc.finish());
        self.pending.push(PendingTx {
            tx_id,
            kind: PendingKind::Refresh { closing },
            deadline: now
                + if closing {
                    CLOSE_RETRANSMIT_TIMEOUT
                } else {
                    REQUEST_TIMEOUT
                },
            retries,
        });
    }

    fn send_create_permission(&mut self, now: Instant, peer: SocketAddr, retries: u8) {
        let tx_id = self.next_tx_id();
        let mut enc = StunEncoder::new(METHOD_CREATE_PERMISSION_REQUEST, tx_id);
        enc.add_xor_addr(ATTR_XOR_PEER_ADDRESS, peer, &tx_id);
        self.sign_request(&mut enc);
        enc.add_fingerprint();
        self.push_output(enc.finish());
        self.pending.push(PendingTx {
            tx_id,
            kind: PendingKind::CreatePermission { peer },
            deadline: now + REQUEST_TIMEOUT,
            retries,
        });
    }

    fn send_channel_bind(&mut self, now: Instant, peer: SocketAddr, channel: u16, retries: u8) {
        let tx_id = self.next_tx_id();
        let mut enc = StunEncoder::new(METHOD_CHANNEL_BIND_REQUEST, tx_id);
        enc.add_attr(
            ATTR_CHANNEL_NUMBER,
            &[(channel >> 8) as u8, channel as u8, 0, 0],
        );
        enc.add_xor_addr(ATTR_XOR_PEER_ADDRESS, peer, &tx_id);
        self.sign_request(&mut enc);
        enc.add_fingerprint();
        self.push_output(enc.finish());
        self.pending.push(PendingTx {
            tx_id,
            kind: PendingKind::ChannelBind { peer, channel },
            deadline: now + REQUEST_TIMEOUT,
            retries,
        });
    }

    fn schedule_refresh(&mut self, now: Instant, lifetime_secs: u32) {
        // Refresh at 75% of granted lifetime (RFC 5766 recommendation).
        let delay_secs = (u64::from(lifetime_secs) * 3) / 4;
        self.refresh_at = Some(now + Duration::from_secs(delay_secs.max(1)));
    }

    fn refresh_peers(&mut self, now: Instant) {
        if self.state != TurnState::Ready {
            return;
        }
        let mut to_refresh_perm = Vec::new();
        let mut to_refresh_ch = Vec::new();
        for entry in &mut self.peers {
            if entry.permission_refresh_at.is_some_and(|at| now >= at) {
                entry.permission_refresh_at = None;
                to_refresh_perm.push(entry.addr);
            }
            if entry.channel_refresh_at.is_some_and(|at| now >= at) {
                entry.channel_refresh_at = None;
                to_refresh_ch.push((entry.addr, entry.channel));
            }
        }
        for peer in to_refresh_perm {
            self.send_create_permission(now, peer, 0);
        }
        for (peer, channel) in to_refresh_ch {
            self.send_channel_bind(now, peer, channel, 0);
        }
    }

    fn expire_pending_requests(&mut self, now: Instant) {
        let mut expired = Vec::new();
        self.pending.retain(|tx| {
            if now >= tx.deadline {
                expired.push(tx.clone());
                false
            } else {
                true
            }
        });
        for tx in expired {
            if tx.retries < MAX_ALLOCATION_RETRIES && self.state != TurnState::Closed {
                match tx.kind {
                    PendingKind::Allocate => self.send_allocate(now, tx.retries + 1),
                    PendingKind::Refresh { closing } => {
                        let life = if closing {
                            0
                        } else {
                            DEFAULT_ALLOCATION_LIFETIME_SECS
                        };
                        self.send_refresh(now, life, closing, tx.retries + 1);
                    }
                    PendingKind::CreatePermission { peer } => {
                        self.send_create_permission(now, peer, tx.retries + 1);
                    }
                    PendingKind::ChannelBind { peer, channel } => {
                        self.send_channel_bind(now, peer, channel, tx.retries + 1);
                    }
                }
            } else if matches!(tx.kind, PendingKind::Allocate) {
                self.state = TurnState::Failed;
            } else if matches!(tx.kind, PendingKind::Refresh { closing: false })
                && self.state == TurnState::Ready
                && self.refresh_at.is_none()
            {
                self.refresh_at = Some(now + Duration::from_secs(15));
            }
        }
    }

    fn get_or_insert_peer(&mut self, peer: SocketAddr) -> Result<usize, TurnError> {
        if let Some(pos) = self.peers.iter().position(|p| p.addr == peer) {
            return Ok(pos);
        }
        if self.peers.len() >= MAX_TURN_PEERS || self.next_channel > CHANNEL_BIND_MAX {
            return Err(TurnError::TooManyPeers);
        }
        let channel = self.next_channel;
        self.next_channel += 1;
        self.peers.push(PeerEntry {
            addr: peer,
            channel,
            permission_state: BindingState::None,
            permission_refresh_at: None,
            channel_state: BindingState::None,
            channel_refresh_at: None,
        });
        Ok(self.peers.len() - 1)
    }

    fn next_tx_id(&mut self) -> [u8; 12] {
        let mut id = [0u8; 12];
        id[..4].copy_from_slice(&self.tx_seed);
        id[4..12].copy_from_slice(&self.tx_counter.to_be_bytes());
        self.tx_counter = self.tx_counter.wrapping_add(1);
        id
    }

    fn push_output(&mut self, data: Vec<u8>) {
        self.outbox.push_back(TurnOutput {
            destination: self.config.server_addr,
            transport: self.config.transport,
            data,
        });
    }
}

fn encode_udp_channel_data(channel: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(CHANNEL_DATA_HEADER_LEN + payload.len());
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out
}
