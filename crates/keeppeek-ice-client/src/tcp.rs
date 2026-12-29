// SPDX-License-Identifier: MIT OR Apache-2.0

//! RFC 5766 / RFC 8656 §12.5 stream framing and deframing for TURN over TCP.

use crate::stun::{STUN_HEADER_LEN, is_channel_data};
use std::fmt;

pub const CHANNEL_DATA_HEADER_LEN: usize = 4;
pub const MAX_TCP_FRAME_BYTES: usize = 4_096;
pub const MAX_TCP_BUFFER_BYTES: usize = 16 * 1024;

/// Decoded TURN-over-TCP frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TcpFrame {
    Stun(Vec<u8>),
    ChannelData { channel: u16, payload: Vec<u8> },
}

/// Errors produced by `TcpFramer` on malformed or oversized stream input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpFramerError {
    InvalidLeadingByte(u8),
    UnalignedStunLength(usize),
    FrameTooLarge(usize),
    BufferOverflow,
}

impl fmt::Display for TcpFramerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLeadingByte(b) => {
                write!(f, "invalid TURN TCP leading byte 0x{b:02x}")
            }
            Self::UnalignedStunLength(len) => {
                write!(f, "TURN TCP STUN length {len} is not 4-byte aligned")
            }
            Self::FrameTooLarge(len) => {
                write!(
                    f,
                    "TURN TCP frame length {len} exceeds {MAX_TCP_FRAME_BYTES}"
                )
            }
            Self::BufferOverflow => f.write_str("TURN TCP deframer buffer overflow"),
        }
    }
}

impl std::error::Error for TcpFramerError {}

/// Bounded stream deframer handling arbitrary TCP chunk splits and coalescing.
#[derive(Debug, Clone, Default)]
pub struct TcpFramer {
    buf: Vec<u8>,
}

impl TcpFramer {
    /// Creates an empty framer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(2_048),
        }
    }

    /// Appends raw TCP bytes into the bounded internal buffer.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), TcpFramerError> {
        let new_len = self
            .buf
            .len()
            .checked_add(bytes.len())
            .ok_or(TcpFramerError::BufferOverflow)?;
        if new_len > MAX_TCP_BUFFER_BYTES {
            return Err(TcpFramerError::BufferOverflow);
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    /// Extracts the next complete STUN or `ChannelData` frame, if buffered.
    pub fn next_frame(&mut self) -> Result<Option<TcpFrame>, TcpFramerError> {
        let Some(&first) = self.buf.first() else {
            return Ok(None);
        };
        if (first & 0xC0) == 0 {
            self.next_stun_frame()
        } else if is_channel_data(first) {
            self.next_channel_data_frame()
        } else {
            Err(TcpFramerError::InvalidLeadingByte(first))
        }
    }

    /// Returns the number of unread buffered bytes.
    #[must_use]
    pub const fn buffered_len(&self) -> usize {
        self.buf.len()
    }

    fn next_stun_frame(&mut self) -> Result<Option<TcpFrame>, TcpFramerError> {
        if self.buf.len() < STUN_HEADER_LEN {
            return Ok(None);
        }
        let body_len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
        if (body_len & 3) != 0 {
            return Err(TcpFramerError::UnalignedStunLength(body_len));
        }
        let total_len = STUN_HEADER_LEN + body_len;
        if total_len > MAX_TCP_FRAME_BYTES {
            return Err(TcpFramerError::FrameTooLarge(total_len));
        }
        if self.buf.len() < total_len {
            return Ok(None);
        }
        let frame = self.buf.drain(..total_len).collect();
        Ok(Some(TcpFrame::Stun(frame)))
    }

    fn next_channel_data_frame(&mut self) -> Result<Option<TcpFrame>, TcpFramerError> {
        if self.buf.len() < CHANNEL_DATA_HEADER_LEN {
            return Ok(None);
        }
        let channel = u16::from_be_bytes([self.buf[0], self.buf[1]]);
        let payload_len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
        let padded_len = (payload_len + 3) & !3;
        let total_len = CHANNEL_DATA_HEADER_LEN + padded_len;
        if total_len > MAX_TCP_FRAME_BYTES {
            return Err(TcpFramerError::FrameTooLarge(total_len));
        }
        if self.buf.len() < total_len {
            return Ok(None);
        }
        let payload =
            self.buf[CHANNEL_DATA_HEADER_LEN..CHANNEL_DATA_HEADER_LEN + payload_len].to_vec();
        self.buf.drain(..total_len);
        Ok(Some(TcpFrame::ChannelData { channel, payload }))
    }
}

/// Encodes a `ChannelData` message with RFC 5766/8656 4-byte TCP padding.
#[must_use]
pub fn frame_tcp_channel_data(channel: u16, payload: &[u8]) -> Vec<u8> {
    assert!(
        (0x4000..=0x7FFF).contains(&channel),
        "channel number out of range"
    );
    assert!(payload.len() <= u16::MAX as usize, "payload too large");
    let padded_len = (payload.len() + 3) & !3;
    let mut out = Vec::with_capacity(CHANNEL_DATA_HEADER_LEN + padded_len);
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out.resize(CHANNEL_DATA_HEADER_LEN + padded_len, 0);
    out
}

/// Returns a STUN message unchanged for TCP framing (already 4-byte aligned).
#[must_use]
pub fn frame_tcp_stun(stun_bytes: Vec<u8>) -> Vec<u8> {
    debug_assert_eq!(
        stun_bytes.len() & 3,
        0,
        "STUN message must be 4-byte aligned"
    );
    stun_bytes
}
