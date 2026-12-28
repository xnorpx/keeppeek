// Copyright (C) The Retina Authors
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{ConnectionContext, PacketContext, StreamContext};
use std::{fmt, sync::Arc};

/// An opaque `std::error::Error + Send + Sync + 'static` implementation.
///
/// Currently the focus is on providing detailed human-readable error messages.
/// In most cases they have enough information to find the offending packet
/// in Wireshark.
///
/// If you wish to inspect Retina errors programmatically, or if you need
/// errors formatted in a different way, please file an issue on the `retina`
/// repository.
#[derive(Clone)]
pub struct Error(pub(crate) Arc<ErrorInt>);

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for Error {}

#[derive(Debug)]
pub enum ErrorInt {
    /// The method's caller provided an invalid argument.
    InvalidArgument(String),

    PacketError {
        conn_ctx: ConnectionContext,
        stream_ctx: StreamContext,
        pkt_ctx: PacketContext,
        #[expect(
            dead_code,
            reason = "stream index retained for Debug diagnostic output"
        )]
        stream_id: usize,
        description: String,
    },

    RtpPacketError {
        conn_ctx: ConnectionContext,
        stream_ctx: StreamContext,
        pkt_ctx: crate::PacketContext,
        #[expect(
            dead_code,
            reason = "stream index retained for Debug diagnostic output"
        )]
        stream_id: usize,
        ssrc: u32,
        sequence_number: u16,
        description: String,
    },

    Unsupported(String),
}

impl fmt::Display for ErrorInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "Invalid argument: {msg}"),
            Self::PacketError {
                conn_ctx,
                stream_ctx,
                pkt_ctx,
                description,
                ..
            } => write!(
                f,
                "{description}\n\nconn: {conn_ctx}\nstream: {stream_ctx}\npkt: {pkt_ctx}"
            ),
            Self::RtpPacketError {
                conn_ctx,
                stream_ctx,
                pkt_ctx,
                ssrc,
                sequence_number,
                description,
                ..
            } => write!(
                f,
                "{description}\n\nconn: {conn_ctx}\nstream: {stream_ctx}\nssrc: {ssrc:08x}\nseq: {sequence_number}\npkt: {pkt_ctx}"
            ),
            Self::Unsupported(msg) => write!(f, "Unsupported: {msg}"),
        }
    }
}

impl std::error::Error for ErrorInt {}
