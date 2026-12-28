//! Runtime-agnostic RTSP control-plane state machine.
//!
//! The caller owns sockets and time. After every [`RtspClient::handle_input`]
//! call, drain [`RtspClient::poll_output`] until it returns [`Output::Timeout`].

use super::{
    channel_mapping::{ChannelMappings, ChannelType},
    sanitize::{SafeUrl, sanitize_rtp_info, sanitize_sdp, sanitize_url_str},
};
use crate::rtsp::{
    inputs::{Contiguous, Input as _},
    msg,
    parse::{FeedError, Parser},
};
use bytes::{Buf, Bytes, BytesMut};
use std::{
    collections::VecDeque,
    io::Cursor,
    net::IpAddr,
    time::{Duration, Instant, SystemTime},
};
use url::Url;

const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_SESSION_TIMEOUT_SECS: u32 = 60;
const DEFAULT_USER_AGENT: &str = concat!("retina_", env!("CARGO_PKG_VERSION"));
// Holds a full 4K IDR burst that arrives over UDP before TCP delivers `PLAY 200 OK`.
const MAX_PENDING_UDP_DATAGRAMS: usize = 512;
const MAX_PENDING_UDP_BYTES: usize = 2 * 1024 * 1024;
const RTSP_FRAMER_INPUT_CHUNK_SIZE: usize = 4096;
const RTSP_FRAMER_SLAB_BYTES: usize = 65_536;

/// A pair of caller-supplied clocks associated with an I/O event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Time {
    /// A monotonic clock used for deadlines and media ordering.
    pub monotonic: Instant,
    /// A wall clock used exclusively for diagnostics.
    pub wall: SystemTime,
}

/// An opaque identifier assigned to one caller-owned TCP connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TcpConnectionId(u64);

impl TcpConnectionId {
    /// Returns the stable numeric identifier assigned by the client.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A TCP destination requested by the RTSP core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TcpConnectTarget {
    /// The DNS name or numeric IP address to connect.
    pub host: Box<str>,
    /// The RTSP TCP port.
    pub port: u16,
}

/// Configuration for a runtime-agnostic RTSP client.
#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// Maximum time between an acknowledged control request write and its response.
    pub response_timeout: Duration,
    /// Credentials to use when the RTSP server requests Digest authentication.
    pub credentials: Option<super::Credentials>,
    /// Policy for RTCP packets whose SSRC differs from the RTP stream.
    pub unknown_rtcp_ssrc: super::UnknownRtcpSsrcPolicy,
    /// Allocator used by video depacketizers to reserve each assembled frame buffer.
    pub frame_allocator: fn(usize) -> Vec<u8>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            response_timeout: DEFAULT_RESPONSE_TIMEOUT,
            credentials: None,
            unknown_rtcp_ssrc: super::UnknownRtcpSsrcPolicy::Default,
            frame_allocator: Vec::with_capacity,
        }
    }
}

/// A command issued by the application.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Command {
    /// Open a connection and issue an RTSP `DESCRIBE` request.
    Describe { url: Url },
    /// Set up one described stream using TCP interleaved RTP/RTCP transport.
    Setup { stream: usize },
    /// Set up one described stream using UDP RTP/RTCP transport.
    SetupUdp { stream: usize, client_port: u16 },
    /// Start playback for every configured stream in the presentation.
    Play,
}

/// Identifies the kind of UDP media datagram delivered to the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UdpPacketKind {
    Rtp,
    Rtcp,
}

/// A mutation supplied by the caller.
#[derive(Debug)]
#[non_exhaustive]
pub enum Input<'a> {
    /// Starts a protocol operation at the supplied time.
    Command { time: Time, command: Command },
    /// Reports a successful caller-owned TCP connection.
    TcpConnected {
        time: Time,
        connection: TcpConnectionId,
    },
    /// Reports a failed caller-owned TCP connection attempt.
    TcpConnectFailed {
        time: Time,
        connection: TcpConnectionId,
        error: Box<str>,
    },
    /// Delivers bytes read from a caller-owned TCP connection.
    TcpData {
        time: Time,
        connection: TcpConnectionId,
        data: &'a [u8],
    },
    /// Delivers one RTP or RTCP datagram for a configured UDP stream.
    UdpData {
        time: Time,
        stream: usize,
        kind: UdpPacketKind,
        data: &'a [u8],
    },
    /// Acknowledges that a requested TCP transmission was fully written.
    TcpWriteCompleted {
        time: Time,
        connection: TcpConnectionId,
    },
    /// Reports that the caller-owned TCP connection has closed.
    TcpClosed {
        time: Time,
        connection: TcpConnectionId,
    },
    /// Advances the caller-owned monotonic clock.
    Timeout { time: Time },
}

/// Work or an event emitted by [`RtspClient`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Output {
    /// The caller must open a TCP connection and later report its result.
    OpenTcp {
        connection: TcpConnectionId,
        target: TcpConnectTarget,
    },
    /// The caller must write these bytes and later report completion or closure.
    TcpTransmit {
        connection: TcpConnectionId,
        data: Bytes,
    },
    /// The caller should close this TCP connection.
    CloseTcp { connection: TcpConnectionId },
    /// An observable RTSP lifecycle or protocol event.
    Event(Event),
    /// The next deadline. `None` means no timer is currently required.
    Timeout(Option<Instant>),
}

/// An RTSP protocol event emitted by [`RtspClient`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A requested TCP connection was established.
    TcpConnected { connection: TcpConnectionId },
    /// A requested TCP connection failed.
    TcpConnectFailed {
        connection: TcpConnectionId,
        error: Box<str>,
    },
    /// The TCP connection closed.
    TcpClosed { connection: TcpConnectionId },
    /// A `DESCRIBE` response was received.
    DescribeResponse {
        connection: TcpConnectionId,
        received_at: Time,
        response: msg::Response,
        body: Bytes,
    },
    /// A `SETUP` response was received.
    SetupResponse {
        connection: TcpConnectionId,
        received_at: Time,
        stream: usize,
        response: msg::Response,
        body: Bytes,
    },
    /// A UDP stream was configured with the server's media endpoint.
    UdpSetup {
        stream: usize,
        source: Option<IpAddr>,
        server_port: u16,
    },
    /// A `PLAY` response was received.
    PlayResponse {
        connection: TcpConnectionId,
        received_at: Time,
        response: msg::Response,
        body: Bytes,
    },
    /// A decoded media frame or RTCP compound packet was received.
    CodecItem(crate::codec::CodecItem),
    /// A non-lifecycle RTSP message was received after the initial response.
    Message {
        connection: TcpConnectionId,
        received_at: Time,
        message: msg::Message,
        body: Bytes,
    },
    /// A request response deadline elapsed.
    RequestTimedOut {
        connection: TcpConnectionId,
        cseq: u32,
    },
}

/// Public state of the initial RTSP control lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientState {
    /// No active RTSP operation exists.
    Idle,
    /// Waiting for a caller-owned TCP connection.
    Connecting,
    /// Waiting for the caller to complete the `DESCRIBE` write.
    AwaitingDescribeWrite,
    /// Waiting for a `DESCRIBE` response.
    AwaitingDescribeResponse,
    /// Waiting for the caller to complete a `SETUP` write.
    AwaitingSetupWrite,
    /// Waiting for a `SETUP` response.
    AwaitingSetupResponse,
    /// Waiting for the caller to complete a `PLAY` write.
    AwaitingPlayWrite,
    /// Waiting for a `PLAY` response.
    AwaitingPlayResponse,
    /// A successful `DESCRIBE` response was received.
    Described,
    /// A successful `PLAY` response was received.
    Playing,
    /// The active TCP connection was closed.
    Closed,
    /// The active operation ended with a terminal failure.
    Failed,
}

/// Runtime-neutral errors from invalid caller/core interaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreError {
    /// A command or transport outcome was invalid for the current client state.
    InvalidState(String),
    /// The requested RTSP URL could not be used by the control client.
    InvalidUrl(String),
    /// The caller supplied a wall clock outside the supported range.
    InvalidTime(String),
    /// The RTSP TCP byte stream was malformed.
    Framing(String),
    /// The server response did not match the pending request.
    UnexpectedResponse(String),
    /// Encoding a known-valid RTSP request unexpectedly failed.
    Encoding(String),
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidState(msg) => write!(f, "invalid RTSP client state: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "invalid RTSP URL: {msg}"),
            Self::InvalidTime(msg) => write!(f, "invalid RTSP event time: {msg}"),
            Self::Framing(msg) => write!(f, "RTSP framing error: {msg}"),
            Self::UnexpectedResponse(msg) => write!(f, "unexpected RTSP response: {msg}"),
            Self::Encoding(msg) => write!(f, "unable to encode RTSP request: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {}

/// A complete RTSP message extracted from a TCP byte stream.
#[derive(Debug)]
pub struct FramedMessage {
    /// Parsed RTSP message head.
    pub message: msg::Message,
    /// Complete RTSP body bytes.
    pub body: Bytes,
}

/// Incremental, runtime-neutral RTSP TCP framer.
#[derive(Default)]
pub struct RtspFramer {
    parser: Parser,
    buffer: BytesMut,
    max_message_size: Option<usize>,
}

impl RtspFramer {
    /// Creates a framer that rejects RTSP requests or responses larger than `max_message_size`.
    pub fn with_max_message_size(max_message_size: usize) -> Self {
        Self {
            parser: Parser::builder().max_message_size(max_message_size).build(),
            buffer: BytesMut::new(),
            max_message_size: Some(max_message_size),
        }
    }

    /// Appends TCP bytes and returns every newly completed RTSP message.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<FramedMessage>, CoreError> {
        let mut messages = Vec::new();
        self.push_with(data, |msg| {
            messages.push(msg);
            Ok(())
        })?;
        Ok(messages)
    }

    /// Appends TCP bytes and delivers each completed RTSP message to `on_message`.
    pub fn push_with(
        &mut self,
        data: &[u8],
        mut on_message: impl FnMut(FramedMessage) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        let chunk_size = self
            .max_message_size
            .map_or(data.len(), |_| RTSP_FRAMER_INPUT_CHUNK_SIZE);
        let slab_size = self.max_message_size.map_or(RTSP_FRAMER_SLAB_BYTES, |max| {
            max.min(RTSP_FRAMER_SLAB_BYTES)
        });
        let mut offset = 0;

        loop {
            if offset < data.len() {
                let end = offset + chunk_size.min(data.len() - offset);
                let chunk = &data[offset..end];
                if self.buffer.capacity() - self.buffer.len() < chunk.len() {
                    self.buffer.reserve(chunk.len().max(slab_size));
                }
                self.buffer.extend_from_slice(chunk);
                offset = end;
            }
            self.drain_messages(&mut on_message)?;
            if offset == data.len() {
                return Ok(());
            }
        }
    }

    fn drain_messages(
        &mut self,
        on_message: &mut impl FnMut(FramedMessage) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        loop {
            let initial_len = self.buffer.len();
            let mut input = Contiguous::new(&self.buffer, true);
            let parsed = self.parser.feed(&mut input);
            let consumed = initial_len - input.len();

            match parsed {
                Ok(Some((message, body))) => {
                    let body = if body.is_empty() {
                        self.buffer.advance(consumed);
                        Bytes::new()
                    } else {
                        let body_offset = body.as_ptr() as usize - self.buffer.as_ptr() as usize;
                        let body_len = body.len();
                        debug_assert!(
                            body_offset
                                .checked_add(body_len)
                                .is_some_and(|end| end <= consumed)
                        );
                        // Zero-copy slice out of the shared framing slab.
                        let frame = self.buffer.split_to(consumed).freeze();
                        frame.slice(body_offset..body_offset + body_len)
                    };
                    on_message(FramedMessage { message, body })?;
                }
                Ok(None) | Err(FeedError::Incomplete(_)) => {
                    if consumed > 0 {
                        self.buffer.advance(consumed);
                    }
                    return Ok(());
                }
                Err(error) => {
                    self.buffer = BytesMut::new();
                    return Err(CoreError::Framing(error.to_string()));
                }
            }
        }
    }
}

enum Phase {
    Idle,
    Connecting {
        connection: TcpConnectionId,
        url: Url,
    },
    AwaitingDescribeWrite {
        connection: TcpConnectionId,
        url: Url,
        cseq: u32,
    },
    AwaitingDescribeResponse {
        connection: TcpConnectionId,
        url: Url,
        cseq: u32,
        deadline: Instant,
    },
    AwaitingSetupWrite {
        connection: TcpConnectionId,
        url: Url,
        stream: usize,
        transport: SetupTransport,
        cseq: u32,
    },
    AwaitingSetupResponse {
        connection: TcpConnectionId,
        url: Url,
        stream: usize,
        transport: SetupTransport,
        cseq: u32,
        deadline: Instant,
    },
    AwaitingPlayWrite {
        connection: TcpConnectionId,
        url: Url,
        cseq: u32,
    },
    AwaitingPlayResponse {
        connection: TcpConnectionId,
        url: Url,
        cseq: u32,
        deadline: Instant,
    },
    Described {
        connection: TcpConnectionId,
        url: Url,
    },
    Playing {
        connection: TcpConnectionId,
        url: Url,
        keepalive: KeepaliveState,
        pending_writes: usize,
    },
    Closed,
    Failed,
}

#[derive(Clone, Copy)]
enum KeepaliveState {
    Scheduled {
        next_send: Instant,
    },
    AwaitingResponse {
        cseq: u32,
        retried_auth: bool,
        response_deadline: Option<Instant>,
        saw_media: bool,
    },
}

#[derive(Clone, Copy)]
enum SetupTransport {
    Tcp { channel_id: u8 },
    Udp { client_port: u16 },
}

struct SetupResponseContext {
    connection: TcpConnectionId,
    cseq: u32,
    stream: usize,
    transport: SetupTransport,
    url: Url,
}

struct PendingUdpDatagram {
    time: Time,
    stream: usize,
    kind: UdpPacketKind,
    data: Bytes,
}

/// A runtime-neutral RTSP control-plane client.
pub struct RtspClient {
    options: ClientOptions,
    max_message_size: Option<usize>,
    phase: Phase,
    next_connection: u64,
    next_cseq: u32,
    framer: RtspFramer,
    presentation: Option<super::Presentation>,
    channels: ChannelMappings,
    session: Option<super::parse::SessionHeader>,
    connection_context: Option<crate::ConnectionContext>,
    requested_auth: Option<super::auth::PasswordClient>,
    udp_slab: BytesMut,
    pending_udp: VecDeque<PendingUdpDatagram>,
    pending_udp_bytes: usize,
    outputs: VecDeque<Output>,
}

impl Default for RtspClient {
    fn default() -> Self {
        Self::new(ClientOptions::default())
    }
}

impl RtspClient {
    /// Creates a new client with caller-controlled I/O and time.
    pub fn new(options: ClientOptions) -> Self {
        Self::new_with_message_limit(options, None)
    }

    /// Creates a client that rejects RTSP messages larger than `max_message_size` bytes.
    pub fn with_max_message_size(options: ClientOptions, max_message_size: usize) -> Self {
        Self::new_with_message_limit(options, Some(max_message_size))
    }

    fn new_with_message_limit(options: ClientOptions, max_message_size: Option<usize>) -> Self {
        let framer = make_rtsp_framer(max_message_size);
        Self {
            options,
            max_message_size,
            phase: Phase::Idle,
            next_connection: 1,
            next_cseq: 1,
            framer,
            presentation: None,
            channels: ChannelMappings::default(),
            session: None,
            connection_context: None,
            requested_auth: None,
            udp_slab: BytesMut::new(),
            pending_udp: VecDeque::new(),
            pending_udp_bytes: 0,
            outputs: VecDeque::new(),
        }
    }

    /// Returns the current public lifecycle state.
    pub const fn state(&self) -> ClientState {
        match self.phase {
            Phase::Idle => ClientState::Idle,
            Phase::Connecting { .. } => ClientState::Connecting,
            Phase::AwaitingDescribeWrite { .. } => ClientState::AwaitingDescribeWrite,
            Phase::AwaitingDescribeResponse { .. } => ClientState::AwaitingDescribeResponse,
            Phase::AwaitingSetupWrite { .. } => ClientState::AwaitingSetupWrite,
            Phase::AwaitingSetupResponse { .. } => ClientState::AwaitingSetupResponse,
            Phase::AwaitingPlayWrite { .. } => ClientState::AwaitingPlayWrite,
            Phase::AwaitingPlayResponse { .. } => ClientState::AwaitingPlayResponse,
            Phase::Described { .. } => ClientState::Described,
            Phase::Playing { .. } => ClientState::Playing,
            Phase::Closed => ClientState::Closed,
            Phase::Failed => ClientState::Failed,
        }
    }

    /// Returns the described presentation URL after a successful `DESCRIBE` response.
    pub const fn described_url(&self) -> Option<&Url> {
        match &self.phase {
            Phase::Described { url, .. } | Phase::Playing { url, .. } => Some(url),
            _ => None,
        }
    }

    /// Returns the streams parsed from the successful `DESCRIBE` response.
    pub fn streams(&self) -> Option<&[super::Stream]> {
        self.presentation
            .as_ref()
            .map(|presentation| presentation.streams.as_ref())
    }

    /// Applies one caller-supplied mutation.
    pub fn handle_input(&mut self, input: Input<'_>) -> Result<(), CoreError> {
        match input {
            Input::Command { time, command } => self.handle_command(time, command),
            Input::TcpConnected { time, connection } => self.handle_tcp_connected(time, connection),
            Input::TcpConnectFailed {
                connection, error, ..
            } => self.handle_tcp_connect_failed(connection, error),
            Input::TcpData {
                time,
                connection,
                data,
            } => self.handle_tcp_data(time, connection, data),
            Input::UdpData {
                time,
                stream,
                kind,
                data,
            } => self.handle_udp_data(time, stream, kind, data),
            Input::TcpWriteCompleted { time, connection } => {
                self.handle_tcp_write_completed(time, connection)
            }
            Input::TcpClosed { connection, .. } => self.handle_tcp_closed(connection),
            Input::Timeout { time } => self.handle_timeout(time),
        }
    }

    /// Returns the next work item or the next deadline after all work is drained.
    pub fn poll_output(&mut self) -> Output {
        self.outputs
            .pop_front()
            .unwrap_or(Output::Timeout(self.deadline()))
    }

    fn handle_command(&mut self, _time: Time, command: Command) -> Result<(), CoreError> {
        match command {
            Command::Describe { url } => {
                if !matches!(self.phase, Phase::Idle | Phase::Closed | Phase::Failed) {
                    return Err(CoreError::InvalidState(
                        "a control operation is already active".to_string(),
                    ));
                }
                let target = connect_target(&url)?;
                let connection = TcpConnectionId(self.next_connection);
                self.next_connection += 1;
                self.next_cseq = 1;
                self.framer = make_rtsp_framer(self.max_message_size);
                self.presentation = None;
                self.channels = ChannelMappings::default();
                self.session = None;
                self.connection_context = None;
                self.requested_auth = None;
                self.udp_slab.clear();
                self.pending_udp.clear();
                self.pending_udp_bytes = 0;
                self.phase = Phase::Connecting { connection, url };
                self.outputs
                    .push_back(Output::OpenTcp { connection, target });
            }
            Command::Setup { stream } => self.start_tcp_setup(stream)?,
            Command::SetupUdp {
                stream,
                client_port,
            } => self.start_udp_setup(stream, client_port)?,
            Command::Play => self.start_play()?,
        }

        Ok(())
    }

    fn handle_tcp_connected(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
    ) -> Result<(), CoreError> {
        let (expected_connection, url) = match &self.phase {
            Phase::Connecting { connection, url } => (*connection, url.clone()),
            _ => {
                return Err(CoreError::InvalidState(
                    "received TCP connection success without a pending connection".to_string(),
                ));
            }
        };
        if connection != expected_connection {
            return Err(unexpected_connection(expected_connection, connection));
        }

        self.connection_context = Some(
            crate::ConnectionContext::unspecified_at(time.wall)
                .map_err(|error| CoreError::InvalidTime(error.to_string()))?,
        );
        log::debug!(
            "rtsp tcp connected conn={} url={}",
            connection.get(),
            SafeUrl(&url)
        );
        let cseq = self.take_cseq()?;
        let authorization = self.authorization(&url, &msg::Method::DESCRIBE)?;
        let data = describe_request(&url, cseq, authorization)?;
        self.phase = Phase::AwaitingDescribeWrite {
            connection,
            url,
            cseq,
        };
        self.outputs
            .push_back(Output::Event(Event::TcpConnected { connection }));
        self.outputs
            .push_back(Output::TcpTransmit { connection, data });
        Ok(())
    }

    fn handle_tcp_connect_failed(
        &mut self,
        connection: TcpConnectionId,
        error: Box<str>,
    ) -> Result<(), CoreError> {
        let expected_connection = phase_connection(&self.phase).ok_or_else(|| {
            CoreError::InvalidState(
                "received TCP connection failure without an active connection".to_string(),
            )
        })?;
        if connection != expected_connection {
            return Err(unexpected_connection(expected_connection, connection));
        }

        self.phase = Phase::Failed;
        log::debug!(
            "rtsp tcp connect failed conn={} error={error}",
            connection.get()
        );
        self.outputs
            .push_back(Output::Event(Event::TcpConnectFailed { connection, error }));
        Ok(())
    }

    fn handle_tcp_write_completed(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
    ) -> Result<(), CoreError> {
        let (expected_connection, next_phase) = match &mut self.phase {
            Phase::AwaitingDescribeWrite {
                connection,
                url,
                cseq,
            } => (
                *connection,
                Phase::AwaitingDescribeResponse {
                    connection: *connection,
                    url: url.clone(),
                    cseq: *cseq,
                    deadline: time.monotonic + self.options.response_timeout,
                },
            ),
            Phase::AwaitingSetupWrite {
                connection,
                url,
                stream,
                transport,
                cseq,
            } => (
                *connection,
                Phase::AwaitingSetupResponse {
                    connection: *connection,
                    url: url.clone(),
                    stream: *stream,
                    transport: *transport,
                    cseq: *cseq,
                    deadline: time.monotonic + self.options.response_timeout,
                },
            ),
            Phase::AwaitingPlayWrite {
                connection,
                url,
                cseq,
            } => (
                *connection,
                Phase::AwaitingPlayResponse {
                    connection: *connection,
                    url: url.clone(),
                    cseq: *cseq,
                    deadline: time.monotonic + self.options.response_timeout,
                },
            ),
            Phase::Playing {
                connection: expected_connection,
                keepalive,
                pending_writes,
                ..
            } if *pending_writes > 0 => {
                let expected_connection = *expected_connection;
                if connection != expected_connection {
                    return Err(unexpected_connection(expected_connection, connection));
                }
                *pending_writes -= 1;
                if *pending_writes == 0
                    && let KeepaliveState::AwaitingResponse {
                        response_deadline, ..
                    } = keepalive
                {
                    *response_deadline = Some(time.monotonic + self.options.response_timeout);
                }
                return Ok(());
            }
            _ => {
                return Err(CoreError::InvalidState(
                    "received TCP write completion without a pending RTSP request write"
                        .to_string(),
                ));
            }
        };
        if connection != expected_connection {
            return Err(unexpected_connection(expected_connection, connection));
        }

        self.phase = next_phase;
        Ok(())
    }

    fn handle_tcp_data(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        data: &[u8],
    ) -> Result<(), CoreError> {
        let expected_connection = phase_connection(&self.phase).ok_or_else(|| {
            CoreError::InvalidState("received TCP data without an active connection".to_string())
        })?;
        if connection != expected_connection {
            return Err(unexpected_connection(expected_connection, connection));
        }
        if matches!(self.phase, Phase::AwaitingDescribeWrite { .. }) {
            return Err(CoreError::InvalidState(
                "received TCP data before the DESCRIBE write completed".to_string(),
            ));
        }

        // Detach framer briefly so push_with streams directly into handle_framed_message without a Vec.
        let mut framer = std::mem::take(&mut self.framer);
        let mut cached_pkt_ctx = None;
        let result = framer.push_with(data, |framed| {
            self.handle_framed_message(time, connection, framed, &mut cached_pkt_ctx)
        });
        self.framer = framer;
        result
    }

    fn handle_framed_message(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        framed: FramedMessage,
        cached_pkt_ctx: &mut Option<crate::PacketContext>,
    ) -> Result<(), CoreError> {
        match &self.phase {
            Phase::AwaitingDescribeResponse {
                connection: expected_connection,
                cseq,
                url,
                ..
            } => {
                let expected_connection = *expected_connection;
                let cseq = *cseq;
                let url = url.clone();
                if connection != expected_connection {
                    return Err(unexpected_connection(expected_connection, connection));
                }
                self.handle_describe_response(time, connection, cseq, url, framed)
            }
            Phase::AwaitingSetupResponse {
                connection: expected_connection,
                cseq,
                stream,
                transport,
                url,
                ..
            } => {
                let expected_connection = *expected_connection;
                let cseq = *cseq;
                let stream = *stream;
                let transport = *transport;
                let url = url.clone();
                if connection != expected_connection {
                    return Err(unexpected_connection(expected_connection, connection));
                }
                self.handle_setup_response(
                    time,
                    SetupResponseContext {
                        connection,
                        cseq,
                        stream,
                        transport,
                        url,
                    },
                    framed,
                )
            }
            Phase::AwaitingPlayResponse {
                connection: expected_connection,
                cseq,
                url,
                ..
            } => {
                let expected_connection = *expected_connection;
                let cseq = *cseq;
                let url = url.clone();
                if connection != expected_connection {
                    return Err(unexpected_connection(expected_connection, connection));
                }
                if matches!(framed.message, msg::Message::Data(_)) {
                    return Ok(());
                }
                self.handle_play_response(time, connection, cseq, url, framed)
            }
            Phase::Described {
                connection: expected_connection,
                ..
            } => {
                if connection != *expected_connection {
                    return Err(unexpected_connection(*expected_connection, connection));
                }
                self.outputs.push_back(Output::Event(Event::Message {
                    connection,
                    received_at: time,
                    message: framed.message,
                    body: framed.body,
                }));
                Ok(())
            }
            Phase::Playing {
                connection: expected_connection,
                ..
            } => {
                if connection != *expected_connection {
                    return Err(unexpected_connection(*expected_connection, connection));
                }
                self.handle_playing_message(time, connection, framed, cached_pkt_ctx)
            }
            _ => Err(CoreError::InvalidState(
                "received a complete RTSP message in the current state".to_string(),
            )),
        }
    }

    fn handle_describe_response(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        cseq: u32,
        url: Url,
        framed: FramedMessage,
    ) -> Result<(), CoreError> {
        let (response, body) = expected_response(framed, cseq, "DESCRIBE")?;
        if response.status_code == msg::StatusCode::UNAUTHORIZED {
            return self.handle_describe_unauthorized(time, connection, cseq, url, response, body);
        }
        if response.status_code.is_success() {
            match super::parse::parse_describe(url.clone(), &response, &body) {
                Ok(mut presentation) => {
                    for stream in &mut presentation.streams {
                        if let Ok(depacketizer) = &mut stream.depacketizer {
                            depacketizer.set_frame_allocator(self.options.frame_allocator);
                        }
                    }
                    log_presentation_summary(connection, &url, &presentation);
                    self.presentation = Some(presentation);
                    self.phase = Phase::Described { connection, url };
                }
                Err(description) => {
                    log::debug!(
                        "rtsp describe parse failed conn={} cseq={cseq} error={description}",
                        connection.get()
                    );
                    self.phase = Phase::Failed;
                    self.outputs.push_back(Output::CloseTcp { connection });
                    self.outputs
                        .push_back(Output::Event(Event::DescribeResponse {
                            connection,
                            received_at: time,
                            response,
                            body,
                        }));
                    return Err(CoreError::UnexpectedResponse(format!(
                        "unable to parse DESCRIBE response: {description}"
                    )));
                }
            }
        } else {
            log::debug!(
                "rtsp describe error conn={} cseq={cseq} status={}",
                connection.get(),
                response.status_code
            );
            self.phase = Phase::Failed;
            self.outputs.push_back(Output::CloseTcp { connection });
        }
        self.outputs
            .push_back(Output::Event(Event::DescribeResponse {
                connection,
                received_at: time,
                response,
                body,
            }));
        Ok(())
    }

    fn handle_describe_unauthorized(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        cseq: u32,
        url: Url,
        response: msg::Response,
        body: Bytes,
    ) -> Result<(), CoreError> {
        if let Err(error) = self.accept_auth_challenge(&response) {
            log::debug!(
                "rtsp describe auth failed conn={} cseq={cseq} error={error}",
                connection.get()
            );
            self.phase = Phase::Failed;
            self.outputs.push_back(Output::CloseTcp { connection });
            self.outputs
                .push_back(Output::Event(Event::DescribeResponse {
                    connection,
                    received_at: time,
                    response,
                    body,
                }));
            return Err(error);
        }
        let retry_cseq = self.take_cseq()?;
        log::debug!(
            "rtsp describe 401 retry conn={} cseq={cseq} retry_cseq={retry_cseq} url={}",
            connection.get(),
            SafeUrl(&url)
        );
        let authorization = self.authorization(&url, &msg::Method::DESCRIBE)?;
        let data = describe_request(&url, retry_cseq, authorization)?;
        self.phase = Phase::AwaitingDescribeWrite {
            connection,
            url,
            cseq: retry_cseq,
        };
        self.outputs
            .push_back(Output::Event(Event::DescribeResponse {
                connection,
                received_at: time,
                response,
                body,
            }));
        self.outputs
            .push_back(Output::TcpTransmit { connection, data });
        Ok(())
    }

    fn handle_playing_message(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        framed: FramedMessage,
        cached_pkt_ctx: &mut Option<crate::PacketContext>,
    ) -> Result<(), CoreError> {
        match framed.message {
            msg::Message::Data(data) => {
                if self.channels.lookup(data.channel_id).is_none() {
                    self.outputs.push_back(Output::Event(Event::Message {
                        connection,
                        received_at: time,
                        message: msg::Message::Data(data),
                        body: framed.body,
                    }));
                    return Ok(());
                }
                self.decode_interleaved_rtp(time, data.channel_id, framed.body, cached_pkt_ctx)?;
                self.note_playing_media();
            }
            msg::Message::Response(response) => {
                if let Some((url, cseq, retried_auth)) = self.pending_keepalive_cseq(&response) {
                    return self.handle_keepalive_response(
                        time,
                        connection,
                        url,
                        cseq,
                        retried_auth,
                        response,
                    );
                }
                if response.status_code == msg::StatusCode::SESSION_NOT_FOUND {
                    self.fail_playing_connection(connection);
                    return Err(CoreError::UnexpectedResponse(
                        "RTSP OPTIONS keepalive returned 454".to_string(),
                    ));
                }
                self.outputs.push_back(Output::Event(Event::Message {
                    connection,
                    received_at: time,
                    message: msg::Message::Response(response),
                    body: framed.body,
                }));
            }
            message => {
                self.outputs.push_back(Output::Event(Event::Message {
                    connection,
                    received_at: time,
                    message,
                    body: framed.body,
                }));
            }
        }
        Ok(())
    }

    fn pending_keepalive_cseq(&self, response: &msg::Response) -> Option<(Url, u32, bool)> {
        let Phase::Playing { url, keepalive, .. } = &self.phase else {
            return None;
        };
        let KeepaliveState::AwaitingResponse {
            cseq, retried_auth, ..
        } = *keepalive
        else {
            return None;
        };
        (response_cseq(response) == Some(cseq)).then(|| (url.clone(), cseq, retried_auth))
    }

    fn handle_keepalive_response(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        url: Url,
        cseq: u32,
        retried_auth: bool,
        response: msg::Response,
    ) -> Result<(), CoreError> {
        if response.status_code == msg::StatusCode::UNAUTHORIZED && !retried_auth {
            // Clear the prior nonce so accept_auth_challenge accepts a fresh stale Digest challenge.
            self.requested_auth = None;
            if let Err(err) = self.accept_auth_challenge(&response) {
                self.fail_playing_connection(connection);
                return Err(err);
            }
            if let Err(err) = self.send_keepalive(connection, url, true) {
                self.fail_playing_connection(connection);
                return Err(err);
            }
            return Ok(());
        }
        let status = u16::from(response.status_code);
        if response.status_code.is_success() || matches!(status, 405 | 501) {
            let next_send = time.monotonic + keepalive_interval(self.session.as_ref());
            if let Phase::Playing { keepalive, .. } = &mut self.phase {
                *keepalive = KeepaliveState::Scheduled { next_send };
            }
            log::debug!(
                "rtsp keepalive ok conn={} cseq={cseq} status={status}",
                connection.get()
            );
            return Ok(());
        }
        self.fail_playing_connection(connection);
        Err(CoreError::UnexpectedResponse(format!(
            "RTSP OPTIONS keepalive returned {status}"
        )))
    }

    fn send_keepalive(
        &mut self,
        connection: TcpConnectionId,
        url: Url,
        retried_auth: bool,
    ) -> Result<(), CoreError> {
        let control = self
            .presentation
            .as_ref()
            .ok_or_else(|| {
                CoreError::InvalidState("keepalive requires a parsed presentation".to_string())
            })?
            .control
            .clone();
        let session_id = self
            .session
            .as_ref()
            .ok_or_else(|| {
                CoreError::InvalidState("keepalive requires an RTSP session id".to_string())
            })?
            .id
            .to_string();
        let cseq = self.take_cseq()?;
        let authorization = self.authorization(&control, &msg::Method::OPTIONS)?;
        let data = options_request(&control, cseq, &session_id, authorization)?;
        let prev_pending_writes = match self.phase {
            Phase::Playing { pending_writes, .. } => pending_writes,
            _ => 0,
        };
        self.phase = Phase::Playing {
            connection,
            url,
            keepalive: KeepaliveState::AwaitingResponse {
                cseq,
                retried_auth,
                response_deadline: None,
                saw_media: false,
            },
            pending_writes: prev_pending_writes + 1,
        };
        log::debug!(
            "rtsp keepalive tx conn={} cseq={cseq} retried_auth={retried_auth}",
            connection.get()
        );
        self.outputs
            .push_back(Output::TcpTransmit { connection, data });
        Ok(())
    }

    const fn note_playing_media(&mut self) {
        if let Phase::Playing {
            keepalive: KeepaliveState::AwaitingResponse { saw_media, .. },
            ..
        } = &mut self.phase
        {
            *saw_media = true;
        }
    }

    fn fail_playing_connection(&mut self, connection: TcpConnectionId) {
        self.pending_udp.clear();
        self.pending_udp_bytes = 0;
        self.phase = Phase::Failed;
        self.outputs.push_back(Output::CloseTcp { connection });
    }

    fn decode_interleaved_rtp(
        &mut self,
        time: Time,
        channel_id: u8,
        body: Bytes,
        cached_pkt_ctx: &mut Option<crate::PacketContext>,
    ) -> Result<(), CoreError> {
        let mapping = self.channels.lookup(channel_id).ok_or_else(|| {
            CoreError::InvalidState("interleaved channel mapping disappeared".to_string())
        })?;
        let connection_context = self.connection_context.ok_or_else(|| {
            CoreError::InvalidState("received media without a TCP connection context".to_string())
        })?;
        let packet_context = match *cached_pkt_ctx {
            Some(ctx) => ctx,
            None => {
                let message_context = crate::RtspMessageContext::at(0, time.monotonic, time.wall)
                    .map_err(|error| CoreError::InvalidTime(error.to_string()))?;
                let ctx = crate::PacketContext::tcp(message_context);
                *cached_pkt_ctx = Some(ctx);
                ctx
            }
        };
        let session_options = super::SessionOptions::default();
        let presentation = self.presentation.as_mut().ok_or_else(|| {
            CoreError::InvalidState("received media without a parsed presentation".to_string())
        })?;
        let tool = presentation.tool.as_ref();
        let stream = presentation
            .streams
            .get_mut(mapping.stream_i)
            .ok_or_else(|| {
                CoreError::InvalidState("channel maps to an unknown stream".to_string())
            })?;
        let (timeline, rtp_handler, stream_context) = match &mut stream.state {
            super::StreamState::Playing {
                timeline,
                rtp_handler,
                ctx,
                ..
            } => (timeline, rtp_handler, ctx),
            _ => {
                return Err(CoreError::InvalidState(
                    "received media for a stream that is not playing".to_string(),
                ));
            }
        };
        match mapping.channel_type {
            ChannelType::Rtp => {
                let packet = rtp_handler
                    .rtp(
                        &session_options,
                        stream_context,
                        tool,
                        &connection_context,
                        &packet_context,
                        timeline,
                        mapping.stream_i,
                        body,
                    )
                    .map_err(|error| CoreError::Framing(error.to_string()))?;
                let Some(super::PacketItem::Rtp(packet)) = packet else {
                    return Ok(());
                };
                let depacketizer = stream.depacketizer.as_mut().map_err(|description| {
                    CoreError::UnexpectedResponse(format!(
                        "stream {} cannot be depacketized: {description}",
                        mapping.stream_i
                    ))
                })?;
                depacketizer.push(packet).map_err(CoreError::Framing)?;
                while let Some(item) = depacketizer.pull() {
                    let item = item.map_err(|error| CoreError::Framing(error.description))?;
                    self.outputs
                        .push_back(Output::Event(Event::CodecItem(item)));
                }
                Ok(())
            }
            ChannelType::Rtcp => {
                let packet = rtp_handler
                    .rtcp(
                        &session_options,
                        stream_context,
                        tool,
                        &connection_context,
                        &packet_context,
                        timeline,
                        mapping.stream_i,
                        body,
                    )
                    .map_err(CoreError::Framing)?;
                if let Some(packet) = packet {
                    match packet {
                        super::PacketItem::Rtcp(packet) => self.outputs.push_back(Output::Event(
                            Event::CodecItem(crate::codec::CodecItem::Rtcp(packet)),
                        )),
                        super::PacketItem::Rtp(_) => unreachable!("RTCP parser returned RTP data"),
                    }
                }
                Ok(())
            }
        }
    }

    /// Copies one UDP datagram into the shared 64 KiB slab to avoid per-packet heap allocations.
    fn copy_udp_datagram(&mut self, data: &[u8]) -> Bytes {
        if data.is_empty() {
            return Bytes::new();
        }
        debug_assert!(
            self.udp_slab.is_empty(),
            "udp_slab must stay drained between datagram copies"
        );
        if self.udp_slab.capacity() < data.len() {
            self.udp_slab
                .reserve(data.len().max(RTSP_FRAMER_SLAB_BYTES));
        }
        self.udp_slab.extend_from_slice(data);
        self.udp_slab.split().freeze()
    }

    fn handle_udp_data(
        &mut self,
        time: Time,
        stream_id: usize,
        kind: UdpPacketKind,
        data: &[u8],
    ) -> Result<(), CoreError> {
        if matches!(&self.phase, Phase::AwaitingPlayResponse { .. }) {
            if self.pending_udp.len() < MAX_PENDING_UDP_DATAGRAMS
                && self.pending_udp_bytes.saturating_add(data.len()) <= MAX_PENDING_UDP_BYTES
            {
                let payload = self.copy_udp_datagram(data);
                self.pending_udp_bytes += payload.len();
                self.pending_udp.push_back(PendingUdpDatagram {
                    time,
                    stream: stream_id,
                    kind,
                    data: payload,
                });
            }
            return Ok(());
        }
        if !matches!(&self.phase, Phase::Playing { .. }) {
            return Ok(());
        }
        let payload = self.copy_udp_datagram(data);
        self.handle_playing_udp_data(time, stream_id, kind, payload)?;
        self.note_playing_media();
        Ok(())
    }

    fn handle_playing_udp_data(
        &mut self,
        _time: Time,
        stream_id: usize,
        kind: UdpPacketKind,
        data: Bytes,
    ) -> Result<(), CoreError> {
        let connection_context = self.connection_context.ok_or_else(|| {
            CoreError::InvalidState("received UDP media without a connection context".to_string())
        })?;
        let packet_context = crate::PacketContext::dummy();
        let session_options = super::SessionOptions::default();
        let presentation = self.presentation.as_mut().ok_or_else(|| {
            CoreError::InvalidState("received UDP media without a presentation".to_string())
        })?;
        let tool = presentation.tool.as_ref();
        let stream = presentation.streams.get_mut(stream_id).ok_or_else(|| {
            CoreError::InvalidState(format!("UDP media references unknown stream {stream_id}"))
        })?;
        let (timeline, rtp_handler, stream_context) = match &mut stream.state {
            super::StreamState::Playing {
                timeline,
                rtp_handler,
                ctx,
                ..
            } => (timeline, rtp_handler, ctx),
            _ => {
                return Err(CoreError::InvalidState(format!(
                    "UDP media references inactive stream {stream_id}"
                )));
            }
        };
        match kind {
            UdpPacketKind::Rtp => {
                let packet = rtp_handler
                    .rtp(
                        &session_options,
                        stream_context,
                        tool,
                        &connection_context,
                        &packet_context,
                        timeline,
                        stream_id,
                        data,
                    )
                    .map_err(|error| CoreError::Framing(error.to_string()))?;
                let Some(super::PacketItem::Rtp(packet)) = packet else {
                    return Ok(());
                };
                let depacketizer = stream.depacketizer.as_mut().map_err(|description| {
                    CoreError::UnexpectedResponse(format!(
                        "stream {stream_id} cannot be depacketized: {description}"
                    ))
                })?;
                depacketizer.push(packet).map_err(CoreError::Framing)?;
                while let Some(item) = depacketizer.pull() {
                    let item = item.map_err(|error| CoreError::Framing(error.description))?;
                    self.outputs
                        .push_back(Output::Event(Event::CodecItem(item)));
                }
            }
            UdpPacketKind::Rtcp => {
                let packets = rtp_handler
                    .rtcp(
                        &session_options,
                        stream_context,
                        tool,
                        &connection_context,
                        &packet_context,
                        timeline,
                        stream_id,
                        data,
                    )
                    .map_err(CoreError::Framing)?;
                if let Some(packet) = packets {
                    match packet {
                        super::PacketItem::Rtcp(packet) => self.outputs.push_back(Output::Event(
                            Event::CodecItem(crate::codec::CodecItem::Rtcp(packet)),
                        )),
                        super::PacketItem::Rtp(_) => unreachable!("RTCP parser returned RTP data"),
                    }
                }
            }
        }
        Ok(())
    }

    fn drain_pending_udp(&mut self) -> Result<(), CoreError> {
        while let Some(datagram) = self.pending_udp.pop_front() {
            self.pending_udp_bytes = self.pending_udp_bytes.saturating_sub(datagram.data.len());
            self.handle_playing_udp_data(
                datagram.time,
                datagram.stream,
                datagram.kind,
                datagram.data,
            )?;
        }
        Ok(())
    }

    fn handle_setup_response(
        &mut self,
        time: Time,
        context: SetupResponseContext,
        framed: FramedMessage,
    ) -> Result<(), CoreError> {
        let SetupResponseContext {
            connection,
            cseq,
            stream,
            transport,
            url,
        } = context;
        let (response, body) = expected_response(framed, cseq, "SETUP")?;
        if !response.status_code.is_success() {
            log::debug!(
                "rtsp setup error status conn={} stream={stream} cseq={cseq} status={}",
                connection.get(),
                response.status_code
            );
            self.phase = Phase::Failed;
            self.outputs.push_back(Output::CloseTcp { connection });
            self.outputs.push_back(Output::Event(Event::SetupResponse {
                connection,
                received_at: time,
                stream,
                response,
                body,
            }));
            return Ok(());
        }

        let setup = match super::parse::parse_setup(&response) {
            Ok(setup) => setup,
            Err(description) => {
                log::debug!(
                    "rtsp setup parse failed conn={} stream={stream} cseq={cseq} error={description}",
                    connection.get()
                );
                self.phase = Phase::Failed;
                self.outputs.push_back(Output::CloseTcp { connection });
                return Err(CoreError::UnexpectedResponse(format!(
                    "unable to parse SETUP response: {description}"
                )));
            }
        };
        log::debug!(
            "rtsp setup ok conn={} stream={stream} cseq={cseq} ssrc={:?} channel_id={:?} server_port={:?} session_id_len={} timeout_secs={}",
            connection.get(),
            setup.ssrc,
            setup.channel_id,
            setup.server_port,
            setup.session.id.len(),
            setup.session.timeout_sec
        );
        if let Some(existing) = &self.session {
            if existing.id != setup.session.id {
                log::debug!(
                    "rtsp setup changed session conn={} stream={stream} old_session_len={} new_session_len={}",
                    connection.get(),
                    existing.id.len(),
                    setup.session.id.len()
                );
                self.phase = Phase::Failed;
                self.outputs.push_back(Output::CloseTcp { connection });
                return Err(CoreError::UnexpectedResponse(format!(
                    "SETUP changed RTSP session id (old_len={} new_len={})",
                    existing.id.len(),
                    setup.session.id.len()
                )));
            }
        } else {
            self.session = Some(setup.session);
        }
        let transport_result = match transport {
            SetupTransport::Tcp { .. } => setup.channel_id.map_or_else(
                || {
                    Err(CoreError::UnexpectedResponse(
                        "SETUP response has no interleaved channel assignment".to_string(),
                    ))
                },
                |channel_id| {
                    self.channels
                        .assign(channel_id, stream)
                        .map_err(|description| {
                            CoreError::UnexpectedResponse(format!(
                                "invalid SETUP interleaved channel assignment: {description}"
                            ))
                        })?;
                    Ok((
                        crate::StreamContext(crate::StreamContextInner::Tcp(
                            crate::TcpStreamContext {
                                rtp_channel_id: channel_id,
                            },
                        )),
                        None,
                    ))
                },
            ),
            SetupTransport::Udp { .. } => setup.server_port.map_or_else(
                || {
                    Err(CoreError::UnexpectedResponse(
                        "UDP SETUP response has no server_port assignment".to_string(),
                    ))
                },
                |server_port| {
                    server_port.checked_add(1).ok_or_else(|| {
                        CoreError::UnexpectedResponse(
                            "UDP SETUP response has invalid server_port assignment".to_string(),
                        )
                    })?;
                    Ok((
                        crate::StreamContext::dummy(),
                        Some((setup.source, server_port)),
                    ))
                },
            ),
        };
        let (stream_context, udp_endpoint) = match transport_result {
            Ok(configured) => configured,
            Err(error) => {
                self.phase = Phase::Failed;
                self.outputs.push_back(Output::CloseTcp { connection });
                return Err(error);
            }
        };
        let presentation = self.presentation.as_mut().ok_or_else(|| {
            CoreError::InvalidState("SETUP completed without a parsed presentation".to_string())
        })?;
        let described_stream = presentation.streams.get_mut(stream).ok_or_else(|| {
            CoreError::InvalidState("SETUP completed for an unknown stream".to_string())
        })?;
        described_stream.state = super::StreamState::Init(super::StreamStateInit {
            ssrc: setup.ssrc,
            initial_seq: None,
            initial_rtptime: None,
            ctx: stream_context,
        });
        self.phase = Phase::Described { connection, url };
        if let Some((source, server_port)) = udp_endpoint {
            self.outputs.push_back(Output::Event(Event::UdpSetup {
                stream,
                source,
                server_port,
            }));
        }
        self.outputs.push_back(Output::Event(Event::SetupResponse {
            connection,
            received_at: time,
            stream,
            response,
            body,
        }));
        Ok(())
    }

    fn start_tcp_setup(&mut self, stream: usize) -> Result<(), CoreError> {
        let channel_id = self.channels.next_unassigned().ok_or_else(|| {
            CoreError::InvalidState("no RTSP interleaved channels remain".to_string())
        })?;
        self.start_setup(stream, SetupTransport::Tcp { channel_id })
    }

    fn start_udp_setup(&mut self, stream: usize, client_port: u16) -> Result<(), CoreError> {
        client_port.checked_add(1).ok_or_else(|| {
            CoreError::InvalidState("UDP client port must allow an adjacent RTCP port".to_string())
        })?;
        self.start_setup(stream, SetupTransport::Udp { client_port })
    }

    fn start_setup(&mut self, stream: usize, transport: SetupTransport) -> Result<(), CoreError> {
        let (connection, url) = match &self.phase {
            Phase::Described { connection, url } => (*connection, url.clone()),
            _ => {
                return Err(CoreError::InvalidState(
                    "SETUP requires a successful DESCRIBE response".to_string(),
                ));
            }
        };
        let presentation = self.presentation.as_ref().ok_or_else(|| {
            CoreError::InvalidState("SETUP requires a parsed presentation".to_string())
        })?;
        let described_stream = presentation.streams.get(stream).ok_or_else(|| {
            CoreError::InvalidState(format!("stream index {stream} is not present in the SDP"))
        })?;
        if !matches!(&described_stream.state, super::StreamState::Uninit) {
            return Err(CoreError::InvalidState(format!(
                "stream index {stream} has already been set up"
            )));
        }
        let stream_url = described_stream
            .control
            .as_ref()
            .unwrap_or(&presentation.control)
            .clone();
        let session_id = self.session.as_ref().map(|session| session.id.to_string());
        let cseq = self.take_cseq()?;
        let authorization = self.authorization(&stream_url, &msg::Method::SETUP)?;
        let data = setup_request(
            &stream_url,
            cseq,
            session_id.as_deref(),
            transport,
            authorization,
        )?;
        self.phase = Phase::AwaitingSetupWrite {
            connection,
            url,
            stream,
            transport,
            cseq,
        };
        self.outputs
            .push_back(Output::TcpTransmit { connection, data });
        Ok(())
    }

    fn start_play(&mut self) -> Result<(), CoreError> {
        let (connection, url) = match &self.phase {
            Phase::Described { connection, url } => (*connection, url.clone()),
            _ => {
                return Err(CoreError::InvalidState(
                    "PLAY requires configured streams after DESCRIBE".to_string(),
                ));
            }
        };
        let presentation = self.presentation.as_ref().ok_or_else(|| {
            CoreError::InvalidState("PLAY requires a parsed presentation".to_string())
        })?;
        if !presentation
            .streams
            .iter()
            .any(|stream| matches!(&stream.state, super::StreamState::Init(_)))
        {
            return Err(CoreError::InvalidState(
                "PLAY requires at least one configured stream".to_string(),
            ));
        }
        let session_id = self
            .session
            .as_ref()
            .ok_or_else(|| {
                CoreError::InvalidState("PLAY requires an RTSP session id from SETUP".to_string())
            })?
            .id
            .to_string();
        let control = presentation.control.clone();
        let cseq = self.take_cseq()?;
        let authorization = self.authorization(&control, &msg::Method::PLAY)?;
        let data = play_request(&control, cseq, &session_id, authorization)?;
        self.phase = Phase::AwaitingPlayWrite {
            connection,
            url,
            cseq,
        };
        self.outputs
            .push_back(Output::TcpTransmit { connection, data });
        Ok(())
    }

    fn handle_play_response(
        &mut self,
        time: Time,
        connection: TcpConnectionId,
        cseq: u32,
        url: Url,
        framed: FramedMessage,
    ) -> Result<(), CoreError> {
        let (response, body) = expected_response(framed, cseq, "PLAY")?;
        if !response.status_code.is_success() {
            log::debug!(
                "rtsp play error status conn={} cseq={cseq} status={}",
                connection.get(),
                response.status_code
            );
            self.pending_udp.clear();
            self.pending_udp_bytes = 0;
            self.phase = Phase::Failed;
            self.outputs.push_back(Output::CloseTcp { connection });
            self.outputs.push_back(Output::Event(Event::PlayResponse {
                connection,
                received_at: time,
                response,
                body,
            }));
            return Ok(());
        }

        let result = (|| -> Result<(), String> {
            let presentation = self
                .presentation
                .as_mut()
                .ok_or_else(|| "PLAY completed without a parsed presentation".to_string())?;
            super::parse::parse_play(&response, presentation)?;
            let policy = super::PlayOptions::default();
            let setup_streams = presentation
                .streams
                .iter()
                .filter(|stream| matches!(&stream.state, super::StreamState::Init(_)))
                .count();
            if setup_streams == 0 {
                return Err("PLAY completed without configured streams".to_string());
            }
            let all_have_time = presentation
                .streams
                .iter()
                .all(|stream| match &stream.state {
                    super::StreamState::Init(init) => init.initial_rtptime.is_some(),
                    super::StreamState::Uninit => true,
                    super::StreamState::Playing { .. } => false,
                });

            for (stream_index, stream) in presentation.streams.iter_mut().enumerate() {
                let init = match std::mem::replace(&mut stream.state, super::StreamState::Uninit) {
                    super::StreamState::Init(init) => init,
                    super::StreamState::Uninit => continue,
                    super::StreamState::Playing { .. } => {
                        return Err(format!("stream index {stream_index} was already playing"));
                    }
                };
                let initial_rtptime = match policy.initial_timestamp {
                    super::InitialTimestampPolicy::Require
                    | super::InitialTimestampPolicy::Default
                        if setup_streams > 1 && init.initial_rtptime.is_none() =>
                    {
                        return Err(format!(
                            "PLAY response omitted rtptime for configured stream {stream_index}"
                        ));
                    }
                    super::InitialTimestampPolicy::Require
                    | super::InitialTimestampPolicy::Default
                        if setup_streams > 1 =>
                    {
                        init.initial_rtptime
                    }
                    super::InitialTimestampPolicy::Permissive
                        if setup_streams > 1 && all_have_time =>
                    {
                        init.initial_rtptime
                    }
                    _ => None,
                };
                let initial_seq = match (init.initial_seq, policy.initial_seq) {
                    (Some(_), super::InitialSequenceNumberPolicy::Ignore) => None,
                    (
                        Some(0 | 1),
                        super::InitialSequenceNumberPolicy::Default
                        | super::InitialSequenceNumberPolicy::IgnoreSuspiciousValues,
                    ) => None,
                    (Some(sequence), _) => Some(sequence),
                    (None, _) => None,
                };
                let timeline = super::Timeline::new(
                    initial_rtptime,
                    stream.clock_rate_hz,
                    policy.enforce_timestamps_with_max_jump_secs,
                )?;
                let unknown_rtcp_ssrc = match self.options.unknown_rtcp_ssrc {
                    super::UnknownRtcpSsrcPolicy::Default => policy.unknown_rtcp_ssrc,
                    explicit => explicit,
                };
                stream.state = super::StreamState::Playing {
                    timeline,
                    rtp_handler: super::rtp::InorderParser::new(
                        init.ssrc,
                        initial_seq,
                        stream.rtp_payload_type,
                        unknown_rtcp_ssrc,
                    ),
                    ctx: init.ctx,
                };
            }
            Ok(())
        })();
        if let Err(description) = result {
            log::debug!(
                "rtsp play init failed conn={} cseq={cseq} error={description}",
                connection.get()
            );
            self.pending_udp.clear();
            self.pending_udp_bytes = 0;
            self.phase = Phase::Failed;
            self.outputs.push_back(Output::CloseTcp { connection });
            return Err(CoreError::UnexpectedResponse(format!(
                "unable to initialize PLAY response: {description}"
            )));
        }

        log::debug!(
            "rtsp play ok conn={} cseq={cseq} url={}",
            connection.get(),
            SafeUrl(&url)
        );
        let next_send = time.monotonic + keepalive_interval(self.session.as_ref());
        self.phase = Phase::Playing {
            connection,
            url,
            keepalive: KeepaliveState::Scheduled { next_send },
            pending_writes: 0,
        };
        self.outputs.push_back(Output::Event(Event::PlayResponse {
            connection,
            received_at: time,
            response,
            body,
        }));
        self.drain_pending_udp()
    }

    fn take_cseq(&mut self) -> Result<u32, CoreError> {
        let cseq = self.next_cseq;
        self.next_cseq = self
            .next_cseq
            .checked_add(1)
            .ok_or_else(|| CoreError::InvalidState("RTSP CSeq counter overflowed".to_string()))?;
        Ok(cseq)
    }

    fn accept_auth_challenge(&mut self, response: &msg::Response) -> Result<(), CoreError> {
        if self.requested_auth.is_some() {
            return Err(CoreError::UnexpectedResponse(
                "received Unauthorized after sending Digest authentication".to_string(),
            ));
        }
        if self.options.credentials.is_none() {
            return Err(CoreError::UnexpectedResponse(
                "RTSP server requested authentication without configured credentials".to_string(),
            ));
        }
        let challenge = response.headers.get("WWW-Authenticate").ok_or_else(|| {
            CoreError::UnexpectedResponse(
                "Unauthorized RTSP response has no WWW-Authenticate header".to_string(),
            )
        })?;
        let challenge: &str = challenge;
        self.requested_auth = Some(challenge.parse::<super::auth::PasswordClient>().map_err(
            |_| {
                CoreError::UnexpectedResponse(
                    "unable to parse RTSP authentication challenge".to_string(),
                )
            },
        )?);
        if log::log_enabled!(log::Level::Debug) {
            let sanitized_challenge = sanitize_www_authenticate(challenge);
            log::debug!("rtsp auth challenge accepted challenge=[{sanitized_challenge}]");
        }
        Ok(())
    }

    fn authorization(
        &mut self,
        request_uri: &Url,
        method: &msg::Method,
    ) -> Result<Option<msg::HeaderValue>, CoreError> {
        let Some(auth) = self.requested_auth.as_mut() else {
            return Ok(None);
        };
        let credentials = self.options.credentials.as_ref().ok_or_else(|| {
            CoreError::InvalidState(
                "Digest authentication has no configured credentials".to_string(),
            )
        })?;
        let value = auth
            .respond(&super::auth::PasswordParams {
                username: &credentials.username,
                password: &credentials.password,
                uri: request_uri.as_str(),
                method: method.as_ref(),
                body: Some(&[]),
            })
            .map_err(|_| {
                CoreError::Encoding("unable to compute RTSP authorization header".to_string())
            })?;
        msg::HeaderValue::try_from(value).map(Some).map_err(|_| {
            CoreError::Encoding("RTSP authorization header contains invalid bytes".to_string())
        })
    }

    fn handle_tcp_closed(&mut self, connection: TcpConnectionId) -> Result<(), CoreError> {
        let expected_connection = phase_connection(&self.phase).ok_or_else(|| {
            CoreError::InvalidState("received TCP close without an active connection".to_string())
        })?;
        if connection != expected_connection {
            return Err(unexpected_connection(expected_connection, connection));
        }

        self.pending_udp.clear();
        self.pending_udp_bytes = 0;
        log::debug!("rtsp tcp closed conn={}", connection.get());
        self.phase = Phase::Closed;
        self.outputs
            .push_back(Output::Event(Event::TcpClosed { connection }));
        Ok(())
    }

    fn handle_timeout(&mut self, time: Time) -> Result<(), CoreError> {
        match &self.phase {
            Phase::Playing {
                connection,
                url,
                keepalive: KeepaliveState::Scheduled { next_send },
                ..
            } => {
                if time.monotonic < *next_send {
                    return Ok(());
                }
                let connection = *connection;
                let url = url.clone();
                if let Err(err) = self.send_keepalive(connection, url, false) {
                    self.fail_playing_connection(connection);
                    return Err(err);
                }
                Ok(())
            }
            Phase::Playing {
                connection,
                keepalive:
                    KeepaliveState::AwaitingResponse {
                        cseq,
                        response_deadline: Some(deadline),
                        saw_media,
                        ..
                    },
                ..
            } => {
                self.handle_keepalive_timeout(
                    time.monotonic,
                    *connection,
                    *cseq,
                    *deadline,
                    *saw_media,
                );
                Ok(())
            }
            Phase::AwaitingDescribeResponse {
                connection,
                cseq,
                deadline,
                ..
            }
            | Phase::AwaitingSetupResponse {
                connection,
                cseq,
                deadline,
                ..
            }
            | Phase::AwaitingPlayResponse {
                connection,
                cseq,
                deadline,
                ..
            } => {
                if time.monotonic < *deadline {
                    return Ok(());
                }
                let connection = *connection;
                let cseq = *cseq;
                self.pending_udp.clear();
                self.pending_udp_bytes = 0;
                log::debug!("rtsp request timeout conn={} cseq={cseq}", connection.get());
                self.phase = Phase::Failed;
                self.outputs
                    .push_back(Output::Event(Event::RequestTimedOut { connection, cseq }));
                self.outputs.push_back(Output::CloseTcp { connection });
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn handle_keepalive_timeout(
        &mut self,
        now: Instant,
        connection: TcpConnectionId,
        cseq: u32,
        deadline: Instant,
        saw_media: bool,
    ) {
        if now < deadline {
            return;
        }
        if saw_media {
            log::debug!(
                "rtsp keepalive timeout ignored while media active conn={} cseq={cseq}",
                connection.get()
            );
            let next_send = now + keepalive_interval(self.session.as_ref());
            if let Phase::Playing { keepalive, .. } = &mut self.phase {
                // ponytail: dead sessions still fail on the next keepalive timeout or media idle watchdog once traffic stops.
                *keepalive = KeepaliveState::Scheduled { next_send };
            }
            return;
        }
        self.pending_udp.clear();
        self.pending_udp_bytes = 0;
        log::debug!("rtsp request timeout conn={} cseq={cseq}", connection.get());
        self.phase = Phase::Failed;
        self.outputs
            .push_back(Output::Event(Event::RequestTimedOut { connection, cseq }));
        self.outputs.push_back(Output::CloseTcp { connection });
    }

    const fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::AwaitingDescribeResponse { deadline, .. }
            | Phase::AwaitingSetupResponse { deadline, .. }
            | Phase::AwaitingPlayResponse { deadline, .. }
            | Phase::Playing {
                keepalive:
                    KeepaliveState::Scheduled {
                        next_send: deadline,
                    },
                ..
            }
            | Phase::Playing {
                keepalive:
                    KeepaliveState::AwaitingResponse {
                        response_deadline: Some(deadline),
                        ..
                    },
                ..
            } => Some(deadline),
            _ => None,
        }
    }
}

fn make_rtsp_framer(max_message_size: Option<usize>) -> RtspFramer {
    max_message_size.map_or_else(RtspFramer::default, RtspFramer::with_max_message_size)
}

fn connect_target(url: &Url) -> Result<TcpConnectTarget, CoreError> {
    if url.scheme() != "rtsp" {
        return Err(CoreError::InvalidUrl(format!(
            "expected rtsp scheme, got {}",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CoreError::InvalidUrl(
            "credentials must be supplied outside the URL".to_string(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| CoreError::InvalidUrl("missing host".to_string()))?;
    Ok(TcpConnectTarget {
        host: host.into(),
        port: url.port().unwrap_or(554),
    })
}

fn describe_request(
    url: &Url,
    cseq: u32,
    authorization: Option<msg::HeaderValue>,
) -> Result<Bytes, CoreError> {
    let mut headers = request_headers(cseq, authorization)?;
    headers.insert(
        msg::HeaderName::ACCEPT,
        msg::HeaderValue::try_from("application/sdp")
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    encode_request(msg::Method::DESCRIBE, url, cseq, headers)
}

fn setup_request(
    url: &Url,
    cseq: u32,
    session_id: Option<&str>,
    transport: SetupTransport,
    authorization: Option<msg::HeaderValue>,
) -> Result<Bytes, CoreError> {
    let mut headers = request_headers(cseq, authorization)?;
    let transport = match transport {
        SetupTransport::Tcp { channel_id } => format!(
            "RTP/AVP/TCP;unicast;interleaved={channel_id}-{}",
            channel_id + 1
        ),
        SetupTransport::Udp { client_port } => format!(
            "RTP/AVP/UDP;unicast;client_port={client_port}-{}",
            client_port + 1
        ),
    };
    headers.insert(
        msg::HeaderName::TRANSPORT,
        msg::HeaderValue::try_from(transport)
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    if let Some(session_id) = session_id {
        headers.insert(
            msg::HeaderName::SESSION,
            msg::HeaderValue::try_from(session_id.to_string())
                .map_err(|error| CoreError::Encoding(error.to_string()))?,
        );
    }
    encode_request(msg::Method::SETUP, url, cseq, headers)
}

fn play_request(
    url: &Url,
    cseq: u32,
    session_id: &str,
    authorization: Option<msg::HeaderValue>,
) -> Result<Bytes, CoreError> {
    let mut headers = request_headers(cseq, authorization)?;
    headers.insert(
        msg::HeaderName::RANGE,
        msg::HeaderValue::try_from("npt=0.000-")
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    headers.insert(
        msg::HeaderName::SESSION,
        msg::HeaderValue::try_from(session_id.to_string())
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    encode_request(msg::Method::PLAY, url, cseq, headers)
}

fn keepalive_interval(session: Option<&super::parse::SessionHeader>) -> Duration {
    let timeout_secs = session.map_or(DEFAULT_SESSION_TIMEOUT_SECS, |s| s.timeout_sec);
    if timeout_secs <= 1 {
        Duration::from_millis(500)
    } else {
        Duration::from_secs(u64::from(timeout_secs) / 2).max(Duration::from_secs(1))
    }
}

fn options_request(
    url: &Url,
    cseq: u32,
    session_id: &str,
    authorization: Option<msg::HeaderValue>,
) -> Result<Bytes, CoreError> {
    let mut headers = request_headers(cseq, authorization)?;
    headers.insert(
        msg::HeaderName::SESSION,
        msg::HeaderValue::try_from(session_id.to_string())
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    encode_request(msg::Method::OPTIONS, url, cseq, headers)
}

fn encode_request(
    method: msg::Method,
    url: &Url,
    cseq: u32,
    headers: msg::Headers,
) -> Result<Bytes, CoreError> {
    if log::log_enabled!(log::Level::Trace) {
        let method_name: &str = method.as_ref();
        log::trace!(
            "rtsp tx method={method_name} url={} cseq={cseq} headers=[{}]",
            SafeUrl(url),
            format_rtsp_headers_sanitized(&headers)
        );
    }
    let request = msg::OwnedMessage::Request {
        head: msg::Request {
            method,
            request_uri: Some(url.clone()),
            headers,
        },
        body: Bytes::new(),
    };
    let mut wire = Cursor::new(Vec::with_capacity(256));
    request
        .write(&mut wire)
        .map_err(|error| CoreError::Encoding(error.to_string()))?;
    Ok(Bytes::from(wire.into_inner()))
}

fn request_headers(
    cseq: u32,
    authorization: Option<msg::HeaderValue>,
) -> Result<msg::Headers, CoreError> {
    let mut headers = msg::Headers::default();
    headers.insert(
        msg::HeaderName::CSEQ,
        msg::HeaderValue::try_from(cseq.to_string())
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    headers.insert(
        msg::HeaderName::USER_AGENT,
        msg::HeaderValue::try_from(DEFAULT_USER_AGENT)
            .map_err(|error| CoreError::Encoding(error.to_string()))?,
    );
    if let Some(authorization) = authorization {
        headers.insert(msg::HeaderName::AUTHORIZATION, authorization);
    }
    Ok(headers)
}

const fn phase_connection(phase: &Phase) -> Option<TcpConnectionId> {
    match phase {
        Phase::Connecting { connection, .. }
        | Phase::AwaitingDescribeWrite { connection, .. }
        | Phase::AwaitingDescribeResponse { connection, .. }
        | Phase::AwaitingSetupWrite { connection, .. }
        | Phase::AwaitingSetupResponse { connection, .. }
        | Phase::AwaitingPlayWrite { connection, .. }
        | Phase::AwaitingPlayResponse { connection, .. }
        | Phase::Described { connection, .. }
        | Phase::Playing { connection, .. } => Some(*connection),
        Phase::Idle | Phase::Closed | Phase::Failed => None,
    }
}

fn unexpected_connection(expected: TcpConnectionId, actual: TcpConnectionId) -> CoreError {
    CoreError::InvalidState(format!(
        "received connection {} while awaiting connection {}",
        actual.get(),
        expected.get()
    ))
}

fn response_cseq(response: &msg::Response) -> Option<u32> {
    response
        .headers
        .get("CSeq")
        .and_then(|cseq| u32::from_str_radix(cseq, 10).ok())
}

fn expected_response(
    framed: FramedMessage,
    expected_cseq: u32,
    operation: &str,
) -> Result<(msg::Response, Bytes), CoreError> {
    let msg::Message::Response(response) = framed.message else {
        return Err(CoreError::UnexpectedResponse(format!(
            "expected {operation} response"
        )));
    };
    let cseq = response_cseq(&response).ok_or_else(|| {
        CoreError::UnexpectedResponse(format!("{operation} response has no valid CSeq"))
    })?;
    if cseq != expected_cseq {
        return Err(CoreError::UnexpectedResponse(format!(
            "expected {operation} response CSeq {expected_cseq}, got {cseq}"
        )));
    }
    if log::log_enabled!(log::Level::Trace) {
        log_rtsp_response_trace(operation, cseq, &response, &framed.body);
    }
    Ok((response, framed.body))
}

fn fallback_challenge_scheme(trimmed: &str) -> String {
    let scheme = trimmed
        .split_once(char::is_whitespace)
        .map_or(trimmed, |(scheme, _)| scheme);
    if !scheme.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        scheme.to_string()
    } else {
        "<malformed>".to_string()
    }
}

fn format_challenge_param(key_lower: &str, value: &super::auth::ParamValue<'_>) -> String {
    let escaped = value.as_escaped();
    let is_plain_token = !escaped.is_empty()
        && escaped
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if matches!(key_lower, "algorithm" | "stale") && is_plain_token {
        format!("{key_lower}={escaped}")
    } else {
        format!("{key_lower}=\"{escaped}\"")
    }
}

fn sanitize_www_authenticate(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(challenges) = super::auth::parse_challenges(trimmed) else {
        return fallback_challenge_scheme(trimmed);
    };
    let mut rendered = Vec::new();
    for challenge in challenges {
        let mut kept = Vec::new();
        for (key, param_val) in &challenge.params {
            let key_lower = key.to_ascii_lowercase();
            if matches!(key_lower.as_str(), "realm" | "qop" | "algorithm" | "stale") {
                kept.push(format_challenge_param(&key_lower, param_val));
            }
        }
        if kept.is_empty() {
            rendered.push(challenge.scheme.to_string());
        } else {
            rendered.push(format!("{} {}", challenge.scheme, kept.join(", ")));
        }
    }
    if rendered.is_empty() {
        fallback_challenge_scheme(trimmed)
    } else {
        rendered.join(", ")
    }
}

fn format_rtsp_headers_sanitized(headers: &msg::Headers) -> String {
    let mut parts = Vec::new();
    for (name, value) in headers.iter() {
        let key: &str = name;
        if key.eq_ignore_ascii_case("authorization")
            || key.eq_ignore_ascii_case("proxy-authorization")
            || key.eq_ignore_ascii_case("authentication-info")
            || key.eq_ignore_ascii_case("proxy-authentication-info")
            || key.eq_ignore_ascii_case("set-cookie")
            || key.eq_ignore_ascii_case("cookie")
            || key.eq_ignore_ascii_case("session")
        {
            parts.push(format!("{key}: [REDACTED]"));
        } else if key.eq_ignore_ascii_case("www-authenticate")
            || key.eq_ignore_ascii_case("proxy-authenticate")
        {
            parts.push(format!("{key}: {}", sanitize_www_authenticate(value)));
        } else if key.eq_ignore_ascii_case("location")
            || key.eq_ignore_ascii_case("content-base")
            || key.eq_ignore_ascii_case("content-location")
        {
            parts.push(format!("{key}: {}", sanitize_url_str(value)));
        } else if key.eq_ignore_ascii_case("rtp-info") {
            parts.push(format!("{key}: {}", sanitize_rtp_info(value)));
        } else {
            parts.push(format!("{key}: {value}"));
        }
    }
    parts.join("; ")
}

fn log_rtsp_response_trace(operation: &str, cseq: u32, response: &msg::Response, body: &Bytes) {
    let headers = format_rtsp_headers_sanitized(&response.headers);
    if operation == "DESCRIBE" && response.status_code.is_success() && !body.is_empty() {
        let sdp = sanitize_sdp(&String::from_utf8_lossy(body));
        log::trace!(
            "rtsp rx op={operation} cseq={cseq} status={} headers=[{headers}] sdp={sdp:?}",
            response.status_code
        );
    } else {
        log::trace!(
            "rtsp rx op={operation} cseq={cseq} status={} body_len={} headers=[{headers}]",
            response.status_code,
            body.len()
        );
    }
}

fn log_presentation_summary(
    connection: TcpConnectionId,
    url: &Url,
    presentation: &super::Presentation,
) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let tracks: Vec<String> = presentation
        .streams
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            format!(
                "#{idx}:media={}/enc={}/pt={}/hz={}",
                s.media, s.encoding_name, s.rtp_payload_type, s.clock_rate_hz
            )
        })
        .collect();
    log::debug!(
        "rtsp describe ok conn={} url={} streams=[{}]",
        connection.get(),
        SafeUrl(url),
        tracks.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::ScriptedDriver;
    use std::time::UNIX_EPOCH;

    const DESCRIBE_RESPONSE: &[u8] = include_bytes!("testdata/hikvision_describe.txt");
    const SETUP_RESPONSE: &[u8] = include_bytes!("testdata/hikvision_setup.txt");
    const PLAY_RESPONSE: &[u8] = include_bytes!("testdata/hikvision_play.txt");
    const UNAUTHORIZED_RESPONSE: &[u8] = include_bytes!("testdata/longse_unauthorized.txt");

    fn time(base: Instant, offset: Duration) -> Time {
        Time {
            monotonic: base + offset,
            wall: UNIX_EPOCH + offset,
        }
    }

    fn describe_client() -> (RtspClient, TcpConnectionId, Instant) {
        describe_client_with_options(ClientOptions::default())
    }

    fn describe_client_with_options(
        options: ClientOptions,
    ) -> (RtspClient, TcpConnectionId, Instant) {
        let start = Instant::now();
        let now = time(start, Duration::ZERO);
        let mut client = RtspClient::new(options);
        client
            .handle_input(Input::Command {
                time: now,
                command: Command::Describe {
                    url: Url::parse("rtsp://camera.example/live").unwrap(),
                },
            })
            .unwrap();
        let connection = match client.poll_output() {
            Output::OpenTcp { connection, target } => {
                assert_eq!(target.host.as_ref(), "camera.example");
                assert_eq!(target.port, 554);
                connection
            }
            output => panic!("expected TCP open work, got {output:?}"),
        };
        (client, connection, start)
    }

    fn described_client() -> (RtspClient, TcpConnectionId, Instant) {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: DESCRIBE_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();
        (client, connection, start)
    }

    fn setup_client() -> (RtspClient, TcpConnectionId, Instant) {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: SETUP_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();
        (client, connection, start)
    }

    fn playing_client() -> (RtspClient, TcpConnectionId, Instant) {
        let (mut client, connection, start) = setup_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(9)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();
        (client, connection, start)
    }

    #[test]
    fn describe_emits_connect_then_describe_request() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();

        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::TcpConnected {
                connection: actual
            }) if actual == connection
        ));
        let wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected DESCRIBE transmit, got {output:?}"),
        };
        let wire = std::str::from_utf8(&wire).unwrap();
        assert!(wire.starts_with("DESCRIBE rtsp://camera.example/live RTSP/1.0\r\n"));
        assert!(wire.contains("Accept: application/sdp\r\n"));
        assert!(wire.contains("CSeq: 1\r\n"));

        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + Duration::from_millis(2) + DEFAULT_RESPONSE_TIMEOUT
        ));
    }

    #[test]
    fn describe_response_accepts_every_tcp_chunk_boundary() {
        for split_at in 0..=DESCRIBE_RESPONSE.len() {
            let (mut client, connection, start) = describe_client();
            client
                .handle_input(Input::TcpConnected {
                    time: time(start, Duration::from_millis(1)),
                    connection,
                })
                .unwrap();
            let _ = client.poll_output();
            let _ = client.poll_output();
            client
                .handle_input(Input::TcpWriteCompleted {
                    time: time(start, Duration::from_millis(2)),
                    connection,
                })
                .unwrap();
            let _ = client.poll_output();

            client
                .handle_input(Input::TcpData {
                    time: time(start, Duration::from_millis(3)),
                    connection,
                    data: &DESCRIBE_RESPONSE[..split_at],
                })
                .unwrap();
            client
                .handle_input(Input::TcpData {
                    time: time(start, Duration::from_millis(4)),
                    connection,
                    data: &DESCRIBE_RESPONSE[split_at..],
                })
                .unwrap();

            match client.poll_output() {
                Output::Event(Event::DescribeResponse {
                    connection: actual,
                    response,
                    body,
                    ..
                }) => {
                    assert_eq!(actual, connection);
                    assert_eq!(response.status_code, msg::StatusCode::OK);
                    assert!(body.starts_with(b"v=0\r\n"));
                }
                output => panic!("split {split_at}: expected DESCRIBE response, got {output:?}"),
            }
            assert_eq!(client.state(), ClientState::Described);
            let streams = client.streams().expect("successful DESCRIBE has streams");
            assert_eq!(streams.len(), 2);
            assert_eq!(streams[0].media(), "video");
            assert_eq!(streams[0].encoding_name(), "h264");
        }
    }

    #[test]
    fn rejects_data_before_describe_write_completion() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();

        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(2)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n",
            })
            .unwrap_err();
        assert!(error.to_string().contains("write completed"));
    }

    #[test]
    fn digest_challenge_retries_describe_with_a_fresh_cseq() {
        let options = ClientOptions {
            credentials: Some(crate::client::Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            }),
            ..ClientOptions::default()
        };
        let (mut client, connection, start) = describe_client_with_options(options);
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let initial_wire = match client.poll_output() {
            Output::TcpTransmit { data, .. } => data,
            output => panic!("expected initial DESCRIBE transmit, got {output:?}"),
        };
        assert!(
            !std::str::from_utf8(&initial_wire)
                .unwrap()
                .contains("Authorization:")
        );
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: UNAUTHORIZED_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::DescribeResponse { response, .. }) if response.status_code == msg::StatusCode::UNAUTHORIZED
        ));
        let retry_wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected authenticated DESCRIBE retry, got {output:?}"),
        };
        let retry_wire = std::str::from_utf8(&retry_wire).unwrap();
        assert!(retry_wire.contains("CSeq: 2\r\n"));
        assert!(retry_wire.contains("Authorization: Digest "));
        assert_eq!(client.state(), ClientState::AwaitingDescribeWrite);
    }

    #[test]
    fn digest_challenge_without_credentials_closes_the_connection() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: UNAUTHORIZED_RESPONSE,
            })
            .unwrap_err();
        assert!(error.to_string().contains("without configured credentials"));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::DescribeResponse { response, .. }) if response.status_code == msg::StatusCode::UNAUTHORIZED
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn describe_timeout_emits_close_work() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let deadline = match client.poll_output() {
            Output::Timeout(Some(deadline)) => deadline,
            output => panic!("expected deadline, got {output:?}"),
        };
        assert_eq!(
            deadline,
            start + Duration::from_millis(2) + DEFAULT_RESPONSE_TIMEOUT
        );

        client
            .handle_input(Input::Timeout {
                time: Time {
                    monotonic: deadline,
                    wall: UNIX_EPOCH + Duration::from_secs(10),
                },
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::RequestTimedOut {
                connection: actual,
                cseq: 1
            }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn framer_preserves_multiple_messages_from_one_input() {
        let mut framer = RtspFramer::default();
        let messages = framer
            .push(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\nRTSP/1.0 200 OK\r\nCSeq: 2\r\n\r\n")
            .unwrap();
        assert_eq!(messages.len(), 2);
        for (expected_cseq, message) in [1, 2].into_iter().zip(messages) {
            let msg::Message::Response(response) = message.message else {
                panic!("expected response");
            };
            assert_eq!(response_cseq(&response), Some(expected_cseq));
            assert!(message.body.is_empty());
        }
    }

    #[test]
    fn client_message_size_limit_rejects_complete_and_incomplete_messages() {
        let mut framer = RtspFramer::with_max_message_size(64);
        let error = framer
            .push(b"RTSP/1.0 200 OK\r\nContent-Length: 1000\r\n\r\n")
            .unwrap_err();
        assert!(matches!(error, CoreError::Framing(_)));

        let mut client = RtspClient::with_max_message_size(ClientOptions::default(), 64);
        let error = client
            .framer
            .push(b"RTSP/1.0 200 OK\r\nX: a header value that exceeds the configured limit")
            .unwrap_err();
        assert!(matches!(error, CoreError::Framing(_)));
        assert!(client.framer.buffer.is_empty());
    }

    #[test]
    fn framer_limits_large_input_without_rejecting_concatenated_messages() {
        let mut oversized_header = b"RTSP/1.0 200 OK\r\nX: ".to_vec();
        oversized_header.extend(std::iter::repeat_n(b'a', 1024));
        oversized_header.extend_from_slice(b"\r\n\r\n");
        let mut framer = RtspFramer::with_max_message_size(64);
        assert!(matches!(
            framer.push(&oversized_header),
            Err(CoreError::Framing(_))
        ));
        assert!(framer.buffer.is_empty());

        let message = b"RTSP/1.0 200 OK\r\n\r\n";
        let messages = [message.as_slice(); 4].concat();
        let mut framer = RtspFramer::with_max_message_size(message.len());
        assert_eq!(framer.push(&messages).unwrap().len(), 4);
    }

    #[test]
    fn framer_accepts_interleaved_data_at_every_chunk_boundary() {
        const DATA: &[u8] = b"$\x05\x00\x03abc";

        for split_at in 0..=DATA.len() {
            let mut framer = RtspFramer::with_max_message_size(1);
            let mut messages = framer.push(&DATA[..split_at]).unwrap();
            messages.extend(framer.push(&DATA[split_at..]).unwrap());
            assert_eq!(messages.len(), 1);
            let msg::Message::Data(header) = messages.into_iter().next().unwrap().message else {
                panic!("split {split_at}: expected interleaved data");
            };
            assert_eq!(header.channel_id, 5);
            assert_eq!(header.body_len, 3);
        }
    }

    #[test]
    fn scripted_driver_drains_work_before_reporting_a_deadline() {
        let mut driver = ScriptedDriver::new(RtspClient::default());
        let command_time = driver.time(Duration::ZERO);
        let outputs = driver
            .handle(Input::Command {
                time: command_time,
                command: Command::Describe {
                    url: Url::parse("rtsp://camera.example/live").unwrap(),
                },
            })
            .unwrap();

        assert!(matches!(outputs.first(), Some(Output::OpenTcp { .. })));
        assert!(matches!(outputs.last(), Some(Output::Timeout(None))));
        assert_eq!(driver.client().state(), ClientState::Connecting);
    }

    #[test]
    fn connection_failure_returns_to_a_retryable_failed_state() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnectFailed {
                time: time(start, Duration::from_millis(1)),
                connection,
                error: "connection refused".into(),
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::TcpConnectFailed {
                connection: actual,
                error,
            }) if actual == connection && error.as_ref() == "connection refused"
        ));
        assert_eq!(client.state(), ClientState::Failed);

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(2)),
                command: Command::Describe {
                    url: Url::parse("rtsp://camera.example/retry").unwrap(),
                },
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::OpenTcp {
                connection: retry_connection,
                ..
            } if retry_connection.get() == connection.get() + 1
        ));
    }

    #[test]
    fn non_successful_describe_response_emits_close_work() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: b"RTSP/1.0 404 Not Found\r\nCSeq: 1\r\n\r\n",
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::DescribeResponse { response, .. }) if response.status_code.as_u16() == 404
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn rejects_describe_response_with_the_wrong_cseq() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\n\r\n",
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("expected DESCRIBE response CSeq 1, got 2")
        );
    }

    #[test]
    fn described_url_is_retained_after_success() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: DESCRIBE_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();

        assert_eq!(
            client.described_url().map(Url::as_str),
            Some("rtsp://camera.example/live")
        );
    }

    #[test]
    fn rejects_non_rtsp_or_credential_urls() {
        for url in [
            "https://camera.example/live",
            "rtsp://admin:secret@camera.example/live",
            "rtsp:///live",
        ] {
            let mut client = RtspClient::default();
            let error = client
                .handle_input(Input::Command {
                    time: time(Instant::now(), Duration::ZERO),
                    command: Command::Describe {
                        url: Url::parse(url).unwrap(),
                    },
                })
                .unwrap_err();
            assert!(matches!(error, CoreError::InvalidUrl(_)));
        }
    }

    #[test]
    fn timeout_before_deadline_does_not_mutate_the_client() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let deadline = match client.poll_output() {
            Output::Timeout(Some(deadline)) => deadline,
            output => panic!("expected deadline, got {output:?}"),
        };

        client
            .handle_input(Input::Timeout {
                time: Time {
                    monotonic: deadline - Duration::from_nanos(1),
                    wall: UNIX_EPOCH + Duration::from_secs(1),
                },
            })
            .unwrap();
        assert!(
            matches!(client.poll_output(), Output::Timeout(Some(actual)) if actual == deadline)
        );
        assert_eq!(client.state(), ClientState::AwaitingDescribeResponse);
    }

    #[test]
    fn tcp_close_is_evented_and_allows_a_new_describe() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpClosed {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::TcpClosed { connection: actual }) if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Closed);

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(2)),
                command: Command::Describe {
                    url: Url::parse("rtsp://camera.example/second").unwrap(),
                },
            })
            .unwrap();
        assert!(matches!(client.poll_output(), Output::OpenTcp { .. }));
    }

    #[test]
    fn rejects_transport_events_for_the_wrong_connection() {
        let (mut client, connection, start) = describe_client();
        let error = client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection: TcpConnectionId(connection.get() + 1),
            })
            .unwrap_err();
        assert!(error.to_string().contains("awaiting connection"));
        assert_eq!(client.state(), ClientState::Connecting);
    }

    #[test]
    fn forwards_interleaved_messages_after_describe() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: DESCRIBE_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();

        let received_at = time(start, Duration::from_millis(4));
        client
            .handle_input(Input::TcpData {
                time: received_at,
                connection,
                data: b"$\x06\x00\x03xyz",
            })
            .unwrap();
        match client.poll_output() {
            Output::Event(Event::Message {
                connection: actual,
                received_at: actual_time,
                message: msg::Message::Data(header),
                body,
            }) => {
                assert_eq!(actual, connection);
                assert_eq!(actual_time, received_at);
                assert_eq!(header.channel_id, 6);
                assert_eq!(&body[..], b"xyz");
            }
            output => panic!("expected forwarded interleaved message, got {output:?}"),
        }
    }

    #[test]
    fn setup_emits_tcp_request_and_records_the_stream_transport() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected SETUP transmit, got {output:?}"),
        };
        let wire = std::str::from_utf8(&wire).unwrap();
        assert!(wire.starts_with("SETUP rtsp://192.168.5.106:554/Streaming/Channels/101/trackID=1?transportmode=unicast&profile=Profile_1 RTSP/1.0\r\n"));
        assert!(wire.contains("CSeq: 2\r\n"));
        assert!(wire.contains("Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n"));

        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + Duration::from_millis(5) + DEFAULT_RESPONSE_TIMEOUT
        ));
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: SETUP_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::SetupResponse {
                connection: actual,
                stream: 0,
                response,
                ..
            }) if actual == connection && response.status_code == msg::StatusCode::OK
        ));
        assert_eq!(client.state(), ClientState::Described);
        assert!(client.streams().unwrap()[0].ctx().is_some());
    }

    #[test]
    fn setup_udp_requests_client_ports_and_reports_server_endpoint() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::SetupUdp {
                    stream: 0,
                    client_port: 50_000,
                },
            })
            .unwrap();
        let wire = match client.poll_output() {
            Output::TcpTransmit { data, .. } => data,
            output => panic!("expected UDP SETUP transmit, got {output:?}"),
        };
        assert!(
            std::str::from_utf8(&wire)
                .unwrap()
                .contains("Transport: RTP/AVP/UDP;unicast;client_port=50000-50001\r\n")
        );

        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: 1234;timeout=60\r\nTransport: RTP/AVP/UDP;unicast;source=192.168.5.106;server_port=60000-60001;ssrc=30A98EE7\r\n\r\n",
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::UdpSetup {
                stream: 0,
                source: Some(source),
                server_port: 60_000,
            }) if source == "192.168.5.106".parse::<IpAddr>().unwrap()
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::SetupResponse { stream: 0, .. })
        ));
        assert_eq!(client.state(), ClientState::Described);
    }

    #[test]
    fn setup_rejects_unknown_or_already_configured_streams() {
        let (mut client, connection, start) = described_client();
        let error = client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 2 },
            })
            .unwrap_err();
        assert!(error.to_string().contains("stream index 2"));

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(5)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(6)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(7)),
                connection,
                data: SETUP_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();

        let error = client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(8)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap_err();
        assert!(error.to_string().contains("already been set up"));
    }

    #[test]
    fn setup_timeout_emits_close_work() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let deadline = match client.poll_output() {
            Output::Timeout(Some(deadline)) => deadline,
            output => panic!("expected SETUP deadline, got {output:?}"),
        };
        client
            .handle_input(Input::Timeout {
                time: time(start, deadline.duration_since(start)),
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::RequestTimedOut {
                connection: actual,
                cseq: 2,
            }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn setup_response_without_interleaved_transport_closes_the_connection() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: 1234;timeout=60\r\nTransport: RTP/AVP/TCP;unicast\r\n\r\n",
            })
            .unwrap_err();
        assert!(error.to_string().contains("no interleaved channel"));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn play_emits_request_and_initializes_configured_streams() {
        let (mut client, connection, start) = setup_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected PLAY transmit, got {output:?}"),
        };
        let wire = std::str::from_utf8(&wire).unwrap();
        assert!(wire.starts_with("PLAY rtsp://192.168.5.106:554/Streaming/Channels/101/?transportmode=unicast&profile=Profile_1 RTSP/1.0\r\n"));
        assert!(wire.contains("CSeq: 3\r\n"));
        assert!(wire.contains("Session: 708345999\r\n"));
        assert!(wire.contains("Range: npt=0.000-\r\n"));

        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + Duration::from_millis(8) + DEFAULT_RESPONSE_TIMEOUT
        ));
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(9)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::PlayResponse {
                connection: actual,
                response,
                ..
            }) if actual == connection && response.status_code == msg::StatusCode::OK
        ));
        assert_eq!(client.state(), ClientState::Playing);
        assert!(client.streams().unwrap()[0].ctx().is_some());
    }

    #[test]
    fn play_accepts_interleaved_data_before_response() {
        let (mut client, connection, start) = setup_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(9)),
                connection,
                data: b"\x24\x01\x00\x04rtcp",
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::AwaitingPlayResponse);

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(10)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::PlayResponse {
                connection: actual,
                response,
                ..
            }) if actual == connection && response.status_code == msg::StatusCode::OK
        ));
        assert_eq!(client.state(), ClientState::Playing);
    }

    #[test]
    fn play_queues_udp_data_before_response() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::SetupUdp {
                    stream: 0,
                    client_port: 50_000,
                },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: 708345999;timeout=60\r\nTransport: RTP/AVP/UDP;unicast;source=192.168.5.106;server_port=60000-60001;ssrc=4cacc3d1\r\n\r\n",
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        let mut packet = vec![0x80, 0xe0];
        packet.extend_from_slice(&24_104_u16.to_be_bytes());
        packet.extend_from_slice(&1_270_711_678_u32.to_be_bytes());
        packet.extend_from_slice(&0x4cac_c3d1_u32.to_be_bytes());
        packet.extend_from_slice(&[0x65, 0x88, 0x84, 0x21]);
        client
            .handle_input(Input::UdpData {
                time: time(start, Duration::from_millis(9)),
                stream: 0,
                kind: UdpPacketKind::Rtp,
                data: &packet,
            })
            .unwrap();
        assert_eq!(client.pending_udp.len(), 1);

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(10)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::PlayResponse { connection: actual, .. }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::CodecItem(crate::codec::CodecItem::VideoFrame(_)))
        ));
        assert!(client.pending_udp.is_empty());
    }

    #[test]
    fn play_queues_large_idr_udp_burst_before_response() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::SetupUdp {
                    stream: 0,
                    client_port: 50_000,
                },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: 708345999;timeout=60\r\nTransport: RTP/AVP/UDP;unicast;source=192.168.5.106;server_port=60000-60001;ssrc=4cacc3d1\r\n\r\n",
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        // Simulate a 100-packet 4K IDR FU-A burst arriving before PLAY 200 OK.
        let fragment_count = 100u16;
        for idx in 0..fragment_count {
            let is_first = idx == 0;
            let is_last = idx + 1 == fragment_count;
            let marker = if is_last { 0x80 } else { 0x00 };
            let fu_hdr =
                (if is_first { 0x80 } else { 0x00 }) | (if is_last { 0x40 } else { 0x00 }) | 0x05;
            let mut packet = vec![0x80, marker | 96];
            packet.extend_from_slice(&24_104_u16.wrapping_add(idx).to_be_bytes());
            packet.extend_from_slice(&1_270_711_678_u32.to_be_bytes());
            packet.extend_from_slice(&0x4cac_c3d1_u32.to_be_bytes());
            packet.extend_from_slice(&[0x7c, fu_hdr, 0x88, 0x84, 0x21]);
            client
                .handle_input(Input::UdpData {
                    time: time(start, Duration::from_millis(9)),
                    stream: 0,
                    kind: UdpPacketKind::Rtp,
                    data: &packet,
                })
                .unwrap();
        }
        assert_eq!(client.pending_udp.len(), usize::from(fragment_count));

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(10)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::PlayResponse { connection: actual, .. }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::CodecItem(crate::codec::CodecItem::VideoFrame(_)))
        ));
        assert!(client.pending_udp.is_empty());
    }

    #[test]
    fn play_rejects_a_presentation_without_configured_streams() {
        let (mut client, _connection, start) = described_client();
        let error = client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Play,
            })
            .unwrap_err();
        assert!(error.to_string().contains("configured stream"));
        assert_eq!(client.state(), ClientState::Described);
    }

    #[test]
    fn play_timeout_emits_close_work() {
        let (mut client, connection, start) = setup_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let deadline = match client.poll_output() {
            Output::Timeout(Some(deadline)) => deadline,
            output => panic!("expected PLAY deadline, got {output:?}"),
        };
        client
            .handle_input(Input::Timeout {
                time: time(start, deadline.duration_since(start)),
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::RequestTimedOut {
                connection: actual,
                cseq: 3,
            }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Failed);
    }

    #[test]
    fn interleaved_h264_rtp_emits_a_video_frame_after_play() {
        let (mut client, connection, start) = playing_client();
        let mut rtp = vec![0x80, 0xe0];
        rtp.extend(24_104_u16.to_be_bytes());
        rtp.extend(1_270_711_678_u32.to_be_bytes());
        rtp.extend(0x4cacc3d1_u32.to_be_bytes());
        rtp.extend([0x65, 0x88, 0x84, 0x21]);
        let mut interleaved = vec![b'$', 0];
        interleaved.extend(u16::try_from(rtp.len()).unwrap().to_be_bytes());
        interleaved.extend(rtp);

        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(10)),
                connection,
                data: &interleaved,
            })
            .unwrap();
        match client.poll_output() {
            Output::Event(Event::CodecItem(crate::codec::CodecItem::VideoFrame(frame))) => {
                assert!(frame.is_random_access_point());
                assert!(!frame.data().is_empty());
            }
            output => panic!("expected H.264 video frame, got {output:?}"),
        }
    }

    #[test]
    fn malformed_successful_describe_response_closes_the_connection() {
        let (mut client, connection, start) = describe_client();
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: 3\r\n\r\nv=0",
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unable to parse DESCRIBE response")
        );
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::DescribeResponse { connection: actual, .. }) if actual == connection
        ));
        assert_eq!(client.state(), ClientState::Failed);
        assert!(client.streams().is_none());
    }

    #[test]
    fn logging_helpers_redact_credentials_nonces_and_auth_headers() {
        let secret_url =
            Url::parse("rtsp://admin:hunter2@192.0.2.55:8554/h264Preview_01_main?token=abc")
                .unwrap();
        let safe = SafeUrl(&secret_url).to_string();
        assert_eq!(safe, "rtsp://192.0.2.55:8554/h264Preview_01_main?<query>");
        assert!(!safe.contains("admin"));
        assert!(!safe.contains("hunter2"));
        assert!(!safe.contains("abc"));

        let challenge = concat!(
            r#"Digest realm="Camera, Lobby", "#,
            r#"nonce="super-secret-nonce-value", "#,
            r#"qop="auth", algorithm=MD5, stale=TRUE, opaque="opaque-tok""#
        );
        let sanitized_challenge = sanitize_www_authenticate(challenge);
        assert!(sanitized_challenge.contains(r#"realm="Camera, Lobby""#));
        assert!(sanitized_challenge.contains(r#"qop="auth""#));
        assert!(sanitized_challenge.contains("algorithm=MD5"));
        assert!(sanitized_challenge.contains("stale=TRUE"));
        assert!(!sanitized_challenge.contains("super-secret-nonce-value"));
        assert!(!sanitized_challenge.contains("opaque-tok"));

        let mut headers = msg::Headers::default();
        headers.insert(
            msg::HeaderName::CSEQ,
            msg::HeaderValue::try_from("4").unwrap(),
        );
        headers.insert(
            msg::HeaderName::SESSION,
            msg::HeaderValue::try_from("99887766").unwrap(),
        );
        headers.insert(
            msg::HeaderName::AUTHORIZATION,
            msg::HeaderValue::try_from(r#"Digest username="admin", response="deadbeef""#).unwrap(),
        );
        headers.insert(
            msg::HeaderName::WWW_AUTHENTICATE,
            msg::HeaderValue::try_from(challenge).unwrap(),
        );
        headers.insert(
            msg::HeaderName::from_static("Proxy-Authenticate").unwrap(),
            msg::HeaderValue::try_from(challenge).unwrap(),
        );
        headers.insert(
            msg::HeaderName::from_static("Authentication-Info").unwrap(),
            msg::HeaderValue::try_from(r#"nextnonce="secret-next", rspauth="secret-rsp""#).unwrap(),
        );
        let rendered = format_rtsp_headers_sanitized(&headers);
        assert!(rendered.contains("CSeq: 4"));
        assert!(rendered.contains("Session: [REDACTED]"));
        assert!(!rendered.contains("99887766"));
        assert!(rendered.contains("Authorization: [REDACTED]"));
        assert!(rendered.contains("Authentication-Info: [REDACTED]"));
        assert!(rendered.contains(r#"Proxy-Authenticate: Digest realm="Camera, Lobby""#));
        assert!(!rendered.contains("deadbeef"));
        assert!(!rendered.contains("secret-next"));
        assert!(!rendered.contains("secret-rsp"));
        assert!(!rendered.contains("super-secret-nonce-value"));
    }

    #[test]
    fn malformed_auth_challenge_and_headers_do_not_leak_secrets() {
        let unterminated = r#"Digest realm="bad, nonce="CANARY_NONCE_1", opaque="CANARY_OPQ_1""#;
        let sanitized_unterminated = sanitize_www_authenticate(unterminated);
        assert_eq!(sanitized_unterminated, "Digest");
        assert!(!sanitized_unterminated.contains("CANARY_NONCE_1"));
        assert!(!sanitized_unterminated.contains("CANARY_OPQ_1"));

        let missing_comma = r#"Digest realm="cam" nonce="CANARY_NONCE_2""#;
        let sanitized_missing_comma = sanitize_www_authenticate(missing_comma);
        assert_eq!(sanitized_missing_comma, "Digest");
        assert!(!sanitized_missing_comma.contains("CANARY_NONCE_2"));

        let (mut client, connection, start) = describe_client_with_options(ClientOptions {
            credentials: Some(crate::client::Credentials {
                username: "admin".to_string(),
                password: "secret".to_string(),
            }),
            ..ClientOptions::default()
        });
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        let bad_401 = concat!(
            "RTSP/1.0 401 Unauthorized\r\n",
            "CSeq: 1\r\n",
            "WWW-Authenticate: Digest realm=\"bad, nonce=\"CANARY_NONCE_99\", opaque=\"CANARY_OPQ_99\"\r\n",
            "\r\n"
        );
        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: bad_401.as_bytes(),
            })
            .unwrap_err();
        let err_text = error.to_string();
        assert!(!err_text.contains("CANARY_NONCE_99"), "{err_text}");
        assert!(!err_text.contains("CANARY_OPQ_99"), "{err_text}");

        let mut headers = msg::Headers::default();
        headers.insert(
            msg::HeaderName::from_static("Proxy-Authentication-Info").unwrap(),
            msg::HeaderValue::try_from(r#"nextnonce="CANARY_PROXY_NEXT""#).unwrap(),
        );
        headers.insert(
            msg::HeaderName::from_static("Location").unwrap(),
            msg::HeaderValue::try_from("rtsp://admin:pw@192.0.2.1/live?token=CANARY_LOC").unwrap(),
        );
        headers.insert(
            msg::HeaderName::from_static("Content-Base").unwrap(),
            msg::HeaderValue::try_from("rtsp://admin:pw@192.0.2.1/base?token=CANARY_BASE").unwrap(),
        );
        headers.insert(
            msg::HeaderName::from_static("Content-Location").unwrap(),
            msg::HeaderValue::try_from("rtsp://admin:pw@192.0.2.1/loc?token=CANARY_CLOC").unwrap(),
        );
        headers.insert(
            msg::HeaderName::RTP_INFO,
            msg::HeaderValue::try_from(
                "url=rtsp://admin:pw@192.0.2.1/track1?token=CANARY_RTP;seq=10;rtptime=20",
            )
            .unwrap(),
        );
        let rendered = format_rtsp_headers_sanitized(&headers);
        assert!(rendered.contains("Proxy-Authentication-Info: [REDACTED]"));
        assert!(rendered.contains("Location: rtsp://192.0.2.1/live?<query>"));
        assert!(rendered.contains("Content-Base: rtsp://192.0.2.1/base?<query>"));
        assert!(rendered.contains("Content-Location: rtsp://192.0.2.1/loc?<query>"));
        assert!(
            rendered.contains("RTP-Info: url=rtsp://192.0.2.1/track1?<query>;seq=10;rtptime=20")
        );
        for canary in [
            "CANARY_PROXY_NEXT",
            "CANARY_LOC",
            "CANARY_BASE",
            "CANARY_CLOC",
            "CANARY_RTP",
            ":pw@",
        ] {
            assert!(!rendered.contains(canary), "leaked {canary}: {rendered}");
        }

        let sdp = concat!(
            "v=0\r\n",
            "u=rtsp://admin:sdp-pw@192.0.2.1/info?token=CANARY_SDP_U\r\n",
            "k=clear:CANARY_SDP_K\r\n",
            "m=video 0 RTP/AVP 96\r\n",
            "a=rtpmap:96 H264/90000\r\n",
            "a=control:rtsp://admin:sdp-pw@192.0.2.1/track0?token=CANARY_SDP_CTRL\r\n",
            "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:CANARY_SDP_CRYPTO\r\n"
        );
        let scrubbed_sdp = sanitize_sdp(sdp);
        assert!(scrubbed_sdp.contains("u=rtsp://192.0.2.1/info?<query>"));
        assert!(scrubbed_sdp.contains("k=[REDACTED]"));
        assert!(scrubbed_sdp.contains("a=control:rtsp://192.0.2.1/track0?<query>"));
        assert!(scrubbed_sdp.contains("a=crypto:[REDACTED]"));
        assert!(scrubbed_sdp.contains("a=rtpmap:96 H264/90000"));
        for canary in [
            "sdp-pw",
            "CANARY_SDP_U",
            "CANARY_SDP_K",
            "CANARY_SDP_CTRL",
            "CANARY_SDP_CRYPTO",
        ] {
            assert!(
                !scrubbed_sdp.contains(canary),
                "leaked {canary}: {scrubbed_sdp}"
            );
        }
    }

    #[test]
    fn setup_changed_session_id_omits_raw_session_ids() {
        let (mut client, connection, start) = described_client();
        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: CANARY_SESS_OLD;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n",
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Setup { stream: 1 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let error = client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(9)),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 3\r\nSession: CANARY_SESS_NEW2;timeout=60\r\nTransport: RTP/AVP/TCP;unicast;interleaved=2-3\r\n\r\n",
            })
            .unwrap_err();
        let err_text = error.to_string();
        assert!(
            err_text.contains("SETUP changed RTSP session id (old_len=15 new_len=16)"),
            "{err_text}"
        );
        assert!(!err_text.contains("CANARY_SESS_OLD"), "{err_text}");
        assert!(!err_text.contains("CANARY_SESS_NEW2"), "{err_text}");
    }

    fn playing_client_with_setup(
        options: ClientOptions,
        setup_response: &[u8],
    ) -> (RtspClient, TcpConnectionId, Instant) {
        let (mut client, connection, start) = describe_client_with_options(options);
        client
            .handle_input(Input::TcpConnected {
                time: time(start, Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(2)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(3)),
                connection,
                data: DESCRIBE_RESPONSE,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(4)),
                command: Command::Setup { stream: 0 },
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(5)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(6)),
                connection,
                data: setup_response,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::Command {
                time: time(start, Duration::from_millis(7)),
                command: Command::Play,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, Duration::from_millis(8)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_millis(9)),
                connection,
                data: PLAY_RESPONSE,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::PlayResponse { .. })
        ));
        (client, connection, start)
    }

    #[test]
    fn playing_session_sends_periodic_options_keepalive_without_interrupting_rtp() {
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=20\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);

        let expected_deadline = start + Duration::from_millis(9) + Duration::from_secs(10);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == expected_deadline
        ));

        client
            .handle_input(Input::Timeout {
                time: time(start, Duration::from_secs(10) + Duration::from_millis(9)),
            })
            .unwrap();
        let wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected OPTIONS keepalive transmit, got {output:?}"),
        };
        let wire = std::str::from_utf8(&wire).unwrap();
        assert!(wire.starts_with("OPTIONS rtsp://"));
        assert!(wire.contains("CSeq: 4\r\n"));
        assert!(wire.contains("Session: abc\r\n"));
        assert_eq!(client.state(), ClientState::Playing);

        let write_done = Duration::from_secs(10) + Duration::from_millis(12);
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, write_done),
                connection,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + write_done + DEFAULT_RESPONSE_TIMEOUT
        ));

        // Interleaved RTP must still decode while the keepalive response is in flight.
        let mut rtp = vec![0x80, 0xe0];
        rtp.extend(24_104_u16.to_be_bytes());
        rtp.extend(1_270_711_678_u32.to_be_bytes());
        rtp.extend(0x4cacc3d1_u32.to_be_bytes());
        rtp.extend([0x65, 0x88, 0x84, 0x21]);
        let mut interleaved = vec![b'$', 0];
        interleaved.extend(u16::try_from(rtp.len()).unwrap().to_be_bytes());
        interleaved.extend(rtp);
        client
            .handle_input(Input::TcpData {
                time: time(start, Duration::from_secs(10) + Duration::from_millis(15)),
                connection,
                data: &interleaved,
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::CodecItem(crate::codec::CodecItem::VideoFrame(_)))
        ));

        let resp_offset = Duration::from_secs(10) + Duration::from_millis(20);
        client
            .handle_input(Input::TcpData {
                time: time(start, resp_offset),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 4\r\nSession: abc\r\nPublic: OPTIONS, DESCRIBE, SETUP, TEARDOWN, PLAY\r\n\r\n",
            })
            .unwrap();
        let next_deadline = start + resp_offset + Duration::from_secs(10);
        assert_eq!(client.state(), ClientState::Playing);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == next_deadline
        ));
    }

    #[test]
    fn playing_keepalive_retries_once_on_stale_digest_401() {
        let options = ClientOptions {
            credentials: Some(crate::client::Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            }),
            ..ClientOptions::default()
        };
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=20\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";
        let (mut client, connection, start) = playing_client_with_setup(options, setup);
        let _ = client.poll_output();

        let ka_time = Duration::from_secs(10) + Duration::from_millis(9);
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, ka_time + Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        client
            .handle_input(Input::TcpData {
                time: time(start, ka_time + Duration::from_millis(2)),
                connection,
                data: b"RTSP/1.0 401 Unauthorized\r\nCSeq: 4\r\nWWW-Authenticate: Digest realm=\"IPCAM\", nonce=\"FRESH_NONCE_1\", stale=TRUE\r\n\r\n",
            })
            .unwrap();
        let retry_wire = match client.poll_output() {
            Output::TcpTransmit {
                connection: actual,
                data,
            } if actual == connection => data,
            output => panic!("expected retried OPTIONS keepalive, got {output:?}"),
        };
        let retry_wire = std::str::from_utf8(&retry_wire).unwrap();
        assert!(retry_wire.starts_with("OPTIONS rtsp://"));
        assert!(retry_wire.contains("CSeq: 5\r\n"));
        assert!(retry_wire.contains("Authorization: Digest "));
        assert!(retry_wire.contains("FRESH_NONCE_1"));

        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, ka_time + Duration::from_millis(3)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let ok_offset = ka_time + Duration::from_millis(4);
        client
            .handle_input(Input::TcpData {
                time: time(start, ok_offset),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 5\r\nSession: abc\r\n\r\n",
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::Playing);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + ok_offset + Duration::from_secs(10)
        ));
    }

    #[test]
    fn playing_keepalive_fails_on_454_or_response_timeout() {
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=20\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";

        // 454 Session Not Found fails cleanly and closes TCP.
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);
        let _ = client.poll_output();
        let ka_time = Duration::from_secs(10) + Duration::from_millis(9);
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, ka_time + Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        let err = client
            .handle_input(Input::TcpData {
                time: time(start, ka_time + Duration::from_millis(2)),
                connection,
                data: b"RTSP/1.0 454 Session Not Found\r\nCSeq: 4\r\n\r\n",
            })
            .unwrap_err();
        assert!(err.to_string().contains("454"), "{err}");
        assert_eq!(client.state(), ClientState::Failed);
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));

        // Response timeout closes TCP and emits RequestTimedOut.
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);
        let _ = client.poll_output();
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        let _ = client.poll_output();
        let write_done = ka_time + Duration::from_millis(1);
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, write_done),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();
        client
            .handle_input(Input::Timeout {
                time: time(start, write_done + DEFAULT_RESPONSE_TIMEOUT),
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::Failed);
        assert!(matches!(
            client.poll_output(),
            Output::Event(Event::RequestTimedOut {
                connection: actual,
                cseq: 4,
            }) if actual == connection
        ));
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
    }

    #[test]
    fn early_keepalive_response_before_write_completed_does_not_fail() {
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=1\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);

        // timeout=1 -> sub-second 500ms keepalive interval.
        let expected_first = start + Duration::from_millis(9) + Duration::from_millis(500);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == expected_first
        ));

        let ka_time = Duration::from_millis(509);
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        assert!(matches!(
            client.poll_output(),
            Output::TcpTransmit { connection: actual, .. } if actual == connection
        ));

        // Server responds before TcpWriteCompleted arrives.
        let resp_offset = ka_time + Duration::from_millis(1);
        client
            .handle_input(Input::TcpData {
                time: time(start, resp_offset),
                connection,
                data: b"RTSP/1.0 200 OK\r\nCSeq: 4\r\nSession: abc\r\n\r\n",
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::Playing);

        // Late TcpWriteCompleted must not trigger InvalidState or overwrite Scheduled deadline.
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, resp_offset + Duration::from_millis(1)),
                connection,
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::Playing);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + resp_offset + Duration::from_millis(500)
        ));
    }

    #[test]
    fn send_keepalive_failure_fails_playing_connection() {
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=20\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);
        let _ = client.poll_output();

        // Force take_cseq overflow during handle_timeout send_keepalive.
        client.next_cseq = u32::MAX;
        let ka_time = Duration::from_secs(10) + Duration::from_millis(9);
        let err = client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidState(_)));
        assert_eq!(client.state(), ClientState::Failed);
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));

        // Force send_keepalive failure during 401 retry in handle_keepalive_response.
        let options = ClientOptions {
            credentials: Some(crate::client::Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            }),
            ..ClientOptions::default()
        };
        let (mut client, connection, start) = playing_client_with_setup(options, setup);
        let _ = client.poll_output();
        client.next_cseq = u32::MAX - 1;
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        let _ = client.poll_output();
        let err = client
            .handle_input(Input::TcpData {
                time: time(start, ka_time + Duration::from_millis(1)),
                connection,
                data: b"RTSP/1.0 401 Unauthorized\r\nCSeq: 4294967294\r\nWWW-Authenticate: Digest realm=\"IPCAM\", nonce=\"FRESH_NONCE_1\", stale=TRUE\r\n\r\n",
            })
            .unwrap_err();
        assert!(matches!(err, CoreError::InvalidState(_)));
        assert_eq!(client.state(), ClientState::Failed);
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
    }

    #[test]
    fn playing_keepalive_timeout_reschedules_while_media_is_active_and_fails_on_late_454() {
        let setup = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: abc;timeout=20\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=4cacc3d1;mode=\"play\"\r\n\r\n";
        let (mut client, connection, start) =
            playing_client_with_setup(ClientOptions::default(), setup);
        let _ = client.poll_output();

        let ka_time = Duration::from_secs(10) + Duration::from_millis(9);
        client
            .handle_input(Input::Timeout {
                time: time(start, ka_time),
            })
            .unwrap();
        let _ = client.poll_output();
        let write_done = ka_time + Duration::from_millis(1);
        client
            .handle_input(Input::TcpWriteCompleted {
                time: time(start, write_done),
                connection,
            })
            .unwrap();
        let _ = client.poll_output();

        // Interleaved RTP packet arrives while awaiting keepalive response.
        let rtp_pkt = [
            b'$', 0x00, 0x00, 14, 0x80, 96, 0x5e, 0x28, 0, 0, 0, 1, 0x4c, 0xac, 0xc3, 0xd1, 0x65,
            0x00,
        ];
        client
            .handle_input(Input::TcpData {
                time: time(start, write_done + Duration::from_millis(100)),
                connection,
                data: &rtp_pkt,
            })
            .unwrap();
        while !matches!(client.poll_output(), Output::Timeout(_)) {}

        let timeout_at = write_done + DEFAULT_RESPONSE_TIMEOUT;
        client
            .handle_input(Input::Timeout {
                time: time(start, timeout_at),
            })
            .unwrap();
        assert_eq!(client.state(), ClientState::Playing);
        assert!(matches!(
            client.poll_output(),
            Output::Timeout(Some(deadline)) if deadline == start + timeout_at + Duration::from_secs(10)
        ));

        // Late 454 Session Not Found after rescheduling must still fail immediately.
        let err = client
            .handle_input(Input::TcpData {
                time: time(start, timeout_at + Duration::from_millis(5)),
                connection,
                data: b"RTSP/1.0 454 Session Not Found\r\nCSeq: 4\r\n\r\n",
            })
            .unwrap_err();
        assert!(err.to_string().contains("454"), "{err}");
        assert_eq!(client.state(), ClientState::Failed);
        assert!(matches!(
            client.poll_output(),
            Output::CloseTcp { connection: actual } if actual == connection
        ));
    }

    #[test]
    fn copy_udp_datagram_reuses_shared_slab_and_handles_empty_payload() {
        let mut client = RtspClient::default();
        assert!(client.copy_udp_datagram(&[]).is_empty());

        let first = client.copy_udp_datagram(&[0xAAu8; 1_200]);
        let second = client.copy_udp_datagram(&[0xBBu8; 1_200]);
        assert_eq!(first.len(), 1_200);
        assert_eq!(second.len(), 1_200);
        let first_end = first.as_ptr() as usize + first.len();
        assert_eq!(
            second.as_ptr() as usize,
            first_end,
            "consecutive UDP datagrams should share one contiguous slab"
        );
        let slab_start = first.as_ptr() as usize;
        drop(first);
        drop(second);

        // Once slices drop, exhausting remaining slab capacity reclaims the slab in place.
        let mut last_ptr = 0usize;
        for _ in 0..64 {
            let pkt = client.copy_udp_datagram(&[0xCCu8; 1_200]);
            last_ptr = pkt.as_ptr() as usize;
            drop(pkt);
        }
        assert!(
            last_ptr >= slab_start && last_ptr < slab_start + RTSP_FRAMER_SLAB_BYTES,
            "reclaimed slab pointer should stay within the original 64 KiB slab"
        );
    }
}
