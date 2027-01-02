use super::audio::ObservedAudio;
use crate::{
    cameras::{SessionTimestampNormalizer, VideoEncoding},
    keeppeek::{KeepPeekEvent, StreamKind, VideoMeta},
    shutdown::Shutdown,
    stats::{
        CameraReport, HealthRegistry, IngressSnapshot, IngressStats, REPORT_INTERVAL, audio_report,
        log_camera_report, video_report,
    },
    storage::{
        AudioFrame, MediaFrame, RecordingFrame, RecordingStreamIdentity, StorageHandle, VideoCodec,
        VideoFrame,
    },
    webrtc::{
        Publisher, Source, TalkbackRoute,
        audio::{AudioCodec as WebRtcAudioCodec, AudioFrame as WebRtcAudioFrame, encode_g711},
    },
};
use ::isapi::blocking::{Client as IsapiClient, Speaker as IsapiSpeaker, Talk as IsapiTalk};
use ::isapi::{Credentials as IsapiCredentials, management::AudioCodec as IsapiAudioCodec};
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use retina::{
    client::{
        Credentials,
        core::{
            ClientOptions, ClientState, Command, Event, Input, Output, RtspClient, TcpConnectionId,
            Time, UdpPacketKind,
        },
    },
    codec::{CodecItem, ParametersRef, VideoParametersCodec},
};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket},
    sync::mpsc::SyncSender,
    time::{Duration, Instant, SystemTime},
};
use url::Url;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MEDIA_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const KEYFRAME_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_POLL_INTERVAL: Duration = Duration::from_millis(250);
const TALKBACK_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TALKBACK_FRAMES_PER_TICK_MAX: usize = 8;

const _: () = {
    assert!(TALKBACK_FRAMES_PER_TICK_MAX > 0);
};
const TCP_HANDSHAKE_READ_BUFFER_SIZE: usize = 16 * 1024;
const TCP_PLAY_READ_BUFFER_SIZE: usize = 64 * 1024;
const MAX_TCP_RECV_BATCH: usize = 8;
const MAX_UDP_RECV_BATCH: usize = 64;
const UDP_READ_BUFFER_SIZE: usize = 65_536;
const UDP_RECEIVE_BUFFER_SIZE: usize = 4 * 1024 * 1024;
const TCP_POLL_KEY: usize = 0;
const TCP_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtspTransport {
    Tcp,
    Udp,
}

struct UdpSockets {
    rtp: UdpSocket,
    rtcp: UdpSocket,
}

fn wait_tcp_writable(stream: &TcpStream, timeout: Duration) -> std::io::Result<()> {
    struct Guard<'a> {
        poller: &'a Poller,
        stream: &'a TcpStream,
    }

    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            let _ = self.poller.delete(self.stream);
        }
    }

    // Use a dedicated poller so readable TCP or UDP events do not spin or consume Oneshot interests.
    let poller = Poller::new()?;
    // SAFETY: `Guard::drop` deletes `stream` from `poller` before `wait_tcp_writable` returns.
    unsafe {
        poller.add(stream, PollEvent::writable(0))?;
    }
    let _guard = Guard {
        poller: &poller,
        stream,
    };
    let mut events = PollEvents::new();
    poller.wait(&mut events, Some(timeout))?;
    Ok(())
}

fn source_epoch(session: uuid::Uuid) -> std::sync::Arc<crate::storage::segment::RecordingRtpEpoch> {
    std::sync::Arc::new(crate::storage::segment::RecordingRtpEpoch {
        session_id: *session.as_bytes(),
        epoch_id: *uuid::Uuid::new_v4().as_bytes(),
    })
}

fn original_rtp_time(
    epoch: &std::sync::Arc<crate::storage::segment::RecordingRtpEpoch>,
    packet: retina::Timestamp,
) -> crate::storage::segment::RecordingRtpTime {
    crate::storage::segment::RecordingRtpTime {
        epoch: epoch.clone(),
        clock_rate: packet.clock_rate(),
        timestamp: packet.timestamp(),
    }
}

struct SafeUrl<'a>(&'a Url);

impl std::fmt::Display for SafeUrl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}://{}",
            self.0.scheme(),
            self.0.host_str().unwrap_or("<none>")
        )?;
        if let Some(port) = self.0.port() {
            write!(f, ":{port}")?;
        }
        f.write_str(self.0.path())?;
        if self.0.query().is_some() {
            f.write_str("?<query>")?;
        }
        Ok(())
    }
}

struct VideoContinuity {
    awaiting_random_access: bool,
}

impl VideoContinuity {
    const fn new() -> Self {
        Self {
            awaiting_random_access: false,
        }
    }

    const fn accepts(&mut self, loss: u16, is_random_access_point: bool) -> bool {
        if loss > 0 {
            self.awaiting_random_access = true;
            return false;
        }
        if self.awaiting_random_access {
            if !is_random_access_point {
                return false;
            }
            self.awaiting_random_access = false;
        }
        true
    }
}

struct VideoProgressWatchdog {
    media_deadline: Instant,
    keyframe_deadline: Instant,
}

impl VideoProgressWatchdog {
    fn new(now: Instant) -> Self {
        Self {
            media_deadline: now + MEDIA_IDLE_TIMEOUT,
            keyframe_deadline: now + KEYFRAME_IDLE_TIMEOUT,
        }
    }

    fn next_deadline(&self) -> Instant {
        self.media_deadline.min(self.keyframe_deadline)
    }

    fn note_accepted_frame(&mut self, now: Instant, is_keyframe: bool) {
        self.media_deadline = now + MEDIA_IDLE_TIMEOUT;
        if is_keyframe {
            self.keyframe_deadline = now + KEYFRAME_IDLE_TIMEOUT;
        }
    }

    fn expired_reason(&self, now: Instant) -> Option<&'static str> {
        if now >= self.media_deadline {
            Some("no accepted video frames")
        } else if now >= self.keyframe_deadline {
            Some("no video keyframe")
        } else {
            None
        }
    }
}

/// Typed RTSP non-2xx status error preserved through `anyhow::Error` for structured callers.
#[derive(Debug, Clone)]
pub struct RtspStatusError {
    pub method: &'static str,
    pub status_code: u16,
    pub reason: String,
}

impl std::fmt::Display for RtspStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RTSP {} failed with {} {}",
            self.method, self.status_code, self.reason
        )
    }
}

impl std::error::Error for RtspStatusError {}

struct BlockingRtsp {
    client: RtspClient,
    shutdown: Shutdown,
    poller: Poller,
    poll_events: PollEvents,
    connection: Option<(TcpConnectionId, TcpStream)>,
    deadline: Option<Instant>,
    op_deadline: Option<Instant>,
    items: VecDeque<CodecItem>,
    read_buffer: Vec<u8>,
    udp_buffer: Vec<u8>,
    udp_streams: HashMap<usize, UdpSockets>,
}

impl Drop for BlockingRtsp {
    fn drop(&mut self) {
        if let Some((_, stream)) = self.connection.take() {
            let _ = self.poller.delete(&stream);
        }
        for (_, sockets) in self.udp_streams.drain() {
            let _ = self.poller.delete(&sockets.rtp);
            let _ = self.poller.delete(&sockets.rtcp);
        }
    }
}

impl BlockingRtsp {
    #[cfg(test)]
    fn describe(url: Url, credentials: Credentials) -> anyhow::Result<Self> {
        Self::describe_with_shutdown(url, credentials, Shutdown::new())
    }

    #[cfg(test)]
    fn describe_with_shutdown(
        url: Url,
        credentials: Credentials,
        shutdown: Shutdown,
    ) -> anyhow::Result<Self> {
        Self::describe_with_shutdown_and_deadline(url, credentials, shutdown, None)
    }

    fn describe_with_shutdown_and_deadline(
        url: Url,
        credentials: Credentials,
        shutdown: Shutdown,
        op_deadline: Option<Instant>,
    ) -> anyhow::Result<Self> {
        Self::describe_with_options(
            url,
            credentials,
            shutdown,
            op_deadline,
            retina::client::UnknownRtcpSsrcPolicy::Default,
        )
    }

    fn describe_with_options(
        url: Url,
        credentials: Credentials,
        shutdown: Shutdown,
        op_deadline: Option<Instant>,
        unknown_rtcp_ssrc: retina::client::UnknownRtcpSsrcPolicy,
    ) -> anyhow::Result<Self> {
        let mut driver = Self {
            client: RtspClient::new(ClientOptions {
                credentials: Some(credentials),
                unknown_rtcp_ssrc,
                frame_allocator: |cap| crate::buffer_pool::take(cap).into_raw_vec(),
                ..ClientOptions::default()
            }),
            shutdown,
            poller: Poller::new()?,
            poll_events: PollEvents::new(),
            connection: None,
            deadline: None,
            op_deadline,
            items: VecDeque::new(),
            read_buffer: vec![0; TCP_HANDSHAKE_READ_BUFFER_SIZE],
            udp_buffer: Vec::new(),
            udp_streams: HashMap::new(),
        };
        driver.apply(Input::Command {
            time: now(),
            command: Command::Describe { url },
        })?;
        driver.wait_for_state(ClientState::Described)?;
        Ok(driver)
    }

    fn streams(&self) -> &[retina::client::Stream] {
        self.client
            .streams()
            .expect("described RTSP client retains its presentation")
    }

    fn setup(&mut self, stream: usize, transport: RtspTransport) -> anyhow::Result<()> {
        let command = match transport {
            RtspTransport::Tcp => Command::Setup { stream },
            RtspTransport::Udp => {
                let sockets = self.bind_udp_pair()?;
                let client_port = sockets.rtp.local_addr()?.port();
                if self.udp_buffer.len() < UDP_READ_BUFFER_SIZE {
                    self.udp_buffer.resize(UDP_READ_BUFFER_SIZE, 0);
                }
                let mode = self.poll_mode();
                let rtcp_key = Self::udp_poll_key(stream, UdpPacketKind::Rtcp);
                let rtp_key = Self::udp_poll_key(stream, UdpPacketKind::Rtp);
                // SAFETY: `BlockingRtsp::drop` removes every UDP socket from `self.poller` before drop.
                unsafe {
                    self.poller.add_with_mode(
                        &sockets.rtcp,
                        PollEvent::readable(rtcp_key),
                        mode,
                    )?;
                    if let Err(error) =
                        self.poller
                            .add_with_mode(&sockets.rtp, PollEvent::readable(rtp_key), mode)
                    {
                        let _ = self.poller.delete(&sockets.rtcp);
                        return Err(error.into());
                    }
                }
                if let Some(prev) = self.udp_streams.insert(stream, sockets) {
                    let _ = self.poller.delete(&prev.rtp);
                    let _ = self.poller.delete(&prev.rtcp);
                }
                Command::SetupUdp {
                    stream,
                    client_port,
                }
            }
        };
        self.apply(Input::Command {
            time: now(),
            command,
        })?;
        self.wait_for_state(ClientState::Described)
    }

    fn bind_udp_pair(&self) -> anyhow::Result<UdpSockets> {
        let local_ip = self
            .connection
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("RTSP core has no active TCP connection"))?
            .1
            .local_addr()?
            .ip();
        for _ in 0..100 {
            let rtp = UdpSocket::bind(SocketAddr::new(local_ip, 0))?;
            let rtp_port = rtp.local_addr()?.port();
            let Some(rtcp_port) = rtp_port.checked_add(1) else {
                continue;
            };
            let Ok(rtcp) = UdpSocket::bind(SocketAddr::new(local_ip, rtcp_port)) else {
                continue;
            };
            rtp.set_nonblocking(true)?;
            rtcp.set_nonblocking(true)?;
            socket2::SockRef::from(&rtp).set_recv_buffer_size(UDP_RECEIVE_BUFFER_SIZE)?;
            socket2::SockRef::from(&rtcp).set_recv_buffer_size(UDP_RECEIVE_BUFFER_SIZE)?;
            return Ok(UdpSockets { rtp, rtcp });
        }
        anyhow::bail!("unable to bind adjacent UDP ports for RTP and RTCP")
    }

    fn play(&mut self) -> anyhow::Result<()> {
        self.apply(Input::Command {
            time: now(),
            command: Command::Play,
        })?;
        self.wait_for_state(ClientState::Playing)?;
        if self.read_buffer.len() < TCP_PLAY_READ_BUFFER_SIZE {
            self.read_buffer.resize(TCP_PLAY_READ_BUFFER_SIZE, 0);
        }
        Ok(())
    }

    fn play_reporting_failure(
        &mut self,
        report: impl FnOnce(&[retina::client::Stream]),
    ) -> anyhow::Result<()> {
        self.play().inspect_err(|_| report(self.streams()))
    }

    fn next_item(
        &mut self,
        shutdown: &Shutdown,
        deadline: Option<Instant>,
    ) -> anyhow::Result<Option<CodecItem>> {
        self.next_item_with_poll(shutdown, deadline, || SOCKET_POLL_INTERVAL)
    }

    fn next_item_with_poll(
        &mut self,
        shutdown: &Shutdown,
        deadline: Option<Instant>,
        mut on_poll: impl FnMut() -> Duration,
    ) -> anyhow::Result<Option<CodecItem>> {
        loop {
            if let Some(item) = self.items.pop_front() {
                return Ok(Some(item));
            }
            if shutdown.is_cancelled() {
                return Ok(None);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                anyhow::bail!("RTSP video stream made no media progress before its deadline")
            }
            let poll_interval = on_poll().clamp(Duration::from_millis(1), SOCKET_POLL_INTERVAL);
            self.pump_socket_with_interval(poll_interval)?;
        }
    }

    fn apply(&mut self, input: Input<'_>) -> anyhow::Result<()> {
        self.client.handle_input(input)?;
        self.drain_outputs()
    }

    fn wait_for_state(&mut self, expected: ClientState) -> anyhow::Result<()> {
        loop {
            if self.shutdown.is_cancelled() {
                anyhow::bail!("RTSP operation cancelled")
            }
            if self.op_deadline.is_some_and(|d| Instant::now() >= d) {
                anyhow::bail!("RTSP operation timed out before deadline")
            }
            match self.client.state() {
                state if state == expected => return Ok(()),
                state @ (ClientState::Failed | ClientState::Closed) => {
                    anyhow::bail!("RTSP client ended in {state:?} while waiting for {expected:?}")
                }
                _ => self.pump_socket()?,
            }
        }
    }

    fn drain_outputs(&mut self) -> anyhow::Result<()> {
        loop {
            match self.client.poll_output() {
                Output::OpenTcp { connection, target } => {
                    let stream = self.connect_tcp(target.host.as_ref(), target.port)?;
                    stream.set_nodelay(true)?;
                    stream.set_nonblocking(true)?;
                    if let Some((_, prev)) = self.connection.take() {
                        let _ = self.poller.delete(&prev);
                    }
                    let mode = self.poll_mode();
                    // SAFETY: `CloseTcp` and `BlockingRtsp::drop` delete `stream` from `self.poller` before drop.
                    unsafe {
                        self.poller.add_with_mode(
                            &stream,
                            PollEvent::readable(TCP_POLL_KEY),
                            mode,
                        )?;
                    }
                    self.connection = Some((connection, stream));
                    self.client.handle_input(Input::TcpConnected {
                        time: now(),
                        connection,
                    })?;
                }
                Output::TcpTransmit { connection, data } => {
                    self.write_tcp_all(connection, &data)?;
                    self.client.handle_input(Input::TcpWriteCompleted {
                        time: now(),
                        connection,
                    })?;
                }
                Output::CloseTcp { connection } => {
                    if self
                        .connection
                        .as_ref()
                        .is_some_and(|(actual, _)| *actual == connection)
                        && let Some((_, stream)) = self.connection.take()
                    {
                        let _ = self.poller.delete(&stream);
                    }
                }
                Output::Event(event) => self.handle_event(event)?,
                Output::Timeout(deadline) => {
                    self.deadline = deadline;
                    return Ok(());
                }
                _ => anyhow::bail!("RTSP core emitted unsupported caller work"),
            }
        }
    }

    fn connect_tcp(&self, host: &str, port: u16) -> anyhow::Result<TcpStream> {
        let mut deadline = Instant::now() + TCP_CONNECT_TIMEOUT;
        if let Some(op_deadline) = self.op_deadline {
            deadline = deadline.min(op_deadline);
        }
        let mut last_error = None;
        for address in (host, port).to_socket_addrs()? {
            if self.shutdown.is_cancelled() {
                anyhow::bail!("RTSP operation cancelled")
            }
            let Some(timeout) = deadline.checked_duration_since(Instant::now()) else {
                anyhow::bail!("RTSP TCP connect timed out before deadline");
            };
            match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => {
                    if self.shutdown.is_cancelled() {
                        anyhow::bail!("RTSP operation cancelled")
                    }
                    return Ok(stream);
                }
                Err(error) => last_error = Some(error),
            }
        }
        match last_error {
            Some(error) => Err(error.into()),
            None => anyhow::bail!("RTSP target {host}:{port} resolved to no addresses"),
        }
    }

    fn handle_event(&mut self, event: Event) -> anyhow::Result<()> {
        match event {
            Event::CodecItem(item) => self.items.push_back(item),
            Event::DescribeResponse { response, .. }
                if !response.status_code.is_success()
                    && self.client.state() == ClientState::Failed =>
            {
                return Err(anyhow::Error::new(RtspStatusError {
                    method: "DESCRIBE",
                    status_code: u16::from(response.status_code),
                    reason: response.reason_phrase,
                }));
            }
            Event::SetupResponse { response, .. }
                if !response.status_code.is_success()
                    && self.client.state() == ClientState::Failed =>
            {
                return Err(anyhow::Error::new(RtspStatusError {
                    method: "SETUP",
                    status_code: u16::from(response.status_code),
                    reason: response.reason_phrase,
                }));
            }
            Event::UdpSetup {
                stream,
                source,
                server_port,
            } => {
                let source = source.unwrap_or(
                    self.connection
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("RTSP TCP connection is unavailable"))?
                        .1
                        .peer_addr()?
                        .ip(),
                );
                let sockets = self.udp_streams.get(&stream).ok_or_else(|| {
                    anyhow::anyhow!("RTSP core configured unknown UDP stream {stream}")
                })?;
                sockets.rtp.connect(SocketAddr::new(source, server_port))?;
                sockets.rtcp.connect(SocketAddr::new(
                    source,
                    server_port
                        .checked_add(1)
                        .ok_or_else(|| anyhow::anyhow!("invalid RTCP server port"))?,
                ))?;
            }
            Event::PlayResponse { response, .. }
                if !response.status_code.is_success()
                    && self.client.state() == ClientState::Failed =>
            {
                return Err(anyhow::Error::new(RtspStatusError {
                    method: "PLAY",
                    status_code: u16::from(response.status_code),
                    reason: response.reason_phrase,
                }));
            }
            Event::TcpConnectFailed { error, .. } => {
                anyhow::bail!("RTSP TCP connection failed: {error}")
            }
            Event::TcpClosed { .. } => anyhow::bail!("RTSP TCP connection closed"),
            Event::RequestTimedOut { cseq, .. } => {
                anyhow::bail!("RTSP request CSeq {cseq} timed out")
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_mode(&self) -> PollMode {
        if self.poller.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        }
    }

    const fn udp_poll_key(stream: usize, kind: UdpPacketKind) -> usize {
        1 + stream * 2
            + match kind {
                UdpPacketKind::Rtcp => 0,
                UdpPacketKind::Rtp => 1,
            }
    }

    fn write_tcp_all(&mut self, connection: TcpConnectionId, data: &[u8]) -> anyhow::Result<()> {
        let mut written = 0usize;
        let deadline = self.op_deadline.map_or_else(
            || Instant::now() + TCP_WRITE_TIMEOUT,
            |d| d.min(Instant::now() + TCP_WRITE_TIMEOUT),
        );
        while written < data.len() {
            if self.shutdown.is_cancelled() {
                anyhow::bail!("RTSP operation cancelled");
            }
            let res = self.connection_for(connection)?.write(&data[written..]);
            match res {
                Ok(0) => anyhow::bail!("RTSP TCP write returned zero bytes"),
                Ok(n) => written += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        anyhow::bail!("RTSP TCP write timed out");
                    }
                    let (_, stream) = self
                        .connection
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("RTSP core has no active TCP connection"))?;
                    wait_tcp_writable(stream, remaining.min(SOCKET_POLL_INTERVAL))?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn pump_socket(&mut self) -> anyhow::Result<()> {
        self.pump_socket_with_interval(SOCKET_POLL_INTERVAL)
    }

    fn pump_socket_with_interval(&mut self, poll_interval: Duration) -> anyhow::Result<()> {
        let now_monotonic = Instant::now();
        if self
            .deadline
            .is_some_and(|deadline| now_monotonic >= deadline)
        {
            self.apply(Input::Timeout {
                time: Time {
                    monotonic: now_monotonic,
                    wall: SystemTime::now(),
                },
            })?;
            return Ok(());
        }
        let effective_deadline = match (self.deadline, self.op_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let timeout = effective_deadline
            .map(|deadline| deadline.saturating_duration_since(now_monotonic))
            .map(|timeout| timeout.min(poll_interval))
            .unwrap_or(poll_interval);
        self.poll_events.clear();
        self.poller.wait(&mut self.poll_events, Some(timeout))?;
        if self.poll_events.is_empty() {
            self.client.handle_input(Input::Timeout { time: now() })?;
            self.drain_outputs()?;
            return Ok(());
        }
        let mut tcp_ready = false;
        let mut ready_udp = [(0usize, UdpPacketKind::Rtcp); 16];
        let mut ready_udp_len = 0usize;
        let mut udp_overflow = false;
        for event in self.poll_events.iter() {
            if event.key == TCP_POLL_KEY {
                tcp_ready = true;
            } else {
                let offset = event.key - 1;
                let stream = offset / 2;
                let kind = if offset % 2 == 0 {
                    UdpPacketKind::Rtcp
                } else {
                    UdpPacketKind::Rtp
                };
                if ready_udp_len < ready_udp.len() {
                    ready_udp[ready_udp_len] = (stream, kind);
                    ready_udp_len += 1;
                } else {
                    udp_overflow = true;
                }
            }
        }
        let level_mode = self.poller.supports_level();
        // Drain TCP control responses (e.g., PLAY 200 OK) before UDP so state transitions before media arrives.
        if tcp_ready {
            self.pump_tcp()?;
            if !level_mode && let Some((_, stream)) = &self.connection {
                self.poller.modify_with_mode(
                    stream,
                    PollEvent::readable(TCP_POLL_KEY),
                    PollMode::Oneshot,
                )?;
            }
        }
        if udp_overflow {
            self.pump_all_udp()?;
        } else {
            for &(stream, kind) in &ready_udp[..ready_udp_len] {
                self.pump_udp_socket(stream, kind)?;
                if !level_mode && let Some(sockets) = self.udp_streams.get(&stream) {
                    let socket = match kind {
                        UdpPacketKind::Rtcp => &sockets.rtcp,
                        UdpPacketKind::Rtp => &sockets.rtp,
                    };
                    self.poller.modify_with_mode(
                        socket,
                        PollEvent::readable(Self::udp_poll_key(stream, kind)),
                        PollMode::Oneshot,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn pump_tcp(&mut self) -> anyhow::Result<()> {
        let mut buffer = std::mem::take(&mut self.read_buffer);
        let batch_time = now();
        let result = (|| -> anyhow::Result<()> {
            for _ in 0..MAX_TCP_RECV_BATCH {
                let read = {
                    let (_, stream) = self
                        .connection
                        .as_mut()
                        .ok_or_else(|| anyhow::anyhow!("RTSP core has no active TCP connection"))?;
                    stream.read(&mut buffer)
                };
                match read {
                    Ok(0) => {
                        let connection = self.active_connection()?;
                        self.apply(Input::TcpClosed {
                            time: batch_time,
                            connection,
                        })?;
                        break;
                    }
                    Ok(len) => {
                        let connection = self.active_connection()?;
                        self.apply(Input::TcpData {
                            time: batch_time,
                            connection,
                            data: &buffer[..len],
                        })?;
                        // Continue draining full chunks during playback so multi-chunk 4K frames
                        // finish in one poll cycle without changing handshake pacing.
                        if len < buffer.len()
                            || self.client.state() != ClientState::Playing
                            || !self.items.is_empty()
                        {
                            break;
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(())
        })();
        self.read_buffer = buffer;
        result
    }

    fn pump_udp_socket(&mut self, stream: usize, kind: UdpPacketKind) -> anyhow::Result<()> {
        let mut buffer = std::mem::take(&mut self.udp_buffer);
        let batch_time = now();
        let mut received = 0usize;
        let result = (|| -> anyhow::Result<()> {
            let Some(sockets) = self.udp_streams.get(&stream) else {
                return Ok(());
            };
            let socket = match kind {
                UdpPacketKind::Rtcp => &sockets.rtcp,
                UdpPacketKind::Rtp => &sockets.rtp,
            };
            while received < MAX_UDP_RECV_BATCH {
                match socket.recv(&mut buffer) {
                    Ok(len) => {
                        received += 1;
                        self.client.handle_input(Input::UdpData {
                            time: batch_time,
                            stream,
                            kind,
                            data: &buffer[..len],
                        })?;
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::ConnectionRefused
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(())
        })();
        self.udp_buffer = buffer;
        result?;
        if received > 0 {
            self.drain_outputs()?;
        }
        Ok(())
    }

    fn pump_all_udp(&mut self) -> anyhow::Result<()> {
        let streams: Vec<usize> = self.udp_streams.keys().copied().collect();
        let level_mode = self.poller.supports_level();
        for stream in streams {
            for kind in [UdpPacketKind::Rtcp, UdpPacketKind::Rtp] {
                self.pump_udp_socket(stream, kind)?;
                if !level_mode && let Some(sockets) = self.udp_streams.get(&stream) {
                    let socket = match kind {
                        UdpPacketKind::Rtcp => &sockets.rtcp,
                        UdpPacketKind::Rtp => &sockets.rtp,
                    };
                    self.poller.modify_with_mode(
                        socket,
                        PollEvent::readable(Self::udp_poll_key(stream, kind)),
                        PollMode::Oneshot,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn active_connection(&self) -> anyhow::Result<TcpConnectionId> {
        self.connection
            .as_ref()
            .map(|(connection, _)| *connection)
            .ok_or_else(|| anyhow::anyhow!("RTSP core has no active TCP connection"))
    }

    fn connection_for(&mut self, connection: TcpConnectionId) -> anyhow::Result<&mut TcpStream> {
        self.connection
            .as_mut()
            .filter(|(actual, _)| *actual == connection)
            .map(|(_, stream)| stream)
            .ok_or_else(|| anyhow::anyhow!("RTSP core requested an unknown TCP connection"))
    }
}

fn now() -> Time {
    Time {
        monotonic: Instant::now(),
        wall: SystemTime::now(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RtspVideoProbe {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub declared_fps: Option<f64>,
    pub frames_received: u32,
    pub keyframe_received: bool,
    pub elapsed: Duration,
}

pub fn probe_rtsp_login(
    rtsp_url: &str,
    username: &str,
    password: &str,
    timeout: Duration,
) -> anyhow::Result<()> {
    let mut url = Url::parse(rtsp_url)?;
    url.set_username("").ok();
    url.set_password(None).ok();
    let deadline = Instant::now() + timeout;
    let _driver = BlockingRtsp::describe_with_shutdown_and_deadline(
        url,
        Credentials {
            username: username.to_owned(),
            password: password.to_owned(),
        },
        Shutdown::new(),
        Some(deadline),
    )?;
    Ok(())
}

pub fn probe_rtsp_video(
    rtsp_url: &str,
    username: &str,
    password: &str,
    transport: RtspTransport,
    timeout: Duration,
) -> anyhow::Result<RtspVideoProbe> {
    let mut url = Url::parse(rtsp_url)?;
    url.set_username("").ok();
    url.set_password(None).ok();
    let started = Instant::now();
    let deadline = started + timeout;
    let mut driver = BlockingRtsp::describe_with_shutdown_and_deadline(
        url,
        Credentials {
            username: username.to_owned(),
            password: password.to_owned(),
        },
        Shutdown::new(),
        Some(deadline),
    )?;
    let video_stream = driver
        .streams()
        .iter()
        .position(|stream| matches!(stream.parameters(), Some(ParametersRef::Video(_))))
        .ok_or_else(|| anyhow::anyhow!("RTSP endpoint did not describe a video stream"))?;
    let (codec, width, height, declared_fps) = match driver.streams()[video_stream].parameters() {
        Some(ParametersRef::Video(parameters)) => {
            let codec = match parameters.codec_params() {
                VideoParametersCodec::H264 { .. } => "h264",
                VideoParametersCodec::H265 { .. } => "h265",
                VideoParametersCodec::Jpeg => "jpeg",
                _ => "unknown",
            }
            .to_owned();
            let (width, height) = parameters.pixel_dimensions();
            let declared_fps = parameters
                .frame_rate()
                .filter(|(numerator, _)| *numerator > 0)
                .map(|(numerator, denominator)| f64::from(denominator) / f64::from(numerator));
            (codec, width, height, declared_fps)
        }
        _ => unreachable!("selected RTSP stream must retain video parameters"),
    };
    driver.setup(video_stream, transport)?;
    driver.play()?;
    let shutdown = Shutdown::new();
    let mut frames_received = 0_u32;
    while let Some(item) = driver.next_item(&shutdown, Some(deadline))? {
        if let CodecItem::VideoFrame(frame) = item {
            frames_received = frames_received.saturating_add(1);
            if frame.is_random_access_point() {
                return Ok(RtspVideoProbe {
                    codec,
                    width,
                    height,
                    declared_fps,
                    frames_received,
                    keyframe_received: true,
                    elapsed: started.elapsed(),
                });
            }
        }
    }
    anyhow::bail!("RTSP endpoint ended before delivering a video keyframe")
}

pub fn capture_rtsp_jpeg_frame(
    rtsp_url: &str,
    username: &str,
    password: &str,
    transport: RtspTransport,
    deadline: Instant,
    shutdown: &Shutdown,
) -> anyhow::Result<Vec<u8>> {
    const MAX_ITEMS: usize = 16;
    const MAX_JPEG_BYTES: usize = 4 * 1024 * 1024;
    let mut url = Url::parse(rtsp_url)?;
    url.set_username("").ok();
    url.set_password(None).ok();
    let mut driver = BlockingRtsp::describe_with_options(
        url,
        Credentials {
            username: username.to_owned(),
            password: password.to_owned(),
        },
        shutdown.clone(),
        Some(deadline),
        retina::client::UnknownRtcpSsrcPolicy::DropPackets,
    )?;
    let jpeg_stream = driver
        .streams()
        .iter()
        .position(|stream| {
            matches!(stream.media(), "video" | "image")
                && stream.encoding_name().eq_ignore_ascii_case("jpeg")
        })
        .ok_or_else(|| anyhow::anyhow!("RTSP endpoint did not describe a JPEG stream"))?;
    driver.setup(jpeg_stream, transport)?;
    driver.play()?;
    for _ in 0..MAX_ITEMS {
        let Some(item) = driver.next_item(shutdown, Some(deadline))? else {
            break;
        };
        if let CodecItem::VideoFrame(frame) = item {
            let bytes = frame.into_data();
            anyhow::ensure!(
                !bytes.is_empty() && bytes.len() <= MAX_JPEG_BYTES,
                "RTSP JPEG frame size {} exceeds bounds",
                bytes.len()
            );
            crate::storage::events::jpeg_dimensions(&bytes)?;
            return Ok(bytes);
        }
    }
    anyhow::bail!("RTSP JPEG stream ended before delivering a valid JPEG frame")
}

#[derive(Debug, Clone)]
pub enum VendorTalkback {
    Hikvision { channel: u32 },
    Dahua { channel: u32 },
    Tapo(crate::tapo::talkback::TapoTalkbackRoute),
}

const INITIAL_STREAM_REPORT_WINDOW: Duration = Duration::from_secs(2);

const _: () = {
    assert!(INITIAL_STREAM_REPORT_WINDOW.as_secs() > 0);
    assert!(INITIAL_STREAM_REPORT_WINDOW.as_secs() < REPORT_INTERVAL.as_secs());
};

struct StreamReportSchedule {
    last_report: Instant,
    first_keyframe_at: Option<Instant>,
    initial_report_sent: bool,
}

impl StreamReportSchedule {
    const fn new(now: Instant) -> Self {
        Self {
            last_report: now,
            first_keyframe_at: None,
            initial_report_sent: false,
        }
    }

    const fn on_connected(&mut self, now: Instant) {
        self.last_report = now;
        self.first_keyframe_at = None;
        self.initial_report_sent = false;
    }

    const fn note_keyframe_if_first(
        &mut self,
        now: Instant,
        video_keyframes: u64,
        previous_video_keyframes: u64,
    ) -> bool {
        if self.initial_report_sent
            || self.first_keyframe_at.is_some()
            || video_keyframes <= previous_video_keyframes
        {
            return false;
        }
        self.first_keyframe_at = Some(now);
        true
    }

    fn is_due(&self, now: Instant, video_frames: u64, previous_video_frames: u64) -> bool {
        if now.saturating_duration_since(self.last_report) >= REPORT_INTERVAL {
            return true;
        }
        !self.initial_report_sent
            && video_frames > previous_video_frames
            && self.first_keyframe_at.is_some_and(|started| {
                now.saturating_duration_since(started) >= INITIAL_STREAM_REPORT_WINDOW
            })
    }

    const fn mark_reported(&mut self, now: Instant) {
        self.initial_report_sent = true;
        self.last_report = now;
    }
}

pub struct RtspLoop {
    pub(crate) timing_camera_id: Option<uuid::Uuid>,
    pub camera_ip: IpAddr,
    pub camera_name: Option<String>,
    pub camera_brand: Option<String>,
    pub camera_port: u16,
    pub http_port: u16,
    pub talkback: Option<VendorTalkback>,
    pub stream: StreamKind,
    pub rtsp_url: String,
    pub username: String,
    pub password: String,
    pub transport: RtspTransport,
    pub video_meta: VideoMeta,
    pub storage: Option<StorageHandle>,
    pub live: Option<Publisher>,
    pub health: HealthRegistry,
    pub tx: SyncSender<KeepPeekEvent>,
    pub shutdown: Shutdown,
}

impl RtspLoop {
    fn storage_label(&self) -> String {
        self.camera_name
            .clone()
            .unwrap_or_else(|| self.camera_ip.to_string())
    }

    pub fn run(self) {
        let camera_id = self
            .camera_name
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| self.camera_ip.to_string());
        let span = tracing::info_span!(
            "rtsp_session",
            camera_id = %camera_id,
            camera_ip = %self.camera_ip,
            stream = %self.stream,
            transport = ?self.transport,
        );
        let _guard = span.enter();
        let mut stats = IngressStats::new();
        let mut previous = stats.snapshot();
        let mut report_schedule = StreamReportSchedule::new(Instant::now());
        let mut video_timestamps = SessionTimestampNormalizer::new();
        let mut audio_timestamps = SessionTimestampNormalizer::new();

        while !self.shutdown.is_cancelled() {
            match self.run_stream(
                &mut stats,
                &mut previous,
                &mut report_schedule,
                &mut video_timestamps,
                &mut audio_timestamps,
            ) {
                Ok(()) => break,
                Err(error) => {
                    self.health
                        .events
                        .metadata_lost(self.camera_ip, self.stream);
                    stats.on_error();
                    let _ = self.tx.send(KeepPeekEvent::StreamError {
                        camera_ip: self.camera_ip,
                        stream: self.stream,
                        error: error.to_string(),
                    });
                    tracing::info!(
                        ip = %self.camera_ip,
                        stream = %self.stream,
                        error = %error,
                        "reconnecting RTSP stream",
                    );
                    if self.shutdown.wait_timeout(RECONNECT_DELAY) {
                        break;
                    }
                }
            }
        }
        self.health
            .events
            .metadata_lost(self.camera_ip, self.stream);
    }

    fn run_stream(
        &self,
        stats: &mut IngressStats,
        previous: &mut IngressSnapshot,
        report_schedule: &mut StreamReportSchedule,
        video_timestamps: &mut SessionTimestampNormalizer,
        audio_timestamps: &mut SessionTimestampNormalizer,
    ) -> anyhow::Result<()> {
        let mut url = Url::parse(&self.rtsp_url)?;
        url.set_username("").ok();
        url.set_password(None).ok();

        let (mut driver, active_url) = match self.try_describe(&url) {
            Ok(driver) => (driver, url.clone()),
            Err(error) if error.to_string().contains("Not Found") => {
                let url_string = url.as_str();
                if !url_string.contains("h265Preview") {
                    return Err(error);
                }
                let fallback = Url::parse(&url_string.replace("h265Preview", "h264Preview"))?;
                tracing::info!(
                    ip = %self.camera_ip,
                    stream = %self.stream,
                    url = %SafeUrl(&fallback),
                    "h265 not found, falling back to h264",
                );
                (self.try_describe(&fallback)?, fallback)
            }
            Err(error) => return Err(error),
        };

        let mut video_meta = self.video_meta.clone();
        if let Some(ParametersRef::Video(parameters)) = driver.streams()[0].parameters() {
            video_meta.encoding = match parameters.codec_params() {
                VideoParametersCodec::H264 { .. } => VideoEncoding::H264,
                VideoParametersCodec::H265 { .. } => VideoEncoding::H265,
                VideoParametersCodec::Jpeg => VideoEncoding::JPEG,
                _ => video_meta.encoding,
            };
            (video_meta.width, video_meta.height) = parameters.pixel_dimensions();
            if let Some((numerator, denominator)) = parameters.frame_rate()
                && numerator > 0
            {
                video_meta.framerate = f64::from(denominator) / f64::from(numerator);
            }
        }

        let audio_track =
            setup_described_tracks(&mut driver, self.transport, self.camera_ip, self.stream)?;
        let session = uuid::Uuid::new_v4();
        driver.play_reporting_failure(|tracks| {
            self.report_source_timing(tracks, session, "play_failed");
        })?;
        if let Some(storage) = &self.storage {
            storage.reset_event_recording(&self.camera_ip.to_string());
        }
        if let Some(live) = &self.live {
            live.reset_stream_timing(Source {
                camera_ip: self.camera_ip,
                stream: self.stream,
            });
        }
        video_timestamps.begin_session();
        audio_timestamps.begin_session();

        let _ = self.tx.send(KeepPeekEvent::StreamConnected {
            camera_ip: self.camera_ip,
            stream: self.stream,
        });
        tracing::info!(
            ip = %self.camera_ip,
            stream = %self.stream,
            url = %SafeUrl(&active_url),
            codec = %video_meta.encoding,
            width = video_meta.width,
            height = video_meta.height,
            fps = video_meta.framerate,
            transport = ?self.transport,
            has_audio = audio_track.is_some(),
            "rtsp connected",
        );

        stats.on_connect();
        report_schedule.on_connected(Instant::now());
        *previous = stats.snapshot();
        stats.set_stream_info(
            video_meta.encoding.clone(),
            video_meta.width,
            video_meta.height,
            video_meta.framerate,
        );
        let mut video_continuity = VideoContinuity::new();
        let mut source_epochs: Vec<_> = driver
            .streams()
            .iter()
            .map(|_| source_epoch(session))
            .collect();
        let mut video_watchdog = VideoProgressWatchdog::new(Instant::now());
        let mut reported_unsupported_recording_audio = false;
        let mut talkback = VendorTalkbackState::default();
        let talkback_source_id = self.camera_ip.to_string();
        let recording_identity = RecordingStreamIdentity::new(
            talkback_source_id.clone(),
            self.stream.to_string(),
            &self.storage_label(),
        );

        let result = loop {
            if self.shutdown.is_cancelled() {
                break Ok(());
            }
            self.drive_talkback(&mut talkback);
            let item = match driver.next_item_with_poll(
                &self.shutdown,
                Some(video_watchdog.next_deadline()),
                || {
                    self.drive_talkback(&mut talkback);
                    self.talkback_poll_interval(&talkback_source_id)
                },
            ) {
                Ok(Some(item)) => item,
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            };
            let item_now = Instant::now();
            'item: {
                match item {
                    CodecItem::VideoFrame(frame) => {
                        let loss = frame.loss();
                        let epoch = &mut source_epochs[frame.stream_id()];
                        if loss > 0 {
                            *epoch = source_epoch(session);
                        }
                        if loss > 0 {
                            stats.dropped_frames =
                                stats.dropped_frames.wrapping_add(u64::from(loss));
                        }
                        let is_keyframe = frame.is_random_access_point();
                        if !video_continuity.accepts(loss, is_keyframe) {
                            tracing::debug!(
                                loss,
                                is_keyframe,
                                awaiting_keyframe = video_continuity.awaiting_random_access,
                                "dropping RTSP video frame for continuity",
                            );
                            break 'item;
                        }
                        let received_at = item_now;
                        video_watchdog.note_accepted_frame(received_at, is_keyframe);
                        let packet_timestamp = frame.timestamp();
                        let timestamp = packet_timestamp.elapsed_duration();
                        let data = crate::buffer_pool::adopt_bytes(frame.into_data());
                        let data_len = data.len();
                        stats.on_video_frame(is_keyframe, data_len);
                        let frame_codec = match video_meta.encoding {
                            VideoEncoding::H264 => Some(VideoCodec::H264),
                            VideoEncoding::H265 => Some(VideoCodec::H265),
                            _ => None,
                        };
                        if let Some(codec) = frame_codec {
                            let timestamp =
                                timestamp.map(|timestamp| video_timestamps.normalize(timestamp));
                            if tracing::enabled!(tracing::Level::TRACE) {
                                tracing::trace!(
                                    ?codec,
                                    is_keyframe,
                                    bytes = data_len,
                                    rtp_loss = loss,
                                    pts = ?timestamp,
                                    "rtsp video frame",
                                );
                            }
                            if let Some(live) = &self.live {
                                live.publish(
                                    Source {
                                        camera_ip: self.camera_ip,
                                        stream: self.stream,
                                    },
                                    codec,
                                    is_keyframe,
                                    received_at,
                                    timestamp,
                                    data.clone(),
                                );
                            }
                            let frame = MediaFrame::Video(VideoFrame {
                                codec,
                                is_keyframe,
                                width: video_meta.width,
                                height: video_meta.height,
                                data,
                            });
                            if let Some(storage) = &self.storage {
                                storage.ingest_stream(
                                    recording_identity.clone(),
                                    RecordingFrame {
                                        source_rtp: Some(original_rtp_time(
                                            epoch,
                                            packet_timestamp,
                                        )),
                                        received_at,
                                        timestamp,
                                        frame,
                                    },
                                );
                            }
                        }
                    }
                    CodecItem::AudioFrame(frame) => {
                        let track_id = frame.stream_id();
                        if audio_track != Some(track_id) {
                            break 'item;
                        }
                        let Some(audio) = driver
                            .streams()
                            .get(track_id)
                            .and_then(ObservedAudio::from_track)
                        else {
                            break 'item;
                        };
                        let packet_timestamp = frame.packet_timestamp();
                        let epoch = &mut source_epochs[track_id];
                        if frame.loss() > 0 {
                            *epoch = source_epoch(session);
                        }
                        let timestamp = frame.timestamp().elapsed_duration();
                        let duration = frame.duration();
                        // Copy small audio payloads out so retained storage frames never pin a 64 KiB TCP slab.
                        let data = crate::buffer_pool::copy_bytes(frame.data());
                        let data_len = data.len();
                        stats.on_audio_frame(data_len);
                        if tracing::enabled!(tracing::Level::TRACE) {
                            tracing::trace!(
                                codec = %audio.storage_codec,
                                bytes = data_len,
                                ?duration,
                                pts = ?timestamp,
                                "rtsp audio frame",
                            );
                        }
                        let received_at = item_now;
                        if let Some(live) = &self.live {
                            live.publish_audio_with_config(
                                Source {
                                    camera_ip: self.camera_ip,
                                    stream: self.stream,
                                },
                                WebRtcAudioFrame {
                                    codec: audio.live_codec,
                                    sample_rate_hz: audio.sample_rate,
                                    channel_count: audio.channels,
                                    duration: Some(duration),
                                    timestamp,
                                    received_at,
                                    data: data.clone(),
                                },
                                audio.decoder_config,
                            );
                        }
                        if let Some(storage) = &self.storage {
                            let raw_aac_config = audio.recording_aac_config();
                            if audio.storage_codec == crate::storage::AudioCodec::Aac
                                && raw_aac_config.is_none()
                            {
                                if !reported_unsupported_recording_audio {
                                    tracing::warn!(stream = %self.stream, sample_rate = audio.sample_rate, channels = audio.channels,
                                    "RTSP AAC recording unavailable for this decoder configuration");
                                    reported_unsupported_recording_audio = true;
                                }
                                break 'item;
                            }
                            let timestamp =
                                timestamp.map(|timestamp| audio_timestamps.normalize(timestamp));
                            storage.ingest_stream(
                                recording_identity.clone(),
                                RecordingFrame {
                                    source_rtp: Some(original_rtp_time(epoch, packet_timestamp)),
                                    received_at,
                                    timestamp,
                                    frame: MediaFrame::Audio(AudioFrame {
                                        codec: audio.storage_codec,
                                        sample_rate: audio.sample_rate,
                                        raw_aac_config,
                                        duration,
                                        data,
                                    }),
                                },
                            );
                        }
                    }
                    CodecItem::MessageFrame(frame) => {
                        if let Some(ParametersRef::Message(parameters)) = driver
                            .streams()
                            .get(frame.stream_id())
                            .and_then(retina::client::Stream::parameters)
                        {
                            self.health.events.metadata(
                                self.camera_ip,
                                self.stream,
                                parameters.compression_type(),
                                frame.loss(),
                                frame.data(),
                                item_now,
                            );
                        }
                    }
                    CodecItem::Rtcp(_) => {}
                    _ => tracing::debug!("ignoring unsupported RTSP codec item"),
                }
            }
            self.report_if_due(
                stats,
                previous,
                report_schedule,
                driver.streams(),
                audio_track,
                session,
                item_now,
            );
            if let Some(reason) = video_watchdog.expired_reason(item_now) {
                break Err(anyhow::anyhow!(
                    "RTSP video stream made no media progress before its deadline ({reason})"
                ));
            }
        };
        talkback.close(self.camera_ip);
        self.report_source_timing(driver.streams(), session, "session_end");
        result
    }
}

const TALKBACK_RETRY_INITIAL: Duration = Duration::from_secs(1);
const TALKBACK_RETRY_MAX: Duration = Duration::from_secs(30);

const fn talkback_backoff_duration(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1);
    let secs = TALKBACK_RETRY_INITIAL
        .as_secs()
        .saturating_mul(1_u64 << shift);
    let max_secs = TALKBACK_RETRY_MAX.as_secs();
    if secs > max_secs {
        TALKBACK_RETRY_MAX
    } else {
        Duration::from_secs(secs)
    }
}

fn talkback_in_backoff(
    failed_route: Option<&TalkbackRoute>,
    retry_after: Option<Instant>,
    route: &TalkbackRoute,
    now: Instant,
) -> bool {
    failed_route.is_some_and(|failed| failed.matches(route))
        && retry_after.is_some_and(|until| now < until)
}

fn talkback_record_failure(
    live: &Publisher,
    source_id: &str,
    route: &TalkbackRoute,
    failed_route: &mut Option<TalkbackRoute>,
    retry_after: &mut Option<Instant>,
    consecutive_failures: &mut u32,
    now: Instant,
) {
    *consecutive_failures = consecutive_failures.saturating_add(1).min(6);
    let backoff = talkback_backoff_duration(*consecutive_failures);
    *failed_route = Some(route.clone());
    *retry_after = Some(now + backoff);
    live.fail_talkback_route(source_id, route);
}

struct TalkbackRetryState<'a> {
    failed_route: &'a mut Option<TalkbackRoute>,
    retry_after: &'a mut Option<Instant>,
    consecutive_failures: &'a mut u32,
}

enum TalkbackStep {
    Noop,
    Close,
    Send {
        close_previous: bool,
        route: TalkbackRoute,
        frame: WebRtcAudioFrame,
    },
}

fn prepare_talkback_frame(
    rtsp: &RtspLoop,
    live: &Publisher,
    source_id: &str,
    active_route: Option<&TalkbackRoute>,
    retry: TalkbackRetryState<'_>,
    now: Instant,
) -> TalkbackStep {
    if rtsp.stream != StreamKind::Main || !live.talkback_is_armed(source_id) {
        *retry.failed_route = None;
        *retry.retry_after = None;
        *retry.consecutive_failures = 0;
        return TalkbackStep::Close;
    }
    let close_previous =
        active_route.is_some_and(|route| !live.talkback_route_is_current(source_id, route));
    let retained_route = if close_previous { None } else { active_route };
    let Some((route, frame)) = live.take_routed_talkback_audio(source_id, retained_route) else {
        return if close_previous {
            TalkbackStep::Close
        } else {
            TalkbackStep::Noop
        };
    };
    if talkback_in_backoff(retry.failed_route.as_ref(), *retry.retry_after, &route, now) {
        return if close_previous {
            TalkbackStep::Close
        } else {
            TalkbackStep::Noop
        };
    }
    if !retry
        .failed_route
        .as_ref()
        .is_some_and(|failed| failed.matches(&route))
    {
        *retry.failed_route = None;
        *retry.retry_after = None;
        *retry.consecutive_failures = 0;
    }
    if frame.codec != WebRtcAudioCodec::PcmS16Le
        || frame.sample_rate_hz != 8_000
        || frame.channel_count != 1
    {
        talkback_record_failure(
            live,
            source_id,
            &route,
            retry.failed_route,
            retry.retry_after,
            retry.consecutive_failures,
            now,
        );
        return TalkbackStep::Close;
    }
    TalkbackStep::Send {
        close_previous,
        route,
        frame,
    }
}

#[derive(Default)]
enum VendorTalkbackState {
    #[default]
    Idle,
    Hikvision(Box<HikvisionTalkback>),
    Dahua(DahuaTalkback),
    Tapo(Box<TapoTalkback>),
}

impl VendorTalkbackState {
    fn close(&mut self, ip: IpAddr) {
        match self {
            Self::Idle => {}
            Self::Hikvision(state) => state.close(ip),
            Self::Dahua(state) => state.close(ip),
            Self::Tapo(state) => state.close(ip),
        }
    }

    fn drive(&mut self, rtsp: &RtspLoop, now: Instant) {
        match &rtsp.talkback {
            Some(VendorTalkback::Hikvision { .. }) => {
                if !matches!(self, Self::Hikvision(_)) {
                    self.close(rtsp.camera_ip);
                    *self = Self::Hikvision(Box::default());
                }
                if let Self::Hikvision(state) = self {
                    for _ in 0..TALKBACK_FRAMES_PER_TICK_MAX {
                        if !state.drive(rtsp, now) {
                            break;
                        }
                    }
                }
            }
            Some(VendorTalkback::Dahua { .. }) => {
                if !matches!(self, Self::Dahua(_)) {
                    self.close(rtsp.camera_ip);
                    *self = Self::Dahua(DahuaTalkback::default());
                }
                if let Self::Dahua(state) = self {
                    for _ in 0..TALKBACK_FRAMES_PER_TICK_MAX {
                        if !state.drive(rtsp, now) {
                            break;
                        }
                    }
                }
            }
            Some(VendorTalkback::Tapo(route)) => {
                let route = route.clone();
                if !matches!(self, Self::Tapo(_)) {
                    self.close(rtsp.camera_ip);
                    *self = Self::Tapo(Box::default());
                }
                if let Self::Tapo(state) = self {
                    for _ in 0..TALKBACK_FRAMES_PER_TICK_MAX {
                        if !state.drive(rtsp, &route, now) {
                            break;
                        }
                    }
                }
            }
            None => self.close(rtsp.camera_ip),
        }
    }
}

#[derive(Default)]
struct HikvisionTalkback {
    route: Option<TalkbackRoute>,
    // Field drop order invariant: drop `speaker` (close upload body) before `session` (`PUT .../close`).
    speaker: Option<IsapiSpeaker>,
    session: Option<IsapiTalk>,
    failed_route: Option<TalkbackRoute>,
    retry_after: Option<Instant>,
    consecutive_failures: u32,
}

impl Drop for HikvisionTalkback {
    fn drop(&mut self) {
        self.speaker.take();
        self.session.take();
    }
}

impl HikvisionTalkback {
    fn close(&mut self, ip: IpAddr) {
        if self.speaker.is_some() || self.session.is_some() {
            tracing::debug!(%ip, "closing Hikvision talkback speaker");
        }
        self.route.take();
        self.speaker.take();
        self.session.take();
    }

    fn reset_failure(&mut self) {
        self.failed_route = None;
        self.retry_after = None;
        self.consecutive_failures = 0;
    }

    #[cfg(test)]
    fn in_backoff(&self, route: &TalkbackRoute, now: Instant) -> bool {
        talkback_in_backoff(self.failed_route.as_ref(), self.retry_after, route, now)
    }

    fn record_failure(
        &mut self,
        rtsp: &RtspLoop,
        live: &Publisher,
        source_id: &str,
        route: &TalkbackRoute,
        now: Instant,
    ) {
        self.close(rtsp.camera_ip);
        talkback_record_failure(
            live,
            source_id,
            route,
            &mut self.failed_route,
            &mut self.retry_after,
            &mut self.consecutive_failures,
            now,
        );
    }

    fn drive(&mut self, rtsp: &RtspLoop, now: Instant) -> bool {
        let Some(live) = &rtsp.live else {
            return false;
        };
        let source_id = rtsp.camera_ip.to_string();
        let active_route = self.route.clone();
        let (route, frame) = match prepare_talkback_frame(
            rtsp,
            live,
            &source_id,
            active_route.as_ref(),
            TalkbackRetryState {
                failed_route: &mut self.failed_route,
                retry_after: &mut self.retry_after,
                consecutive_failures: &mut self.consecutive_failures,
            },
            now,
        ) {
            TalkbackStep::Noop => return false,
            TalkbackStep::Close => {
                self.close(rtsp.camera_ip);
                return false;
            }
            TalkbackStep::Send {
                close_previous,
                route,
                frame,
            } => {
                if close_previous {
                    self.close(rtsp.camera_ip);
                }
                (route, frame)
            }
        };
        if self.speaker.is_none()
            && !rtsp.open_hikvision_speaker(&mut self.session, &mut self.speaker)
        {
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.route = Some(route.clone());
        if !rtsp.send_hikvision_talkback_frame(&mut self.session, &mut self.speaker, &frame) {
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.reset_failure();
        true
    }
}

#[derive(Default)]
struct DahuaTalkback {
    route: Option<TalkbackRoute>,
    speaker: Option<::dahua::blocking::Speaker>,
    failed_route: Option<TalkbackRoute>,
    retry_after: Option<Instant>,
    consecutive_failures: u32,
}

impl Drop for DahuaTalkback {
    fn drop(&mut self) {
        if let Some(speaker) = self.speaker.take() {
            let _ = speaker.close();
        }
    }
}

impl DahuaTalkback {
    fn close(&mut self, ip: IpAddr) {
        if let Some(speaker) = self.speaker.take() {
            tracing::debug!(%ip, "closing Dahua talkback speaker");
            let _ = speaker.close();
        }
        self.route.take();
    }

    fn reset_failure(&mut self) {
        self.failed_route = None;
        self.retry_after = None;
        self.consecutive_failures = 0;
    }

    #[cfg(test)]
    fn in_backoff(&self, route: &TalkbackRoute, now: Instant) -> bool {
        talkback_in_backoff(self.failed_route.as_ref(), self.retry_after, route, now)
    }

    fn record_failure(
        &mut self,
        rtsp: &RtspLoop,
        live: &Publisher,
        source_id: &str,
        route: &TalkbackRoute,
        now: Instant,
    ) {
        self.close(rtsp.camera_ip);
        talkback_record_failure(
            live,
            source_id,
            route,
            &mut self.failed_route,
            &mut self.retry_after,
            &mut self.consecutive_failures,
            now,
        );
    }

    fn drive(&mut self, rtsp: &RtspLoop, now: Instant) -> bool {
        let Some(live) = &rtsp.live else {
            return false;
        };
        let source_id = rtsp.camera_ip.to_string();
        let active_route = self.route.clone();
        let (route, frame) = match prepare_talkback_frame(
            rtsp,
            live,
            &source_id,
            active_route.as_ref(),
            TalkbackRetryState {
                failed_route: &mut self.failed_route,
                retry_after: &mut self.retry_after,
                consecutive_failures: &mut self.consecutive_failures,
            },
            now,
        ) {
            TalkbackStep::Noop => return false,
            TalkbackStep::Close => {
                self.close(rtsp.camera_ip);
                return false;
            }
            TalkbackStep::Send {
                close_previous,
                route,
                frame,
            } => {
                if close_previous {
                    self.close(rtsp.camera_ip);
                }
                (route, frame)
            }
        };
        if self.speaker.is_none() && !rtsp.open_dahua_speaker(&mut self.speaker) {
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.route = Some(route.clone());
        if !rtsp.send_dahua_talkback_frame(&mut self.speaker, &frame) {
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.reset_failure();
        true
    }
}

#[derive(Default)]
struct TapoTalkback {
    route: Option<TalkbackRoute>,
    session: Option<crate::tapo::talkback::TapoTalkbackSession>,
    failed_route: Option<TalkbackRoute>,
    retry_after: Option<Instant>,
    consecutive_failures: u32,
}

impl Drop for TapoTalkback {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.close();
        }
    }
}

impl TapoTalkback {
    fn close(&mut self, ip: IpAddr) {
        if let Some(session) = self.session.take() {
            tracing::debug!(%ip, "closing Tapo talkback session");
            session.close();
        }
        self.route.take();
    }

    fn reset_failure(&mut self) {
        self.failed_route = None;
        self.retry_after = None;
        self.consecutive_failures = 0;
    }

    fn record_failure(
        &mut self,
        rtsp: &RtspLoop,
        live: &Publisher,
        source_id: &str,
        route: &TalkbackRoute,
        now: Instant,
    ) {
        self.close(rtsp.camera_ip);
        talkback_record_failure(
            live,
            source_id,
            route,
            &mut self.failed_route,
            &mut self.retry_after,
            &mut self.consecutive_failures,
            now,
        );
    }

    fn drive(
        &mut self,
        rtsp: &RtspLoop,
        tapo_route: &crate::tapo::talkback::TapoTalkbackRoute,
        now: Instant,
    ) -> bool {
        let Some(live) = &rtsp.live else {
            return false;
        };
        let source_id = rtsp.camera_ip.to_string();
        let active_route = self.route.clone();
        let (route, frame) = match prepare_talkback_frame(
            rtsp,
            live,
            &source_id,
            active_route.as_ref(),
            TalkbackRetryState {
                failed_route: &mut self.failed_route,
                retry_after: &mut self.retry_after,
                consecutive_failures: &mut self.consecutive_failures,
            },
            now,
        ) {
            TalkbackStep::Noop => return false,
            TalkbackStep::Close => {
                self.close(rtsp.camera_ip);
                return false;
            }
            TalkbackStep::Send {
                close_previous,
                route,
                frame,
            } => {
                if close_previous {
                    self.close(rtsp.camera_ip);
                }
                (route, frame)
            }
        };
        if self.session.is_none() && !self.open_session(rtsp, tapo_route) {
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.route = Some(route.clone());
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        if let Err(err) = session.send_pcm_s16le_8k(&frame.data) {
            tracing::warn!(ip = %rtsp.camera_ip, error = %err, "Tapo talkback upload failed");
            self.record_failure(rtsp, live, &source_id, &route, now);
            return false;
        }
        self.reset_failure();
        true
    }

    fn open_session(
        &mut self,
        rtsp: &RtspLoop,
        tapo_route: &crate::tapo::talkback::TapoTalkbackRoute,
    ) -> bool {
        match crate::tapo::talkback::TapoTalkbackSession::open(
            rtsp.camera_ip,
            tapo_route,
            &rtsp.shutdown,
        ) {
            Ok(session) => {
                tracing::debug!(
                    ip = %rtsp.camera_ip,
                    port = tapo_route.media_port,
                    session_id = ?session.session_id(),
                    "opened Tapo TCP 8800 talkback session"
                );
                self.session = Some(session);
                true
            }
            Err(err) if crate::tapo::talkback::is_talkback_busy(&err) => {
                tracing::warn!(
                    ip = %rtsp.camera_ip,
                    port = tapo_route.media_port,
                    "Tapo talkback audio slot is busy"
                );
                false
            }
            Err(err) => {
                tracing::warn!(
                    ip = %rtsp.camera_ip,
                    port = tapo_route.media_port,
                    error = %err,
                    "unable to open Tapo TCP 8800 talkback session"
                );
                false
            }
        }
    }
}

impl RtspLoop {
    fn drive_talkback(&self, talkback: &mut VendorTalkbackState) {
        talkback.drive(self, Instant::now());
    }

    fn talkback_poll_interval(&self, source_id: &str) -> Duration {
        if self.stream == StreamKind::Main
            && self.talkback.is_some()
            && self
                .live
                .as_ref()
                .is_some_and(|live| live.talkback_is_armed(source_id))
        {
            TALKBACK_POLL_INTERVAL
        } else {
            SOCKET_POLL_INTERVAL
        }
    }

    fn open_hikvision_speaker(
        &self,
        session: &mut Option<IsapiTalk>,
        speaker: &mut Option<IsapiSpeaker>,
    ) -> bool {
        let Some(VendorTalkback::Hikvision {
            channel: video_channel,
        }) = self.talkback
        else {
            return false;
        };
        let origin = format!("http://{}:{}", self.camera_ip, self.http_port);
        let credentials = IsapiCredentials::new(self.username.clone(), self.password.clone());
        let mut client = match IsapiClient::builder(origin, credentials)
            .cancelled({
                let shutdown = self.shutdown.clone();
                move || shutdown.is_cancelled()
            })
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(ip = %self.camera_ip, %error, "unable to build Hikvision talkback client");
                return false;
            }
        };
        let audio_channel = match ::isapi::management::AudioChannel::list()
            .and_then(|query| client.query(&query))
        {
            Ok(channels) => {
                let Some(selected) =
                    crate::isapi::select_talkback_channel(&channels, video_channel)
                else {
                    tracing::debug!(
                        ip = %self.camera_ip,
                        video_channel,
                        "no openable Hikvision TwoWayAudioChannel associated with video channel"
                    );
                    return false;
                };
                selected
            }
            Err(_) => video_channel,
        };
        let mut audio = match client.open_audio(audio_channel, Duration::from_secs(300)) {
            Ok(audio) => audio,
            Err(error) => {
                tracing::warn!(ip = %self.camera_ip, audio_channel, %error, "unable to open Hikvision talkback audio");
                return false;
            }
        };
        match audio.speaker() {
            Ok(opened) => {
                tracing::debug!(
                    ip = %self.camera_ip,
                    audio_channel,
                    codec = ?opened.codec(),
                    "opened Hikvision talkback speaker"
                );
                *session = Some(audio);
                *speaker = Some(opened);
                true
            }
            Err(error) => {
                tracing::warn!(ip = %self.camera_ip, audio_channel, %error, "Hikvision speaker is unavailable");
                false
            }
        }
    }

    fn send_hikvision_talkback_frame(
        &self,
        session: &mut Option<IsapiTalk>,
        speaker: &mut Option<IsapiSpeaker>,
        frame: &WebRtcAudioFrame,
    ) -> bool {
        let Some(speaker_ref) = speaker.as_mut() else {
            return false;
        };
        let codec = match speaker_ref.codec() {
            IsapiAudioCodec::G711Alaw => WebRtcAudioCodec::G711Alaw,
            IsapiAudioCodec::G711Ulaw => WebRtcAudioCodec::G711Ulaw,
            _ => return false,
        };
        let Some(encoded) = encode_g711(codec, &frame.data) else {
            return false;
        };
        let mut send_failed = false;
        for chunk in encoded.chunks(1_600) {
            if let Err(error) = speaker_ref.send(chunk) {
                tracing::warn!(ip = %self.camera_ip, %error, "Hikvision talkback speaker send failed");
                send_failed = true;
                break;
            }
        }
        if send_failed {
            speaker.take();
            session.take();
            false
        } else {
            if tracing::enabled!(tracing::Level::TRACE) {
                tracing::trace!(
                    pcm_bytes = frame.data.len(),
                    encoded_bytes = encoded.len(),
                    "sent Hikvision talkback audio frame"
                );
            }
            true
        }
    }

    fn open_dahua_speaker(&self, speaker: &mut Option<::dahua::blocking::Speaker>) -> bool {
        let Some(VendorTalkback::Dahua { channel }) = self.talkback else {
            return false;
        };
        let Ok(channel) = ::dahua::Channel::new(channel) else {
            return false;
        };
        let origin = format!("http://{}:{}", self.camera_ip, self.http_port);
        let credentials = ::dahua::Credentials::new(self.username.clone(), self.password.clone());
        let mut client = match ::dahua::blocking::Client::builder(origin, credentials)
            .cancelled({
                let shutdown = self.shutdown.clone();
                move || shutdown.is_cancelled()
            })
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(ip = %self.camera_ip, %error, "unable to build Dahua talkback client");
                return false;
            }
        };
        let output_caps = match client.audio_output_caps() {
            Ok(caps) => caps,
            Err(error) => {
                tracing::warn!(
                    ip = %self.camera_ip,
                    %error,
                    "unable to query Dahua audio output capabilities"
                );
                return false;
            }
        };
        let encode_config = client.encode_config().ok();
        let Some(selection) =
            crate::dahua::select_talkback_8k(&output_caps, encode_config.as_ref(), channel)
        else {
            tracing::debug!(
                ip = %self.camera_ip,
                channel = channel.one_based(),
                "Dahua 8 kHz talkback is unsupported on this channel"
            );
            return false;
        };
        match client.open_speaker(selection, Duration::from_secs(300)) {
            Ok(opened) => {
                tracing::debug!(
                    ip = %self.camera_ip,
                    channel = channel.one_based(),
                    codec = ?opened.codec(),
                    "opened Dahua talkback speaker"
                );
                *speaker = Some(opened);
                true
            }
            Err(error) => {
                tracing::warn!(
                    ip = %self.camera_ip,
                    channel = channel.one_based(),
                    %error,
                    "unable to open Dahua talkback speaker"
                );
                false
            }
        }
    }

    fn send_dahua_talkback_frame(
        &self,
        speaker: &mut Option<::dahua::blocking::Speaker>,
        frame: &WebRtcAudioFrame,
    ) -> bool {
        let Some(speaker_ref) = speaker.as_mut() else {
            return false;
        };
        if frame.sample_rate_hz != speaker_ref.selection().sample_rate_hz {
            tracing::warn!(
                ip = %self.camera_ip,
                expected_hz = speaker_ref.selection().sample_rate_hz,
                got_hz = frame.sample_rate_hz,
                "Dahua talkback frame sample rate mismatch"
            );
            speaker.take();
            return false;
        }
        let codec = match speaker_ref.codec() {
            ::dahua::audio::G711Codec::Pcma => WebRtcAudioCodec::G711Alaw,
            ::dahua::audio::G711Codec::Pcmu => WebRtcAudioCodec::G711Ulaw,
        };
        let Some(encoded) = encode_g711(codec, &frame.data) else {
            return false;
        };
        let mut send_failed = false;
        for chunk in encoded.chunks(::dahua::audio::AUDIO_FRAME_BYTES_MAX) {
            if let Err(error) = speaker_ref.send(chunk) {
                tracing::warn!(ip = %self.camera_ip, %error, "Dahua talkback speaker send failed");
                send_failed = true;
                break;
            }
        }
        if send_failed {
            speaker.take();
            false
        } else {
            if tracing::enabled!(tracing::Level::TRACE) {
                tracing::trace!(
                    pcm_bytes = frame.data.len(),
                    encoded_bytes = encoded.len(),
                    "sent Dahua talkback audio frame"
                );
            }
            true
        }
    }

    fn try_describe(&self, url: &Url) -> anyhow::Result<BlockingRtsp> {
        let is_tapo = self.camera_brand.as_deref().is_some_and(|brand| {
            let lower = brand.to_ascii_lowercase();
            lower.contains("tp-link") || lower.contains("tapo")
        });
        let rtcp_policy = if is_tapo {
            retina::client::UnknownRtcpSsrcPolicy::DropPackets
        } else {
            retina::client::UnknownRtcpSsrcPolicy::Default
        };
        BlockingRtsp::describe_with_options(
            url.clone(),
            Credentials {
                username: self.username.clone(),
                password: self.password.clone(),
            },
            self.shutdown.clone(),
            None,
            rtcp_policy,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "reporting helper passes per-stream telemetry state directly"
    )]
    fn report_if_due(
        &self,
        stats: &mut IngressStats,
        previous: &mut IngressSnapshot,
        report_schedule: &mut StreamReportSchedule,
        tracks: &[retina::client::Stream],
        audio_track: Option<usize>,
        session: uuid::Uuid,
        now: Instant,
    ) {
        if report_schedule.note_keyframe_if_first(
            now,
            stats.video_keyframes,
            previous.video_keyframes,
        ) {
            *previous = stats.snapshot();
        }
        if !report_schedule.is_due(now, stats.video_frames, previous.video_frames) {
            return;
        }
        report_schedule.mark_reported(now);
        let snapshot = stats.snapshot();
        let rates = snapshot.rates_since(previous);
        if let Some(timing) = super::timing::SourceTiming::periodic_from_tracks(tracks) {
            timing.emit(self.timing_camera_id, self.stream, session, "periodic");
        }
        let mut streams = vec![video_report(
            self.stream,
            &snapshot,
            &rates,
            stats.codec.as_ref(),
            stats.width,
            stats.height,
            stats.expected_fps,
        )];
        if let Some(audio) = audio_report(
            &snapshot,
            &rates,
            audio_track
                .and_then(|index| tracks.get(index))
                .and_then(ObservedAudio::from_track)
                .map(|audio| audio.storage_codec.to_string())
                .as_deref(),
        ) {
            streams.push(audio);
        }
        let report = CameraReport {
            ip: self.camera_ip,
            name: self.camera_name.clone(),
            brand: self.camera_brand.clone(),
            port: self.camera_port,
            streams,
        };
        log_camera_report(&report);
        self.health.publish_from(report, self.stream);
        *previous = snapshot;
    }

    fn report_source_timing(
        &self,
        tracks: &[retina::client::Stream],
        session: uuid::Uuid,
        phase: &'static str,
    ) {
        if let Some(timing) = super::timing::SourceTiming::from_tracks(tracks) {
            timing.emit(self.timing_camera_id, self.stream, session, phase);
        }
    }
}

fn setup_described_tracks(
    driver: &mut BlockingRtsp,
    transport: RtspTransport,
    camera_ip: IpAddr,
    stream_kind: StreamKind,
) -> anyhow::Result<Option<usize>> {
    driver.setup(0, transport)?;
    for (index, stream) in driver.streams().iter().enumerate() {
        tracing::debug!(
            ip = %camera_ip,
            stream = %stream_kind,
            track = index,
            params = ?stream.parameters(),
            "rtsp track",
        );
    }
    let mut audio_track = ObservedAudio::from_track(&driver.streams()[0]).map(|_| 0);
    for index in 1..driver.streams().len() {
        let stream = &driver.streams()[index];
        let is_audio = stream.media().eq_ignore_ascii_case("audio");
        if is_audio && (audio_track.is_some() || ObservedAudio::from_track(stream).is_none()) {
            continue;
        }
        match driver.setup(index, transport) {
            Ok(()) if is_audio => audio_track = Some(index),
            Ok(()) => {}
            Err(error) => {
                tracing::debug!(
                    ip = %camera_ip,
                    stream = %stream_kind,
                    track = index,
                    %error,
                    "skipping RTSP track",
                );
            }
        }
    }
    tracing::debug!(
        ip = %camera_ip,
        stream = %stream_kind,
        tracks = driver.streams().len(),
        ?transport,
        ?audio_track,
        "configured RTSP tracks",
    );
    Ok(audio_track)
}

#[cfg(test)]
mod tests {
    mod audio;

    use super::{
        BlockingRtsp, Publisher, RtspTransport, StreamKind, VideoContinuity, VideoEncoding,
        VideoMeta, probe_rtsp_video, setup_described_tracks,
    };
    use crate::shutdown::Shutdown;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use bytes::Bytes;
    use mp4::{
        AvcConfig, HevcConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer, TrackConfig, TrackType,
    };
    use retina::{client::Credentials, codec::CodecItem, server::RtspServer};
    use std::{
        fs::{self, File},
        net::TcpListener,
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };
    use url::Url;

    static NEXT_TEST_FILE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn video_continuity_waits_for_random_access_after_loss() {
        let mut continuity = VideoContinuity::new();

        assert!(continuity.accepts(0, false));
        assert!(!continuity.accepts(1, false));
        assert!(!continuity.accepts(0, false));
        assert!(continuity.accepts(0, true));
        assert!(continuity.accepts(0, false));
    }

    #[test]
    fn video_continuity_rejects_lossy_random_access_frame() {
        let mut continuity = VideoContinuity::new();

        assert!(!continuity.accepts(1, true));
        assert!(!continuity.accepts(0, false));
        assert!(continuity.accepts(0, true));
    }

    #[test]
    fn blocking_client_describe_observes_shutdown_while_camera_is_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (_socket, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        let shutdown = Shutdown::new();
        let client_shutdown = shutdown.clone();
        let client = std::thread::spawn(move || {
            BlockingRtsp::describe_with_shutdown(
                Url::parse(&format!("rtsp://{address}/silent")).unwrap(),
                Credentials {
                    username: "operator".to_owned(),
                    password: "swordfish".to_owned(),
                },
                client_shutdown,
            )
        });
        accepted_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let started = Instant::now();
        shutdown.cancel();
        let error = match client.join().unwrap() {
            Ok(_) => panic!("RTSP describe completed while the camera was silent"),
            Err(error) => error,
        };
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(error.to_string().contains("cancelled"));

        release_tx.send(()).unwrap();
        server.join().unwrap();
    }

    struct TemporaryMp4(PathBuf);

    impl TemporaryMp4 {
        fn h264(width: u16, height: u16) -> Self {
            let path = std::env::temp_dir().join(format!(
                "keeppeek-fake-rtsp-{}-{}.mp4",
                std::process::id(),
                NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed),
            ));
            let mut writer = Mp4Writer::write_start(
                File::create(&path).unwrap(),
                &Mp4Config {
                    major_brand: "isom".parse().unwrap(),
                    minor_version: 512,
                    compatible_brands: vec![
                        "isom".parse().unwrap(),
                        "iso2".parse().unwrap(),
                        "avc1".parse().unwrap(),
                        "mp41".parse().unwrap(),
                    ],
                    timescale: 90_000,
                },
            )
            .unwrap();
            writer
                .add_track(&TrackConfig {
                    track_type: TrackType::Video,
                    timescale: 90_000,
                    language: "und".to_string(),
                    media_conf: MediaConfig::AvcConfig(AvcConfig {
                        width,
                        height,
                        seq_param_set: STANDARD
                            .decode("Z00AKZpkA8ARPyzUBAQFAAADA+gAAOpgBA==")
                            .unwrap(),
                        pic_param_set: STANDARD.decode("aO48gA==").unwrap(),
                    }),
                })
                .unwrap();
            let mut fragmented_sample = Vec::with_capacity(2_005);
            fragmented_sample.extend_from_slice(&2_001_u32.to_be_bytes());
            fragmented_sample.push(0x41);
            fragmented_sample.extend(vec![0x55; 2_000]);
            for (start_time, is_sync, bytes) in [
                (
                    0,
                    true,
                    Bytes::from_static(&[0x00, 0x00, 0x00, 0x04, 0x65, 0x88, 0x84, 0x21]),
                ),
                (3_000, false, Bytes::from(fragmented_sample)),
            ] {
                writer
                    .write_sample(
                        1,
                        &Mp4Sample {
                            start_time,
                            duration: 3_000,
                            rendering_offset: 0,
                            is_sync,
                            bytes,
                        },
                    )
                    .unwrap();
            }
            writer.write_end().unwrap();
            Self(path)
        }

        fn h265(width: u16, height: u16) -> Self {
            let path = std::env::temp_dir().join(format!(
                "keeppeek-fake-rtsp-{}-{}.mp4",
                std::process::id(),
                NEXT_TEST_FILE.fetch_add(1, Ordering::Relaxed),
            ));
            let mut writer = Mp4Writer::write_start(
                File::create(&path).unwrap(),
                &Mp4Config {
                    major_brand: "isom".parse().unwrap(),
                    minor_version: 512,
                    compatible_brands: vec![
                        "isom".parse().unwrap(),
                        "iso6".parse().unwrap(),
                        "hev1".parse().unwrap(),
                        "mp41".parse().unwrap(),
                    ],
                    timescale: 90_000,
                },
            )
            .unwrap();
            writer
                .add_track(&TrackConfig {
                    track_type: TrackType::Video,
                    timescale: 90_000,
                    language: "und".to_string(),
                    media_conf: MediaConfig::HevcConfig(HevcConfig {
                        width,
                        height,
                        vps: STANDARD
                            .decode("QAEMAf//AWAAAAMAsAAAAwAAAwBarAwAAAMABAAAAwAyqA==")
                            .unwrap(),
                        sps: STANDARD
                            .decode("QgEBAWAAAAMAsAAAAwAAAwBaoAWCAeFja5JFL83BQYFBAAADAAEAAAMADKE=")
                            .unwrap(),
                        pps: STANDARD.decode("RAHA8saNA7NA").unwrap(),
                        decoder_config: Vec::new(),
                    }),
                })
                .unwrap();
            let mut fragmented_sample = Vec::with_capacity(2_006);
            fragmented_sample.extend_from_slice(&2_002_u32.to_be_bytes());
            fragmented_sample.extend_from_slice(&[0x02, 0x01]);
            fragmented_sample.extend(vec![0x55; 2_000]);
            for (start_time, is_sync, bytes) in [
                (
                    0,
                    true,
                    Bytes::from_static(&[0x00, 0x00, 0x00, 0x05, 0x26, 0x01, b'i', b'd', b'r']),
                ),
                (3_000, false, Bytes::from(fragmented_sample)),
            ] {
                writer
                    .write_sample(
                        1,
                        &Mp4Sample {
                            start_time,
                            duration: 3_000,
                            rendering_offset: 0,
                            is_sync,
                            bytes,
                        },
                    )
                    .unwrap();
            }
            writer.write_end().unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TemporaryMp4 {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn coalesced_play_and_failed_first_payload_report_the_accepted_rtp_header() {
        use std::io::{BufRead, BufReader, Write};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = Url::parse(&format!("rtsp://{address}/camera/")).unwrap();
        let server = std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = BufReader::new(tcp.try_clone().unwrap());
            for method in ["DESCRIBE", "SETUP", "PLAY"] {
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                assert!(line.starts_with(method), "{line}");
                let mut seq = String::new();
                loop {
                    line.clear();
                    assert_ne!(input.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("cseq")
                    {
                        seq = value.trim().to_owned();
                    }
                }
                let mut data = format!("RTSP/1.0 200 OK\r\nCSeq: {seq}\r\n").into_bytes();
                match method {
                    "DESCRIBE"=>{
                        let sdp="v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=clock\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";
                        data.extend_from_slice(format!("Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",sdp.len()).as_bytes());
                    }
                    "SETUP"=>data.extend_from_slice(b"Session: clock\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=00000009\r\n\r\n"),
                    _=>{
                        data.extend_from_slice(format!("Session: clock\r\nRTP-Info: url=rtsp://{address}/camera/track1;seq=1;rtptime=12345\r\n\r\n").as_bytes());
                        // One complete RTP header followed by an incomplete H.264 aggregation unit.
                        data.extend_from_slice(&[b'$',0,0,14,0x80,0xe0,0,1,0,0,0x30,0x39,0,0,0,9,24,1]);
                    }
                }
                tcp.write_all(&data).unwrap();
            }
        });
        let mut client = BlockingRtsp::describe(
            url,
            Credentials {
                username: "operator".into(),
                password: "test".into(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Tcp).unwrap();
        let mut reported = None;
        let result = client.play_reporting_failure(|tracks| reported = tracks[0].rtp_clock());
        assert!(
            result.is_err(),
            "damaged initial video must fail during PLAY"
        );
        let evidence = reported.expect("accepted packet evidence at failed PLAY");
        assert_eq!(evidence.packets, 1);
        assert_eq!(evidence.clock.first.timestamp(), 12345);
        server.join().unwrap();
    }

    fn serve_keepalive_handshake(
        input: &mut std::io::BufReader<std::net::TcpStream>,
        writer: &std::sync::Mutex<std::net::TcpStream>,
        address: std::net::SocketAddr,
    ) {
        use std::io::{BufRead, Write};

        for method in ["DESCRIBE", "SETUP", "PLAY"] {
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert!(line.starts_with(method), "{line}");
            let mut seq = String::new();
            loop {
                line.clear();
                assert_ne!(input.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("cseq")
                {
                    seq = value.trim().to_owned();
                }
            }
            let mut data = format!("RTSP/1.0 200 OK\r\nCSeq: {seq}\r\n").into_bytes();
            match method {
                "DESCRIBE" => {
                    let sdp = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=clock\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";
                    data.extend_from_slice(
                        format!(
                            "Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
                            sdp.len()
                        )
                        .as_bytes(),
                    );
                }
                "SETUP" => data.extend_from_slice(
                    b"Session: keepalive-session;timeout=2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=00000009\r\n\r\n",
                ),
                _ => data.extend_from_slice(
                    format!("Session: keepalive-session\r\nRTP-Info: url=rtsp://{address}/camera/track1;seq=1;rtptime=12345\r\n\r\n").as_bytes(),
                ),
            }
            writer.lock().unwrap().write_all(&data).unwrap();
        }
    }

    fn serve_keepalive_options_loop(
        input: &mut std::io::BufReader<std::net::TcpStream>,
        writer: &std::sync::Mutex<std::net::TcpStream>,
        saw_options: &std::sync::atomic::AtomicBool,
        stop: &std::sync::atomic::AtomicBool,
    ) {
        use std::io::{BufRead, Write};

        loop {
            let mut line = String::new();
            match input.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) if line.starts_with("OPTIONS ") => {
                    let mut seq = String::new();
                    let mut has_session = false;
                    loop {
                        line.clear();
                        if input.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = line.split_once(':') {
                            if name.eq_ignore_ascii_case("cseq") {
                                seq = value.trim().to_owned();
                            } else if name.eq_ignore_ascii_case("session")
                                && value.trim() == "keepalive-session"
                            {
                                has_session = true;
                            }
                        }
                    }
                    let resp = format!(
                        "RTSP/1.0 200 OK\r\nCSeq: {seq}\r\nSession: keepalive-session\r\n\r\n"
                    );
                    if writer.lock().unwrap().write_all(resp.as_bytes()).is_ok() && has_session {
                        saw_options.store(true, Ordering::Release);
                    }
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn spawn_keepalive_rtsp_server(
        listener: TcpListener,
        address: std::net::SocketAddr,
        saw_options: std::sync::Arc<std::sync::atomic::AtomicBool>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<()> {
        use std::io::{BufReader, Write};
        use std::sync::{Arc, Mutex};

        std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = BufReader::new(tcp.try_clone().unwrap());
            let writer = Arc::new(Mutex::new(tcp));
            serve_keepalive_handshake(&mut input, &writer, address);

            let rtp_writer = Arc::clone(&writer);
            let rtp_stop = Arc::clone(&stop);
            let rtp_sender = std::thread::spawn(move || {
                let mut seq: u16 = 1;
                let mut timestamp: u32 = 12_345;
                while !rtp_stop.load(Ordering::Acquire) {
                    let mut frame = vec![b'$', 0, 0, 16, 0x80, 0xe0];
                    frame.extend_from_slice(&seq.to_be_bytes());
                    frame.extend_from_slice(&timestamp.to_be_bytes());
                    frame.extend_from_slice(&9_u32.to_be_bytes());
                    frame.extend_from_slice(&[0x65, 0x88, 0x84, 0x21]);
                    if rtp_writer.lock().unwrap().write_all(&frame).is_err() {
                        break;
                    }
                    seq = seq.wrapping_add(1);
                    timestamp = timestamp.wrapping_add(3_000);
                    std::thread::sleep(Duration::from_millis(40));
                }
            });

            serve_keepalive_options_loop(&mut input, &writer, &saw_options, &stop);
            rtp_sender.join().unwrap();
        })
    }

    #[test]
    fn rtsp_blocking_sends_options_keepalive_during_active_tcp_stream() {
        use std::sync::{Arc, atomic::AtomicBool};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let url = Url::parse(&format!("rtsp://{address}/camera/")).unwrap();
        let saw_options = Arc::new(AtomicBool::new(false));
        let stop_server = Arc::new(AtomicBool::new(false));
        let server = spawn_keepalive_rtsp_server(
            listener,
            address,
            Arc::clone(&saw_options),
            Arc::clone(&stop_server),
        );

        let mut client = BlockingRtsp::describe(
            url,
            Credentials {
                username: "operator".into(),
                password: "test".into(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Tcp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frame_count = 0usize;
        let mut stream_error = None;
        while Instant::now() < deadline {
            match client.next_item(&shutdown, Some(deadline)) {
                Ok(Some(CodecItem::VideoFrame(_))) => {
                    frame_count += 1;
                    if frame_count >= 15 && saw_options.load(Ordering::Acquire) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    stream_error = Some(error);
                    break;
                }
            }
        }
        stop_server.store(true, Ordering::Release);
        shutdown.cancel();
        drop(client);
        server.join().unwrap();

        assert!(
            stream_error.is_none(),
            "RTSP stream failed after {frame_count} frames (saw_options={}): {stream_error:?}",
            saw_options.load(Ordering::Acquire),
        );
        assert!(
            frame_count >= 15,
            "expected continuous frames, got {frame_count}"
        );
        assert!(
            saw_options.load(Ordering::Acquire),
            "expected OPTIONS keepalive with matching Session while TCP frames streamed"
        );
    }

    #[test]
    fn blocking_client_completes_a_fake_camera_playback() {
        let camera = RtspServer::start().unwrap();
        let mut client = BlockingRtsp::describe(
            camera.url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();

        assert_eq!(client.streams().len(), 1);
        client.setup(0, RtspTransport::Tcp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let item = client.next_item(&shutdown, None).unwrap().unwrap();
        match item {
            CodecItem::VideoFrame(frame) => {
                assert!(frame.is_random_access_point());
                assert!(!frame.data().is_empty());
            }
            item => panic!("expected fake camera video frame, got {item:?}"),
        }
        drop(client);

        let transcript = camera.finish().unwrap();
        let methods = transcript
            .requests()
            .iter()
            .map(|request| request.method.to_string())
            .collect::<Vec<_>>();
        assert_eq!(methods, ["DESCRIBE", "SETUP", "PLAY"]);
        let cseqs = transcript
            .requests()
            .iter()
            .map(|request| request.headers.get("CSeq").unwrap().to_string())
            .collect::<Vec<_>>();
        assert_eq!(cseqs, ["1", "2", "3"]);
    }

    #[test]
    fn bounded_probe_proves_video_and_keyframe_delivery() {
        let camera = RtspServer::start().unwrap();
        let evidence = probe_rtsp_video(
            camera.url().as_str(),
            "operator",
            "swordfish",
            RtspTransport::Tcp,
            Duration::from_secs(2),
        )
        .unwrap();

        assert_eq!(evidence.codec, "h264");
        assert!(evidence.width > 0);
        assert!(evidence.height > 0);
        assert!(evidence.frames_received > 0);
        assert!(evidence.keyframe_received);
        assert!(evidence.elapsed < Duration::from_secs(2));
        let transcript = camera.finish().unwrap();
        assert_eq!(
            transcript
                .requests()
                .iter()
                .map(|request| request.method.to_string())
                .collect::<Vec<_>>(),
            ["DESCRIBE", "SETUP", "PLAY"]
        );
    }

    #[test]
    fn blocking_client_times_out_when_camera_stalls_with_open_connection() {
        let camera = RtspServer::start_stalled_after_first_packet().unwrap();
        let mut client = BlockingRtsp::describe(
            camera.url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Tcp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(matches!(
            client.next_item(&shutdown, Some(deadline)).unwrap(),
            Some(CodecItem::VideoFrame(_))
        ));
        let error = client
            .next_item(&shutdown, Some(Instant::now() + Duration::from_millis(100)))
            .unwrap_err();
        assert!(error.to_string().contains("no media progress"));

        drop(client);
        camera.finish().unwrap();
    }

    #[test]
    fn blocking_client_streams_h264_mp4_source() {
        let source = TemporaryMp4::h264(1_920, 1_080);
        let camera = RtspServer::from_mp4(source.path()).unwrap();
        let mut client = BlockingRtsp::describe(
            camera.url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Tcp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let first = client.next_item(&shutdown, None).unwrap().unwrap();
        let second = client.next_item(&shutdown, None).unwrap().unwrap();
        let CodecItem::VideoFrame(first) = first else {
            panic!("expected first MP4 video frame");
        };
        let CodecItem::VideoFrame(second) = second else {
            panic!("expected second MP4 video frame");
        };
        assert_eq!(first.timestamp().elapsed(), 0);
        assert_eq!(second.timestamp().elapsed(), 3_000);
        assert!(second.data().len() > 2_000);
        let timing = super::super::timing::SourceTiming::from_tracks(client.streams()).unwrap();
        let hub = crate::logging::LogHub::default();
        hub.set_sensitive_values(["4".to_owned()]);
        let path =
            std::env::temp_dir().join(format!("keeppeek-clock-{}.log", uuid::Uuid::new_v4()));
        let id = uuid::Uuid::parse_str("00112233-4455-4677-8899-aabbccddeeff").unwrap();
        crate::logging::capture_timing_for_test(
            hub.clone(),
            std::fs::File::create(&path).unwrap(),
            || {
                timing.emit(
                    Some(id),
                    crate::keeppeek::StreamKind::Main,
                    id,
                    "session_end",
                );
                timing.emit(None, crate::keeppeek::StreamKind::Main, id, "session_end");
            },
        );
        let entries = hub.snapshot(None, 10).entries;
        let formatted: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        std::fs::remove_file(path).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(formatted.len(), 2);
        for entry in &entries {
            assert!(
                formatted
                    .iter()
                    .any(|event| event["fields"] == serde_json::to_value(&entry.fields).unwrap())
            );
            assert_eq!(entry.fields["session_uuid_1"], 0x4455_4677_u32);
        }
        let registered = &entries
            .iter()
            .find(|entry| entry.fields["camera_registered"] == true)
            .unwrap()
            .fields;
        assert_eq!(registered["camera_uuid_1"], 0x4455_4677_u32);
        let evidence = &entries
            .iter()
            .find(|entry| entry.fields["camera_registered"] == false)
            .unwrap()
            .fields;
        assert!(!evidence.contains_key("camera_uuid_0"));
        assert_eq!(evidence["kind"], "video");
        assert_eq!(evidence["clock_rate_hz"], 90_000);
        assert_eq!(
            evidence["first_rtp_ticks"],
            first.timestamp().timestamp() as u32
        );
        assert!(evidence["accepted_packets"].as_u64().unwrap() > 2);
        assert!(!evidence.contains_key("latest_audio_minus_video_play_us"));
        // Persist the two depacketized access units under a deliberately different MP4 clock.
        let config = Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec![],
            timescale: 1_000,
        };
        let track = TrackConfig {
            track_type: TrackType::Video,
            timescale: 1_000,
            language: "und".into(),
            media_conf: MediaConfig::AvcConfig(AvcConfig {
                width: 1920,
                height: 1080,
                seq_param_set: vec![],
                pic_param_set: vec![],
            }),
        };
        let mut recording = mp4::FragmentedMp4Writer::write_start(
            std::io::Cursor::new(Vec::new()),
            &config,
            &[track],
        )
        .unwrap();
        let epoch = super::source_epoch(id);
        for (i, frame) in [&first, &second].into_iter().enumerate() {
            let measured = super::original_rtp_time(&epoch, frame.timestamp()).packet();
            recording
                .write_sample_with_source_timing(
                    1,
                    1,
                    Mp4Sample {
                        start_time: 500 + i as u64 * 32,
                        duration: 32,
                        rendering_offset: 0,
                        is_sync: frame.is_random_access_point(),
                        bytes: Bytes::copy_from_slice(frame.data()),
                    },
                    Some(measured),
                )
                .unwrap();
        }
        recording.flush_fragment().unwrap();
        let bytes = recording.into_writer().into_inner();
        let mut reopened =
            mp4::Mp4Reader::read_header(std::io::Cursor::new(&bytes), bytes.len() as u64).unwrap();
        let initial = reopened.source_rtp_time(1, 1).unwrap().unwrap();
        let next = reopened.source_rtp_time(1, 2).unwrap().unwrap();
        assert_eq!(initial.session_id, *id.as_bytes());
        assert_eq!(
            initial.timestamp as u32,
            evidence["first_rtp_ticks"].as_u64().unwrap() as u32
        );
        assert_eq!(next.timestamp - initial.timestamp, 3000);
        assert_eq!(initial.anchor.presentation_time, 500);
        assert_eq!(initial.anchor, next.anchor);
        assert_eq!(
            reopened.read_sample(1, 2).unwrap().unwrap().bytes.as_ref(),
            second.data()
        );
        drop(client);

        let transcript = camera.finish().unwrap();
        assert_eq!(transcript.requests().len(), 3);
    }

    #[test]
    fn blocking_client_streams_h264_mp4_source_over_udp() {
        let source = TemporaryMp4::h264(1_920, 1_080);
        let camera = RtspServer::from_mp4(source.path()).unwrap();
        let mut client = BlockingRtsp::describe(
            camera.url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Udp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(matches!(
            client.next_item(&shutdown, Some(deadline)).unwrap(),
            Some(CodecItem::VideoFrame(_))
        ));
        let clock = client.streams()[0].rtp_clock().unwrap();
        assert_eq!(clock.clock.first.clock_rate().get(), 90_000);
        assert!(clock.packets > 0);
        drop(client);

        let transcript = camera.finish().unwrap();
        assert_eq!(transcript.requests().len(), 3);
    }

    #[test]
    fn blocking_client_streams_h265_mp4_source() {
        let source = TemporaryMp4::h265(1_920, 1_080);
        let camera = RtspServer::from_mp4(source.path()).unwrap();
        let mut client = BlockingRtsp::describe(
            camera.url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        client.setup(0, RtspTransport::Tcp).unwrap();
        client.play().unwrap();

        let shutdown = Shutdown::new();
        let first = client.next_item(&shutdown, None).unwrap().unwrap();
        let second = client.next_item(&shutdown, None).unwrap().unwrap();
        let CodecItem::VideoFrame(first) = first else {
            panic!("expected first H.265 MP4 video frame");
        };
        let CodecItem::VideoFrame(second) = second else {
            panic!("expected second H.265 MP4 video frame");
        };
        assert!(first.is_random_access_point());
        assert_eq!(first.timestamp().elapsed(), 0);
        assert_eq!(second.timestamp().elapsed(), 3_000);
        assert!(second.data().len() > 2_000);
        drop(client);

        let transcript = camera.finish().unwrap();
        assert_eq!(transcript.requests().len(), 3);
    }

    #[test]
    fn blocking_clients_stream_high_and_low_mp4_profiles() {
        let high_source = TemporaryMp4::h265(1_920, 1_080);
        let low_source = TemporaryMp4::h264(640, 360);
        let camera = RtspServer::from_mp4_streams(high_source.path(), low_source.path()).unwrap();
        let shutdown = Shutdown::new();

        let mut high = BlockingRtsp::describe(
            camera.high_resolution_url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        high.setup(0, RtspTransport::Tcp).unwrap();
        high.play().unwrap();
        assert!(matches!(
            high.next_item(&shutdown, None).unwrap(),
            Some(CodecItem::VideoFrame(_))
        ));
        drop(high);

        let mut low = BlockingRtsp::describe(
            camera.low_resolution_url(),
            Credentials {
                username: "operator".to_string(),
                password: "swordfish".to_string(),
            },
        )
        .unwrap();
        low.setup(0, RtspTransport::Tcp).unwrap();
        low.play().unwrap();
        assert!(matches!(
            low.next_item(&shutdown, None).unwrap(),
            Some(CodecItem::VideoFrame(_))
        ));
        drop(low);

        let transcript = camera.finish().unwrap();
        let describe_paths = transcript
            .requests()
            .iter()
            .filter(|request| request.method.to_string() == "DESCRIBE")
            .map(|request| request.request_uri.as_ref().unwrap().path().to_string())
            .collect::<Vec<_>>();
        assert_eq!(describe_paths, ["/high", "/low"]);
    }

    struct LogBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            Self(std::sync::Arc::clone(&self.0))
        }
    }

    #[test]
    fn rtsp_logging_inherits_camera_id_span_and_stays_sparse_at_info() {
        let source = TemporaryMp4::h264(1_920, 1_080);
        let camera = RtspServer::from_mp4(source.path()).unwrap();

        let buf = LogBuf(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(LogBuf(std::sync::Arc::clone(&buf.0)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "rtsp_session",
                camera_id = "front-door",
                stream = %StreamKind::Main,
            );
            let _guard = span.enter();
            let mut client = BlockingRtsp::describe(
                camera.url(),
                Credentials {
                    username: "operator".to_string(),
                    password: "swordfish-rtsp".to_string(),
                },
            )
            .unwrap();
            let _ = setup_described_tracks(
                &mut client,
                RtspTransport::Tcp,
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                StreamKind::Main,
            )
            .unwrap();
            client.play().unwrap();
            let shutdown = Shutdown::new();
            let _ = client.next_item(&shutdown, None).unwrap();
        });

        let logs = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains("front-door"),
            "missing camera_id span: {logs}"
        );
        assert!(logs.contains("configured RTSP tracks"), "{logs}");
        assert!(!logs.contains("swordfish-rtsp"), "leaked password: {logs}");
    }

    struct RecordingTalkbackHandler(std::sync::Mutex<Vec<(String, crate::webrtc::SessionId)>>);

    impl crate::webrtc::ControlRequestHandler for RecordingTalkbackHandler {
        fn handle(&self, request: crate::api::proto::Request) -> crate::webrtc::ControlDispatch {
            unreachable!("unexpected request {}", request.request_id)
        }

        fn talkback_source_failed(&self, source_id: &str, owner: crate::webrtc::SessionId) {
            self.0.lock().unwrap().push((source_id.to_owned(), owner));
        }
    }

    fn test_talkback_rtsp_loop(http_port: u16, publisher: Publisher) -> super::RtspLoop {
        let (tx, _rx) = std::sync::mpsc::sync_channel(4);
        super::RtspLoop {
            timing_camera_id: None,
            camera_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            camera_name: Some("front".to_owned()),
            camera_brand: Some("Annke".to_owned()),
            camera_port: 554,
            http_port,
            talkback: Some(super::VendorTalkback::Hikvision { channel: 1 }),
            stream: StreamKind::Main,
            rtsp_url: "rtsp://127.0.0.1:554/Streaming/Channels/101".to_owned(),
            username: "test".to_owned(),
            password: "test".to_owned(),
            transport: RtspTransport::Tcp,
            video_meta: VideoMeta {
                encoding: VideoEncoding::H264,
                width: 1920,
                height: 1080,
                framerate: 25.0,
            },
            storage: None,
            live: Some(publisher),
            health: crate::stats::HealthRegistry::default(),
            tx,
            shutdown: Shutdown::new(),
        }
    }

    fn test_pcm_frame() -> super::WebRtcAudioFrame {
        super::WebRtcAudioFrame {
            codec: super::WebRtcAudioCodec::PcmS16Le,
            sample_rate_hz: 8_000,
            channel_count: 1,
            duration: Some(Duration::from_millis(20)),
            timestamp: None,
            received_at: Instant::now(),
            data: Bytes::from(vec![0_u8; 320]),
        }
    }

    #[test]
    fn hikvision_talkback_open_failure_notifies_route_failure_and_backs_off() {
        use crate::webrtc::{ControlRequestHandler, SessionId, WebRtc};
        use std::sync::{Arc, Mutex};

        let fake = test_hikvision::FakeHikvision::builder().start().unwrap();
        fake.set_resource(
            "/ISAPI/System/TwoWayAudio/channels/1",
            "<TwoWayAudioChannel><id>1</id><enabled>false</enabled><audioCompressionType>G.711ulaw</audioCompressionType></TwoWayAudioChannel>",
        )
        .unwrap();

        let webrtc = WebRtc::new();
        let failed = Arc::new(RecordingTalkbackHandler(Mutex::new(Vec::new())));
        let weak: Arc<dyn ControlRequestHandler> = failed.clone();
        webrtc.set_control_handler(Arc::downgrade(&weak));
        let publisher = webrtc.live();

        let owner = SessionId::from_u64(42);
        let source_id = "127.0.0.1".to_owned();
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner, test_pcm_frame());

        let rtsp = test_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::HikvisionTalkback::default();
        let start = Instant::now();
        talkback.drive(&rtsp, start);
        assert!(!publisher.talkback_is_armed(&source_id));
        assert_eq!(failed.0.lock().unwrap().as_slice(), [(source_id, owner)]);
        let initial_requests = fake.requests().len();
        assert!((1..=2).contains(&initial_requests));

        let retained_route = super::TalkbackRoute::for_test();
        talkback.failed_route = Some(retained_route.clone());
        talkback.retry_after = Some(start + Duration::from_secs(10));
        assert!(talkback.in_backoff(&retained_route, start + Duration::from_millis(20)));
        assert!(!talkback.in_backoff(&retained_route, start + Duration::from_secs(10)));
        assert_eq!(fake.requests().len(), initial_requests);
    }

    #[test]
    fn hikvision_talkback_send_failure_notifies_route_failure() {
        use crate::webrtc::{ControlRequestHandler, SessionId, WebRtc};
        use std::sync::{Arc, Mutex};

        let fake = test_hikvision::FakeHikvision::builder().start().unwrap();
        let webrtc = WebRtc::new();
        let failed = Arc::new(RecordingTalkbackHandler(Mutex::new(Vec::new())));
        let weak: Arc<dyn ControlRequestHandler> = failed.clone();
        webrtc.set_control_handler(Arc::downgrade(&weak));
        let publisher = webrtc.live();

        let owner = SessionId::from_u64(43);
        let source_id = "127.0.0.1".to_owned();
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner, test_pcm_frame());

        let rtsp = test_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::HikvisionTalkback::default();
        let start = Instant::now();
        talkback.drive(&rtsp, start);
        assert!(fake.wait_for_audio_bytes(160, Duration::from_secs(2)));
        assert!(talkback.speaker.is_some());
        drop(fake);

        for attempt in 1..=8 {
            std::thread::sleep(Duration::from_millis(5));
            publisher.route_test_talkback_audio(owner, test_pcm_frame());
            talkback.drive(&rtsp, start + Duration::from_millis(20 * attempt));
            if !publisher.talkback_is_armed(&source_id) {
                break;
            }
        }
        assert!(!publisher.talkback_is_armed(&source_id));
        assert!(talkback.speaker.is_none());
        assert_eq!(failed.0.lock().unwrap().as_slice(), [(source_id, owner)]);
    }

    #[test]
    fn hikvision_talkback_discovers_associated_channel_and_closes_on_all_stop_paths() {
        use crate::webrtc::{SessionId, WebRtc};

        let fake = test_hikvision::FakeHikvision::builder()
            .observe_upload_closure(true)
            .start()
            .unwrap();
        // Disable channel 1 so talkback must discover associated channel 2 via AudioChannel::list.
        fake.set_resource(
            "/ISAPI/System/TwoWayAudio/channels/1",
            "<TwoWayAudioChannel><id>1</id><enabled>false</enabled><audioCompressionType>G.711ulaw</audioCompressionType></TwoWayAudioChannel>",
        )
        .unwrap();
        fake.set_resource(
            "/ISAPI/System/TwoWayAudio/channels/2",
            "<TwoWayAudioChannel><id>2</id><enabled>true</enabled><audioCompressionType>G.711ulaw</audioCompressionType><associateVideoInputs><enabled>true</enabled><videoInputChannelList><videoInputChannelID>1</videoInputChannelID></videoInputChannelList></associateVideoInputs></TwoWayAudioChannel>",
        )
        .unwrap();

        let webrtc = WebRtc::new();
        let publisher = webrtc.live();
        let source_id = "127.0.0.1".to_owned();
        let rtsp = test_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::HikvisionTalkback::default();
        let start = Instant::now();

        let owner1 = SessionId::from_u64(101);
        assert!(publisher.arm_talkback(owner1, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner1, test_pcm_frame());
        talkback.drive(&rtsp, start);
        assert!(fake.wait_for_audio_bytes(160, Duration::from_secs(2)));
        assert!(fake.audio_active());
        assert!(
            fake.requests()
                .iter()
                .any(|req| req.target() == "/ISAPI/System/TwoWayAudio/channels/2/open")
        );

        publisher.disarm_talkback(owner1);
        talkback.drive(&rtsp, start + Duration::from_millis(20));
        assert!(talkback.speaker.is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.audio_uploads_closed_by_peer() < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fake.audio_uploads_closed_by_peer() >= 1);

        // Switching ownership from owner1 to owner2 closes the old session before owner2 sends.
        assert!(publisher.arm_talkback(owner1, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner1, test_pcm_frame());
        talkback.drive(&rtsp, start + Duration::from_millis(40));
        assert!(fake.wait_for_audio_bytes(160, Duration::from_secs(2)));

        publisher.disarm_talkback(owner1);
        let owner2 = SessionId::from_u64(102);
        assert!(publisher.arm_talkback(owner2, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner2, test_pcm_frame());
        talkback.drive(&rtsp, start + Duration::from_millis(60));
        assert!(talkback.speaker.is_some());
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.audio_uploads_closed_by_peer() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fake.audio_uploads_closed_by_peer() >= 2);

        // Drop closes the active speaker upload before `PUT .../close`.
        drop(talkback);
        let deadline = Instant::now() + Duration::from_secs(2);
        while (fake.audio_active() || fake.audio_uploads_closed_by_peer() < 3)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!fake.audio_active());
        assert!(fake.audio_uploads_closed_by_peer() >= 3);
        assert!(
            fake.requests().iter().any(|req| {
                req.method() == "PUT"
                    && req.target() == "/ISAPI/System/TwoWayAudio/channels/2/close"
            }),
            "close on discovered channel 2 must be sent on shutdown"
        );
    }

    fn test_dahua_talkback_rtsp_loop(http_port: u16, publisher: Publisher) -> super::RtspLoop {
        let mut rtsp = test_talkback_rtsp_loop(http_port, publisher);
        rtsp.camera_brand = Some("Dahua".to_owned());
        rtsp.talkback = Some(super::VendorTalkback::Dahua { channel: 1 });
        rtsp.rtsp_url = "rtsp://127.0.0.1:554/cam/realmonitor?channel=1&subtype=0".to_owned();
        rtsp
    }

    #[test]
    fn dahua_talkback_open_failure_notifies_route_failure_and_backs_off() {
        use crate::webrtc::{ControlRequestHandler, SessionId, WebRtc};
        use std::sync::{Arc, Mutex};

        let fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc_t54ir_ze_s3())
            .start()
            .unwrap();
        let webrtc = WebRtc::new();
        let failed = Arc::new(RecordingTalkbackHandler(Mutex::new(Vec::new())));
        let weak: Arc<dyn ControlRequestHandler> = failed.clone();
        webrtc.set_control_handler(Arc::downgrade(&weak));
        let publisher = webrtc.live();

        let owner = SessionId::from_u64(52);
        let source_id = "127.0.0.1".to_owned();
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner, test_pcm_frame());

        let rtsp = test_dahua_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::DahuaTalkback::default();
        let start = Instant::now();
        talkback.drive(&rtsp, start);
        assert!(!publisher.talkback_is_armed(&source_id));
        assert_eq!(failed.0.lock().unwrap().as_slice(), [(source_id, owner)]);
        assert!(fake.audio_uploads().is_empty());

        let retained_route = super::TalkbackRoute::for_test();
        talkback.failed_route = Some(retained_route.clone());
        talkback.retry_after = Some(start + Duration::from_secs(10));
        assert!(talkback.in_backoff(&retained_route, start + Duration::from_millis(20)));
        assert!(!talkback.in_backoff(&retained_route, start + Duration::from_secs(10)));
    }

    #[test]
    fn dahua_talkback_send_failure_notifies_route_failure() {
        use crate::webrtc::{ControlRequestHandler, SessionId, WebRtc};
        use std::sync::{Arc, Mutex};

        let fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc())
            .start()
            .unwrap();
        let webrtc = WebRtc::new();
        let failed = Arc::new(RecordingTalkbackHandler(Mutex::new(Vec::new())));
        let weak: Arc<dyn ControlRequestHandler> = failed.clone();
        webrtc.set_control_handler(Arc::downgrade(&weak));
        let publisher = webrtc.live();

        let owner = SessionId::from_u64(53);
        let source_id = "127.0.0.1".to_owned();
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner, test_pcm_frame());

        let rtsp = test_dahua_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::DahuaTalkback::default();
        let start = Instant::now();
        talkback.drive(&rtsp, start);
        assert!(talkback.speaker.is_some());
        drop(fake);

        for attempt in 1..=8 {
            std::thread::sleep(Duration::from_millis(5));
            publisher.route_test_talkback_audio(owner, test_pcm_frame());
            talkback.drive(&rtsp, start + Duration::from_millis(20 * attempt));
            if !publisher.talkback_is_armed(&source_id) {
                break;
            }
        }
        assert!(!publisher.talkback_is_armed(&source_id));
        assert!(talkback.speaker.is_none());
        assert_eq!(failed.0.lock().unwrap().as_slice(), [(source_id, owner)]);
    }

    #[test]
    fn dahua_talkback_closes_upload_cleanly_on_disarm_owner_change_and_drop() {
        use crate::webrtc::{SessionId, WebRtc};

        let fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::vto())
            .start()
            .unwrap();
        let webrtc = WebRtc::new();
        let publisher = webrtc.live();
        let source_id = "127.0.0.1".to_owned();
        let rtsp = test_dahua_talkback_rtsp_loop(fake.address().port(), publisher.clone());
        let mut talkback = super::DahuaTalkback::default();
        let start = Instant::now();

        let owner1 = SessionId::from_u64(201);
        assert!(publisher.arm_talkback(owner1, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner1, test_pcm_frame());
        talkback.drive(&rtsp, start);
        assert!(talkback.speaker.is_some());

        publisher.disarm_talkback(owner1);
        talkback.drive(&rtsp, start + Duration::from_millis(20));
        assert!(talkback.speaker.is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.audio_upload_closed_count() < 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fake.audio_upload_closed_count() >= 1);

        assert!(publisher.arm_talkback(owner1, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner1, test_pcm_frame());
        talkback.drive(&rtsp, start + Duration::from_millis(40));
        assert!(talkback.speaker.is_some());

        publisher.disarm_talkback(owner1);
        let owner2 = SessionId::from_u64(202);
        assert!(publisher.arm_talkback(owner2, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner2, test_pcm_frame());
        talkback.drive(&rtsp, start + Duration::from_millis(60));
        assert!(talkback.speaker.is_some());
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.audio_upload_closed_count() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fake.audio_upload_closed_count() >= 2);

        drop(talkback);
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.audio_upload_closed_count() < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(fake.audio_upload_closed_count() >= 3);
        let uploads = fake.audio_uploads();
        assert_eq!(uploads.len(), 3);
        assert!(uploads.iter().all(|upload| upload.cleanly_closed));
        assert!(uploads.iter().all(|upload| upload.bytes.len() == 160));
    }

    fn test_tapo_talkback_route(media_port: u16) -> crate::tapo::talkback::TapoTalkbackRoute {
        let secret = tapo::credentials::MediaSecret::raw("secret123").unwrap();
        crate::tapo::talkback::TapoTalkbackRoute {
            media_port,
            child_device_id: None,
            credentials: tapo::credentials::MediaCredentials::new("admin", secret).unwrap(),
        }
    }

    #[test]
    fn tapo_talkback_busy_notifies_route_failure_and_backs_off() {
        use crate::webrtc::{ControlRequestHandler, SessionId, WebRtc};
        use std::sync::{Arc, Mutex};

        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::doorbell())
            .media_credentials("admin", "secret123")
            .start()
            .unwrap();
        fake.set_preview_audio_active(true);

        let webrtc = WebRtc::new();
        let failed = Arc::new(RecordingTalkbackHandler(Mutex::new(Vec::new())));
        let weak: Arc<dyn ControlRequestHandler> = failed.clone();
        webrtc.set_control_handler(Arc::downgrade(&weak));
        let publisher = webrtc.live();

        let owner = SessionId::from_u64(61);
        let source_id = "127.0.0.1".to_owned();
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner, test_pcm_frame());

        let tapo_route = test_tapo_talkback_route(fake.media_address().port());
        let mut rtsp = test_talkback_rtsp_loop(fake.legacy_address().port(), publisher.clone());
        rtsp.camera_brand = Some("Tapo".to_owned());
        rtsp.talkback = Some(super::VendorTalkback::Tapo(tapo_route.clone()));
        let mut talkback = super::TapoTalkback::default();
        let start = Instant::now();
        talkback.drive(&rtsp, &tapo_route, start);

        assert!(!publisher.talkback_is_armed(&source_id));
        assert!(talkback.session.is_none());
        assert_eq!(failed.0.lock().unwrap().as_slice(), [(source_id, owner)]);
        assert!(fake.talk_uploads().is_empty());

        let retained_route = super::TalkbackRoute::for_test();
        talkback.failed_route = Some(retained_route.clone());
        talkback.retry_after = Some(start + Duration::from_secs(10));
        assert!(super::talkback_in_backoff(
            talkback.failed_route.as_ref(),
            talkback.retry_after,
            &retained_route,
            start + Duration::from_millis(20),
        ));
        assert!(!super::talkback_in_backoff(
            talkback.failed_route.as_ref(),
            talkback.retry_after,
            &retained_route,
            start + Duration::from_secs(10),
        ));
    }

    #[test]
    fn tapo_talkback_sends_pcma_and_closes_cleanly_on_disarm_and_drop() {
        use crate::webrtc::{SessionId, WebRtc};

        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::doorbell())
            .media_credentials("admin", "secret123")
            .start()
            .unwrap();
        let webrtc = WebRtc::new();
        let publisher = webrtc.live();
        let source_id = "127.0.0.1".to_owned();
        let tapo_route = test_tapo_talkback_route(fake.media_address().port());
        let mut rtsp = test_talkback_rtsp_loop(fake.legacy_address().port(), publisher.clone());
        rtsp.camera_brand = Some("Tapo".to_owned());
        rtsp.talkback = Some(super::VendorTalkback::Tapo(tapo_route.clone()));
        let mut talkback = super::TapoTalkback::default();
        let start = Instant::now();

        let owner1 = SessionId::from_u64(211);
        assert!(publisher.arm_talkback(owner1, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner1, test_pcm_frame());
        talkback.drive(&rtsp, &tapo_route, start);
        assert!(talkback.session.is_some());
        assert!(fake.is_talk_active());

        publisher.disarm_talkback(owner1);
        talkback.drive(&rtsp, &tapo_route, start + Duration::from_millis(20));
        assert!(talkback.session.is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while (fake.is_talk_active() || fake.talk_uploads().is_empty()) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!fake.is_talk_active());

        let owner2 = SessionId::from_u64(212);
        assert!(publisher.arm_talkback(owner2, std::slice::from_ref(&source_id)));
        publisher.route_test_talkback_audio(owner2, test_pcm_frame());
        talkback.drive(&rtsp, &tapo_route, start + Duration::from_millis(40));
        assert!(talkback.session.is_some());
        drop(talkback);

        let deadline = Instant::now() + Duration::from_secs(2);
        while (fake.is_talk_active() || fake.talk_uploads().len() < 2) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let uploads = fake.talk_uploads();
        assert_eq!(uploads.len(), 2);
        assert!(uploads.iter().all(|upload| !upload.frames.is_empty()));
        assert!(!fake.is_talk_active());
    }

    #[test]
    fn vendor_talkback_drains_queued_batch_and_shortens_poll_interval_when_armed() {
        use crate::webrtc::{SessionId, WebRtc};

        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::doorbell())
            .media_credentials("admin", "secret123")
            .start()
            .unwrap();
        let webrtc = WebRtc::new();
        let publisher = webrtc.live();
        let source_id = "127.0.0.1".to_owned();
        let tapo_route = test_tapo_talkback_route(fake.media_address().port());
        let mut rtsp = test_talkback_rtsp_loop(fake.legacy_address().port(), publisher.clone());
        rtsp.camera_brand = Some("Tapo".to_owned());
        rtsp.talkback = Some(super::VendorTalkback::Tapo(tapo_route));

        assert_eq!(
            rtsp.talkback_poll_interval(&source_id),
            super::SOCKET_POLL_INTERVAL
        );

        let owner = SessionId::from_u64(301);
        assert!(publisher.arm_talkback(owner, std::slice::from_ref(&source_id)));
        assert_eq!(
            rtsp.talkback_poll_interval(&source_id),
            super::TALKBACK_POLL_INTERVAL
        );

        rtsp.stream = StreamKind::Sub;
        assert_eq!(
            rtsp.talkback_poll_interval(&source_id),
            super::SOCKET_POLL_INTERVAL
        );
        rtsp.stream = StreamKind::Main;

        for _ in 0..4 {
            publisher.route_test_talkback_audio(owner, test_pcm_frame());
        }

        let mut talkback = super::VendorTalkbackState::default();
        talkback.drive(&rtsp, Instant::now());
        assert!(publisher.take_talkback_audio(&source_id).is_none());

        publisher.disarm_talkback(owner);
        talkback.drive(&rtsp, Instant::now() + Duration::from_millis(20));
        assert_eq!(
            rtsp.talkback_poll_interval(&source_id),
            super::SOCKET_POLL_INTERVAL
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while (fake.is_talk_active() || fake.talk_uploads().is_empty()) && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let uploads = fake.talk_uploads();
        assert_eq!(uploads.len(), 1);
        assert!(
            uploads[0].frames.len() >= 4,
            "expected all 4 queued frames to drain in one tick, got {}",
            uploads[0].frames.len()
        );
    }

    #[test]
    fn video_watchdog_expires_when_frames_are_rejected_after_loss() {
        let start = Instant::now();
        let mut watchdog = super::VideoProgressWatchdog::new(start);
        watchdog.note_accepted_frame(start + Duration::from_secs(1), true);
        // Simulate continuous rejected frames after packet loss by omitting note_accepted_frame.
        assert_eq!(
            watchdog.expired_reason(start + Duration::from_secs(30)),
            None
        );
        assert_eq!(
            watchdog.expired_reason(start + Duration::from_secs(31)),
            Some("no accepted video frames")
        );
    }

    #[test]
    fn video_watchdog_expires_when_p_frames_continue_without_keyframe() {
        let start = Instant::now();
        let mut watchdog = super::VideoProgressWatchdog::new(start);
        watchdog.note_accepted_frame(start, true);
        // Keep feeding non-keyframes every second for KEYFRAME_IDLE_TIMEOUT.
        for sec in 1..30 {
            let now = start + Duration::from_secs(sec);
            watchdog.note_accepted_frame(now, false);
            assert_eq!(watchdog.expired_reason(now), None);
        }
        let at_expiry = start + super::KEYFRAME_IDLE_TIMEOUT;
        watchdog.note_accepted_frame(at_expiry, false);
        assert_eq!(
            watchdog.expired_reason(at_expiry),
            Some("no video keyframe")
        );
    }

    #[test]
    fn video_watchdog_resets_both_deadlines_on_keyframe() {
        let start = Instant::now();
        let mut watchdog = super::VideoProgressWatchdog::new(start);
        let t1 = start + Duration::from_secs(20);
        watchdog.note_accepted_frame(t1, false);
        let t2 = start + Duration::from_secs(25);
        watchdog.note_accepted_frame(t2, true);
        assert_eq!(
            watchdog.next_deadline(),
            t2 + super::MEDIA_IDLE_TIMEOUT.min(super::KEYFRAME_IDLE_TIMEOUT)
        );
        assert_eq!(watchdog.expired_reason(t2 + Duration::from_secs(29)), None);
    }

    #[test]
    fn stream_report_schedule_emits_initial_report_after_keyframe_window() {
        let start = Instant::now();
        let mut schedule = super::StreamReportSchedule::new(start);

        assert!(!schedule.note_keyframe_if_first(start + Duration::from_secs(1), 0, 0));
        assert!(!schedule.is_due(start + Duration::from_secs(3), 0, 0));

        let keyframe_at = start + Duration::from_secs(3);
        assert!(schedule.note_keyframe_if_first(keyframe_at, 1, 0));
        assert!(!schedule.note_keyframe_if_first(keyframe_at + Duration::from_secs(1), 2, 1));

        // Before the initial window elapses, or without frame progress after the keyframe, hold off.
        assert!(!schedule.is_due(
            keyframe_at + super::INITIAL_STREAM_REPORT_WINDOW - Duration::from_millis(1),
            10,
            1
        ));
        assert!(!schedule.is_due(keyframe_at + super::INITIAL_STREAM_REPORT_WINDOW, 1, 1));

        let initial_due_at = keyframe_at + super::INITIAL_STREAM_REPORT_WINDOW;
        assert!(schedule.is_due(initial_due_at, 15, 1));
        schedule.mark_reported(initial_due_at);

        // Subsequent reports follow the standard periodic REPORT_INTERVAL cadence.
        assert!(!schedule.is_due(initial_due_at + super::INITIAL_STREAM_REPORT_WINDOW, 45, 15));
        assert!(!schedule.is_due(
            initial_due_at + crate::stats::REPORT_INTERVAL - Duration::from_millis(1),
            100,
            15
        ));
        assert!(schedule.is_due(initial_due_at + crate::stats::REPORT_INTERVAL, 101, 15));
    }

    #[test]
    fn stream_report_schedule_falls_back_to_periodic_interval_without_keyframe() {
        let start = Instant::now();
        let schedule = super::StreamReportSchedule::new(start);

        assert!(!schedule.is_due(
            start + crate::stats::REPORT_INTERVAL - Duration::from_millis(1),
            0,
            0
        ));
        assert!(schedule.is_due(start + crate::stats::REPORT_INTERVAL, 0, 0));
    }

    #[test]
    fn stream_report_schedule_on_connected_prevents_empty_report_after_retry_delay() {
        let start = Instant::now();
        let mut schedule = super::StreamReportSchedule::new(start);

        // Simulate retrying failed SETUPs for 20s before connecting.
        let connected_at = start + Duration::from_secs(20);
        schedule.on_connected(connected_at);

        // First non-keyframe/RTCP packet right after connect must NOT fire a 0-frame report.
        assert!(!schedule.is_due(connected_at + Duration::from_millis(200), 0, 0));

        let keyframe_at = connected_at + Duration::from_millis(500);
        assert!(schedule.note_keyframe_if_first(keyframe_at, 1, 0));
        assert!(!schedule.is_due(
            keyframe_at + super::INITIAL_STREAM_REPORT_WINDOW - Duration::from_millis(1),
            8,
            1
        ));
        assert!(schedule.is_due(keyframe_at + super::INITIAL_STREAM_REPORT_WINDOW, 10, 1));
    }
}
