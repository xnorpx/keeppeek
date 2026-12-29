// SPDX-License-Identifier: MIT OR Apache-2.0

//! RFC 5389 / RFC 8489 STUN message codec and sans-IO Binding discovery client.

use crate::auth::{constant_time_eq, hmac_sha1, hmac_sha256};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

pub const STUN_HEADER_LEN: usize = 20;
pub const MAGIC_COOKIE: u32 = 0x2112_A442;
const FINGERPRINT_XOR: u32 = 0x5354_554E;

pub const METHOD_BINDING_REQUEST: u16 = 0x0001;
pub const METHOD_BINDING_SUCCESS: u16 = 0x0101;
pub const METHOD_BINDING_ERROR: u16 = 0x0111;
pub const METHOD_ALLOCATE_REQUEST: u16 = 0x0003;
pub const METHOD_ALLOCATE_SUCCESS: u16 = 0x0103;
pub const METHOD_ALLOCATE_ERROR: u16 = 0x0113;
pub const METHOD_REFRESH_REQUEST: u16 = 0x0004;
pub const METHOD_REFRESH_SUCCESS: u16 = 0x0104;
pub const METHOD_REFRESH_ERROR: u16 = 0x0114;
pub const METHOD_SEND_INDICATION: u16 = 0x0016;
pub const METHOD_DATA_INDICATION: u16 = 0x0017;
pub const METHOD_CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const METHOD_CREATE_PERMISSION_SUCCESS: u16 = 0x0108;
pub const METHOD_CREATE_PERMISSION_ERROR: u16 = 0x0118;
pub const METHOD_CHANNEL_BIND_REQUEST: u16 = 0x0009;
pub const METHOD_CHANNEL_BIND_SUCCESS: u16 = 0x0109;
pub const METHOD_CHANNEL_BIND_ERROR: u16 = 0x0119;

pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_CHANNEL_NUMBER: u16 = 0x000C;
pub const ATTR_LIFETIME: u16 = 0x000D;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;
pub const ATTR_DONT_FRAGMENT: u16 = 0x001A;
pub const ATTR_MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
pub const ATTR_PASSWORD_ALGORITHM: u16 = 0x001D;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_PASSWORD_ALGORITHMS: u16 = 0x8002;
pub const ATTR_FINGERPRINT: u16 = 0x8028;

pub const PASSWORD_ALG_MD5: u16 = 0x0001;
pub const PASSWORD_ALG_SHA256: u16 = 0x0002;

const INITIAL_RTO_MS: u64 = 250;
const MAX_RTO_MS: u64 = 2_000;
const MAX_BINDING_ATTEMPTS: u8 = 4;
const MAX_STUN_ATTRIBUTES: usize = 64;

/// Returns true when the leading byte matches RFC 5766 `ChannelData` (`0x40..=0x7F`).
#[inline]
#[must_use]
pub const fn is_channel_data(first_byte: u8) -> bool {
    first_byte >= 0x40 && first_byte <= 0x7F
}

/// Returns true when the slice begins with a plausible RFC 5389/8489 STUN header.
#[inline]
#[must_use]
pub fn is_stun_message(bytes: &[u8]) -> bool {
    bytes.len() >= STUN_HEADER_LEN
        && (bytes[0] & 0xC0) == 0
        && bytes[4..8] == MAGIC_COOKIE.to_be_bytes()
}

/// STUN codec and validation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StunError {
    TooShort,
    InvalidHeaderBits,
    InvalidMagicCookie,
    UnalignedLength,
    TruncatedAttribute,
    TooManyAttributes,
    InvalidAddressFamily(u8),
    InvalidAddressLength(usize),
    InvalidAttributeLength { attr_type: u16, len: usize },
}

impl fmt::Display for StunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("STUN message is shorter than 20 bytes"),
            Self::InvalidHeaderBits => f.write_str("STUN header top two bits must be zero"),
            Self::InvalidMagicCookie => f.write_str("STUN magic cookie mismatch"),
            Self::UnalignedLength => f.write_str("STUN message length is not 4-byte aligned"),
            Self::TruncatedAttribute => f.write_str("STUN attribute exceeds message bounds"),
            Self::TooManyAttributes => f.write_str("STUN message exceeds attribute limit"),
            Self::InvalidAddressFamily(family) => {
                write!(f, "unsupported STUN address family {family}")
            }
            Self::InvalidAddressLength(len) => {
                write!(f, "invalid STUN XOR address length {len}")
            }
            Self::InvalidAttributeLength { attr_type, len } => {
                write!(
                    f,
                    "invalid length {len} for STUN attribute 0x{attr_type:04x}"
                )
            }
        }
    }
}

impl std::error::Error for StunError {}

/// Raw borrowed TLV attribute inside a decoded STUN message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StunAttribute<'a> {
    pub attr_type: u16,
    pub value: &'a [u8],
    pub offset: usize,
}

/// Decoded STUN message borrowing attribute payloads from the input slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunMessage<'a> {
    pub msg_type: u16,
    pub transaction_id: [u8; 12],
    pub attributes: Vec<StunAttribute<'a>>,
    pub raw: &'a [u8],
}

impl<'a> StunMessage<'a> {
    /// Decodes a single STUN message from `bytes`.
    pub fn decode(bytes: &'a [u8]) -> Result<Self, StunError> {
        if bytes.len() < STUN_HEADER_LEN {
            return Err(StunError::TooShort);
        }
        if (bytes[0] & 0xC0) != 0 {
            return Err(StunError::InvalidHeaderBits);
        }
        let msg_type = u16::from_be_bytes([bytes[0], bytes[1]]);
        let msg_len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        if (msg_len & 3) != 0 {
            return Err(StunError::UnalignedLength);
        }
        let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if cookie != MAGIC_COOKIE {
            return Err(StunError::InvalidMagicCookie);
        }
        let total_len = STUN_HEADER_LEN + msg_len;
        if bytes.len() < total_len {
            return Err(StunError::TruncatedAttribute);
        }
        let mut transaction_id = [0u8; 12];
        transaction_id.copy_from_slice(&bytes[8..20]);
        let attributes = decode_attributes(&bytes[..total_len])?;
        Ok(Self {
            msg_type,
            transaction_id,
            attributes,
            raw: &bytes[..total_len],
        })
    }

    /// Returns the first attribute matching `attr_type`.
    #[must_use]
    pub fn find_attr(&self, attr_type: u16) -> Option<StunAttribute<'a>> {
        self.attributes
            .iter()
            .copied()
            .find(|attr| attr.attr_type == attr_type)
    }

    /// Decodes `XOR-MAPPED-ADDRESS`, `XOR-RELAYED-ADDRESS`, or `XOR-PEER-ADDRESS`.
    pub fn xor_addr(&self, attr_type: u16) -> Result<Option<SocketAddr>, StunError> {
        let Some(attr) = self.find_attr(attr_type) else {
            return Ok(None);
        };
        decode_xor_address(attr.value, &self.transaction_id).map(Some)
    }

    /// Decodes an RFC 5389 `ERROR-CODE` attribute into `(code, reason)`.
    #[must_use]
    pub fn error_code(&self) -> Option<(u16, &str)> {
        let attr = self.find_attr(ATTR_ERROR_CODE)?;
        if attr.value.len() < 4 {
            return None;
        }
        let class = u16::from(attr.value[2] & 0x07);
        let number = u16::from(attr.value[3]);
        let code = class * 100 + number;
        let reason = std::str::from_utf8(&attr.value[4..]).unwrap_or("");
        Some((code, reason))
    }

    /// Returns a UTF-8 attribute such as `REALM`, `NONCE`, or `USERNAME`.
    #[must_use]
    pub fn text_attr(&self, attr_type: u16) -> Option<&'a str> {
        let attr = self.find_attr(attr_type)?;
        std::str::from_utf8(attr.value).ok()
    }

    /// Decodes a 4-byte `u32` attribute such as `LIFETIME`.
    #[must_use]
    pub fn u32_attr(&self, attr_type: u16) -> Option<u32> {
        let attr = self.find_attr(attr_type)?;
        if attr.value.len() != 4 {
            return None;
        }
        Some(u32::from_be_bytes([
            attr.value[0],
            attr.value[1],
            attr.value[2],
            attr.value[3],
        ]))
    }

    /// Returns true if `PASSWORD-ALGORITHMS` advertises `alg_id`.
    #[must_use]
    pub fn supports_password_alg(&self, alg_id: u16) -> bool {
        let Some(attr) = self.find_attr(ATTR_PASSWORD_ALGORITHMS) else {
            return false;
        };
        let mut cursor = 0usize;
        while cursor + 4 <= attr.value.len() {
            let alg = u16::from_be_bytes([attr.value[cursor], attr.value[cursor + 1]]);
            let param_len =
                u16::from_be_bytes([attr.value[cursor + 2], attr.value[cursor + 3]]) as usize;
            if alg == alg_id {
                return true;
            }
            let padded = (param_len + 3) & !3;
            cursor = cursor.saturating_add(4 + padded);
        }
        false
    }

    /// Verifies `MESSAGE-INTEGRITY` (HMAC-SHA1) with the supplied long-term key.
    #[must_use]
    pub fn verify_integrity_sha1(&self, key: &[u8]) -> bool {
        let Some(attr) = self.find_attr(ATTR_MESSAGE_INTEGRITY) else {
            return false;
        };
        if attr.value.len() != 20 {
            return false;
        }
        let mut prefix = self.raw[..attr.offset].to_vec();
        let len_with_mi = (attr.offset + 24 - STUN_HEADER_LEN) as u16;
        prefix[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
        let expected = hmac_sha1(key, &prefix);
        constant_time_eq(&expected, attr.value)
    }

    /// Verifies `MESSAGE-INTEGRITY-SHA256` (HMAC-SHA256) with the supplied long-term key.
    #[must_use]
    pub fn verify_integrity_sha256(&self, key: &[u8]) -> bool {
        let Some(attr) = self.find_attr(ATTR_MESSAGE_INTEGRITY_SHA256) else {
            return false;
        };
        if attr.value.len() != 32 {
            return false;
        }
        let mut prefix = self.raw[..attr.offset].to_vec();
        let len_with_mi = (attr.offset + 36 - STUN_HEADER_LEN) as u16;
        prefix[2..4].copy_from_slice(&len_with_mi.to_be_bytes());
        let expected = hmac_sha256(key, &prefix);
        constant_time_eq(&expected, attr.value)
    }
}

fn decode_attributes(raw: &[u8]) -> Result<Vec<StunAttribute<'_>>, StunError> {
    let mut attrs = Vec::new();
    let mut offset = STUN_HEADER_LEN;
    while offset < raw.len() {
        if attrs.len() >= MAX_STUN_ATTRIBUTES {
            return Err(StunError::TooManyAttributes);
        }
        if offset + 4 > raw.len() {
            return Err(StunError::TruncatedAttribute);
        }
        let attr_type = u16::from_be_bytes([raw[offset], raw[offset + 1]]);
        let attr_len = u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]) as usize;
        let value_start = offset + 4;
        let value_end = value_start
            .checked_add(attr_len)
            .ok_or(StunError::TruncatedAttribute)?;
        let padded_len = (attr_len + 3) & !3;
        let next_offset = value_start
            .checked_add(padded_len)
            .ok_or(StunError::TruncatedAttribute)?;
        if next_offset > raw.len() {
            return Err(StunError::TruncatedAttribute);
        }
        attrs.push(StunAttribute {
            attr_type,
            value: &raw[value_start..value_end],
            offset,
        });
        offset = next_offset;
    }
    Ok(attrs)
}

/// Builder for STUN/TURN binary messages.
#[derive(Debug, Clone)]
pub struct StunEncoder {
    buf: Vec<u8>,
}

impl StunEncoder {
    /// Starts encoding a STUN message with the given type and transaction ID.
    #[must_use]
    pub fn new(msg_type: u16, transaction_id: [u8; 12]) -> Self {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&msg_type.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        buf.extend_from_slice(&transaction_id);
        Self { buf }
    }

    /// Appends a raw TLV attribute padded with zeros to a 4-byte boundary.
    pub fn add_attr(&mut self, attr_type: u16, value: &[u8]) {
        assert!(value.len() <= u16::MAX as usize, "STUN attribute too large");
        self.buf.extend_from_slice(&attr_type.to_be_bytes());
        self.buf
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(value);
        let pad = (4 - (value.len() & 3)) & 3;
        self.buf.resize(self.buf.len() + pad, 0);
        self.update_length();
    }

    /// Appends a UTF-8 attribute.
    pub fn add_text(&mut self, attr_type: u16, value: &str) {
        self.add_attr(attr_type, value.as_bytes());
    }

    /// Appends a 32-bit big-endian attribute.
    pub fn add_u32(&mut self, attr_type: u16, value: u32) {
        self.add_attr(attr_type, &value.to_be_bytes());
    }

    /// Appends an XOR-encoded IPv4 or IPv6 socket address attribute.
    pub fn add_xor_addr(&mut self, attr_type: u16, addr: SocketAddr, tx_id: &[u8; 12]) {
        let mut encoded = [0u8; 20];
        let len = encode_xor_address(addr, tx_id, &mut encoded);
        self.add_attr(attr_type, &encoded[..len]);
    }

    /// Appends an RFC 5389 `MESSAGE-INTEGRITY` (HMAC-SHA1) attribute.
    pub fn add_message_integrity_sha1(&mut self, key: &[u8]) {
        let new_len = (self.buf.len() - STUN_HEADER_LEN + 24) as u16;
        self.buf[2..4].copy_from_slice(&new_len.to_be_bytes());
        let mac = hmac_sha1(key, &self.buf);
        self.add_attr(ATTR_MESSAGE_INTEGRITY, &mac);
    }

    /// Appends an RFC 8489 `MESSAGE-INTEGRITY-SHA256` (HMAC-SHA256) attribute.
    pub fn add_message_integrity_sha256(&mut self, key: &[u8]) {
        let new_len = (self.buf.len() - STUN_HEADER_LEN + 36) as u16;
        self.buf[2..4].copy_from_slice(&new_len.to_be_bytes());
        let mac = hmac_sha256(key, &self.buf);
        self.add_attr(ATTR_MESSAGE_INTEGRITY_SHA256, &mac);
    }

    /// Appends an RFC 5389 `FINGERPRINT` attribute.
    pub fn add_fingerprint(&mut self) {
        let new_len = (self.buf.len() - STUN_HEADER_LEN + 8) as u16;
        self.buf[2..4].copy_from_slice(&new_len.to_be_bytes());
        let fp = crc32_ieee(&self.buf) ^ FINGERPRINT_XOR;
        self.add_attr(ATTR_FINGERPRINT, &fp.to_be_bytes());
    }

    /// Returns the finalized STUN message bytes.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        self.update_length();
        self.buf
    }

    fn update_length(&mut self) {
        let body_len = (self.buf.len() - STUN_HEADER_LEN) as u16;
        self.buf[2..4].copy_from_slice(&body_len.to_be_bytes());
    }
}

/// Encodes an address into RFC 5389 XOR format inside `out` and returns bytes written.
pub fn encode_xor_address(addr: SocketAddr, tx_id: &[u8; 12], out: &mut [u8; 20]) -> usize {
    let port_xor = addr.port() ^ ((MAGIC_COOKIE >> 16) as u16);
    out[0] = 0;
    out[2..4].copy_from_slice(&port_xor.to_be_bytes());
    let cookie = MAGIC_COOKIE.to_be_bytes();
    match addr.ip() {
        IpAddr::V4(v4) => {
            out[1] = 0x01;
            let octets = v4.octets();
            for i in 0..4 {
                out[4 + i] = octets[i] ^ cookie[i];
            }
            8
        }
        IpAddr::V6(v6) => {
            out[1] = 0x02;
            let octets = v6.octets();
            for i in 0..4 {
                out[4 + i] = octets[i] ^ cookie[i];
            }
            for i in 0..12 {
                out[8 + i] = octets[4 + i] ^ tx_id[i];
            }
            20
        }
    }
}

/// Decodes an RFC 5389 XOR address attribute value.
pub fn decode_xor_address(value: &[u8], tx_id: &[u8; 12]) -> Result<SocketAddr, StunError> {
    if value.len() < 4 {
        return Err(StunError::InvalidAddressLength(value.len()));
    }
    let family = value[1];
    let port = u16::from_be_bytes([value[2], value[3]]) ^ ((MAGIC_COOKIE >> 16) as u16);
    let cookie = MAGIC_COOKIE.to_be_bytes();
    match family {
        0x01 => {
            if value.len() != 8 {
                return Err(StunError::InvalidAddressLength(value.len()));
            }
            let mut octets = [0u8; 4];
            for i in 0..4 {
                octets[i] = value[4 + i] ^ cookie[i];
            }
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(octets)), port))
        }
        0x02 => {
            if value.len() != 20 {
                return Err(StunError::InvalidAddressLength(value.len()));
            }
            let mut octets = [0u8; 16];
            for i in 0..4 {
                octets[i] = value[4 + i] ^ cookie[i];
            }
            for i in 0..12 {
                octets[4 + i] = value[8 + i] ^ tx_id[i];
            }
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        other => Err(StunError::InvalidAddressFamily(other)),
    }
}

/// Computes IEEE 802.3 CRC-32 for STUN `FINGERPRINT`.
#[must_use]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

/// State of a sans-IO STUN server-reflexive discovery request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StunDiscoveryState {
    Idle,
    Pending,
    Resolved(SocketAddr),
    Failed,
}

/// Outbound datagram produced by `StunDiscoveryClient`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunOutput {
    pub destination: SocketAddr,
    pub data: Vec<u8>,
}

/// Pure sans-IO STUN Binding discovery client with exponential backoff.
///
/// Uses RTO 250 ms -> 500 ms -> 1000 ms -> 2000 ms (4 total attempts).
#[derive(Debug, Clone)]
pub struct StunDiscoveryClient {
    server_addr: SocketAddr,
    transaction_id: [u8; 12],
    state: StunDiscoveryState,
    attempts: u8,
    next_retry_at: Option<Instant>,
    pending_output: Option<StunOutput>,
}

impl StunDiscoveryClient {
    /// Creates a new discovery client targeting `server_addr`.
    #[must_use]
    pub const fn new(server_addr: SocketAddr, transaction_id: [u8; 12]) -> Self {
        Self {
            server_addr,
            transaction_id,
            state: StunDiscoveryState::Idle,
            attempts: 0,
            next_retry_at: None,
            pending_output: None,
        }
    }

    /// Starts sending the initial STUN Binding Request.
    pub fn start(&mut self, now: Instant) {
        if self.state != StunDiscoveryState::Idle {
            return;
        }
        self.state = StunDiscoveryState::Pending;
        self.queue_attempt(now);
    }

    /// Returns the current discovery state.
    #[must_use]
    pub const fn state(&self) -> StunDiscoveryState {
        self.state
    }

    /// Returns the resolved server-reflexive address when available.
    #[must_use]
    pub const fn mapped_address(&self) -> Option<SocketAddr> {
        match self.state {
            StunDiscoveryState::Resolved(addr) => Some(addr),
            _ => None,
        }
    }

    /// Advances retransmission timers at `now`.
    pub fn handle_timeout(&mut self, now: Instant) {
        if self.state != StunDiscoveryState::Pending {
            return;
        }
        let Some(deadline) = self.next_retry_at else {
            return;
        };
        if now < deadline {
            return;
        }
        if self.attempts >= MAX_BINDING_ATTEMPTS {
            self.state = StunDiscoveryState::Failed;
            self.next_retry_at = None;
            return;
        }
        self.queue_attempt(now);
    }

    /// Returns the next deadline when `handle_timeout` should be called.
    #[must_use]
    pub const fn poll_timeout(&self) -> Option<Instant> {
        match self.state {
            StunDiscoveryState::Pending => self.next_retry_at,
            _ => None,
        }
    }

    /// Takes the next encoded Binding Request datagram to send.
    pub const fn poll_output(&mut self) -> Option<StunOutput> {
        self.pending_output.take()
    }

    /// Processes an incoming UDP datagram. Returns `true` if consumed by this client.
    pub fn handle_packet(&mut self, packet: &[u8]) -> bool {
        if self.state != StunDiscoveryState::Pending || !is_stun_message(packet) {
            return false;
        }
        let Ok(msg) = StunMessage::decode(packet) else {
            return false;
        };
        if msg.transaction_id != self.transaction_id {
            return false;
        }
        match msg.msg_type {
            METHOD_BINDING_SUCCESS => {
                if let Ok(Some(addr)) = msg.xor_addr(ATTR_XOR_MAPPED_ADDRESS) {
                    self.state = StunDiscoveryState::Resolved(addr);
                    self.next_retry_at = None;
                    self.pending_output = None;
                    return true;
                }
                false
            }
            METHOD_BINDING_ERROR => {
                self.state = StunDiscoveryState::Failed;
                self.next_retry_at = None;
                self.pending_output = None;
                true
            }
            _ => false,
        }
    }

    fn queue_attempt(&mut self, now: Instant) {
        let mut encoder = StunEncoder::new(METHOD_BINDING_REQUEST, self.transaction_id);
        encoder.add_fingerprint();
        self.pending_output = Some(StunOutput {
            destination: self.server_addr,
            data: encoder.finish(),
        });
        let shift = u32::from(self.attempts);
        let rto_ms = INITIAL_RTO_MS.saturating_mul(1u64 << shift).min(MAX_RTO_MS);
        self.attempts = self.attempts.saturating_add(1);
        self.next_retry_at = Some(now + Duration::from_millis(rto_ms));
    }
}
