mod battery_probe;
pub(crate) mod device_settings;
mod events;
mod speaker;
pub(crate) mod speaker_probe;

pub(crate) use battery_probe::grab_baichuan_snapshot;
pub use battery_probe::{
    BatteryInfoReport, HaCfgProbeReport, ReolinkProbeOptions, ReolinkProbeReport,
    StreamCatalogReport, probe_baichuan_capabilities,
};
pub use device_settings::{
    BaichuanAiAlarmSettings, BaichuanBatterySettings, BaichuanDeviceSettings,
    BaichuanEmailPushConfig, BaichuanEmailSettings, BaichuanFtpPushConfig, BaichuanFtpSettings,
    BaichuanMotionPatch, BaichuanMotionUpdateError, BaichuanPirSettings, BaichuanPushApplyReport,
    BaichuanPushConfig, BaichuanTaskSchedule, BaichuanTaskState,
    apply_baichuan_motion_single_session, configure_baichuan_push, read_baichuan_device_settings,
    update_baichuan_motion,
};

use crate::{
    battery_wake::BatteryWakeHandle,
    camera_ingest::WakeRegistry,
    cameras::{
        AudioEncoding, CameraTransport, SessionTimestampNormalizer, VideoEncoding, local_broadcasts,
    },
    keeppeek::{KeepPeekEvent, StreamKind, VideoMeta},
    shutdown::Shutdown,
    stats::{
        CameraReport, HealthRegistry, IngressSnapshot, IngressStats, REPORT_INTERVAL, audio_report,
        log_camera_report, video_report,
    },
    storage::{
        AudioCodec, AudioFrame, MediaFrame, RecordingDemand, RecordingFrame,
        RecordingStreamIdentity, StorageHandle, VideoCodec, VideoFrame, nal,
    },
    webrtc::{
        Publisher, Source,
        audio::{AudioCodec as WebRtcAudioCodec, AudioFrame as WebRtcAudioFrame},
    },
};
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use reo_proto::{
    BcUdpConfig, BcUdpConnection, BcUdpDiscovery, BcUdpDiscoveryConfig, BcUdpDiscoveryOutput,
    BcUdpOutput, LoginParams,
    alarm::{AlarmEventData, AlertEvent},
    auth::EncryptionMode,
    media::{AudioCodec as BcAudioCodec, StreamMetadata, VideoCodec as BcVideoCodec},
    session::{BcSession, BcSessionConfig, Command, Event, Input, Output, Role},
    stream::{SnapshotRequest, StreamSubscription, StreamType},
    video_cfg::{VideoCommand, VideoEvent},
};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
// The current single-camera configuration opens Baichuan media on this channel.
pub(crate) const CONFIGURED_CHANNEL: u8 = 0;
const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const MEDIA_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const KEYFRAME_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const UDP_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
const UDP_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const UDP_RECEIVE_BUFFER_SIZE: usize = 4 * 1024 * 1024;
const UDP_COMMAND_QUEUE_CAPACITY: usize = 64;
const UDP_PAYLOAD_QUEUE_CAPACITY: usize = 64;
const BAICHUAN_POLL_KEY: usize = 0;

trait BaichuanTransport {
    fn receive(&mut self, deadline: Instant, buf: &mut [u8]) -> anyhow::Result<Option<usize>>;
    fn send(&mut self, data: &[u8]) -> anyhow::Result<()>;
    // A queued transport needs a revocable final handoff before it can carry microphone frames.
    fn offer_speaker_packet(&mut self, _data: &[u8]) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn close(&mut self) -> anyhow::Result<()>;
}

struct TcpBaichuanTransport {
    socket: TcpStream,
    poller: Poller,
    events: PollEvents,
    closed: bool,
}

impl Drop for TcpBaichuanTransport {
    fn drop(&mut self) {
        let _ = self.poller.delete(&self.socket);
    }
}

impl TcpBaichuanTransport {
    fn connect(addr: SocketAddr) -> anyhow::Result<Self> {
        let socket = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        socket.set_nodelay(true)?;
        socket.set_nonblocking(true)?;
        let poller = Poller::new()?;
        let mode = if poller.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        };
        // SAFETY: `Drop` deletes `socket` from `poller` before `socket` drops.
        unsafe {
            poller.add_with_mode(&socket, PollEvent::readable(BAICHUAN_POLL_KEY), mode)?;
        }
        Ok(Self {
            socket,
            poller,
            events: PollEvents::new(),
            closed: false,
        })
    }

    fn poll_mode(&self) -> PollMode {
        if self.poller.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        }
    }

    fn fail_closed(&mut self) {
        self.closed = true;
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }

    fn finish_speaker_write(
        &mut self,
        len: usize,
        written: std::io::Result<usize>,
    ) -> anyhow::Result<bool> {
        match written {
            Ok(n) if n == len => Ok(true),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                Ok(false)
            }
            // Close before returning so callers cannot send another command behind a partial packet.
            Ok(_) => {
                self.fail_closed();
                anyhow::bail!("incomplete Reolink speaker packet at TCP handoff");
            }
            Err(error) => {
                self.fail_closed();
                Err(error.into())
            }
        }
    }
}

impl BaichuanTransport for TcpBaichuanTransport {
    fn receive(&mut self, deadline: Instant, buf: &mut [u8]) -> anyhow::Result<Option<usize>> {
        anyhow::ensure!(!self.closed, "TCP transport closed");
        let mut target: Option<Instant> = None;
        loop {
            match self.socket.read(buf) {
                Ok(0) => anyhow::bail!("TCP connection closed by camera"),
                Ok(read) => return Ok(Some(read)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    let now = Instant::now();
                    let target = *target
                        .get_or_insert_with(|| deadline.min(now + Duration::from_millis(250)));
                    let remaining = target.saturating_duration_since(now);
                    if remaining.is_zero() {
                        return Ok(None);
                    }
                    let mode = self.poll_mode();
                    if mode == PollMode::Oneshot {
                        self.poller.modify_with_mode(
                            &self.socket,
                            PollEvent::readable(BAICHUAN_POLL_KEY),
                            mode,
                        )?;
                    }
                    self.events.clear();
                    self.poller.wait(&mut self.events, Some(remaining))?;
                    if self.events.is_empty() {
                        return Ok(None);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn send(&mut self, data: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(!self.closed, "TCP transport closed");
        let mut written = 0usize;
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        while written < data.len() {
            match self.socket.write(&data[written..]) {
                Ok(0) => {
                    self.fail_closed();
                    anyhow::bail!("TCP connection closed during send");
                }
                Ok(n) => written += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        self.fail_closed();
                        anyhow::bail!("TCP send timed out");
                    }
                    let mode = self.poll_mode();
                    if let Err(error) = self.poller.modify_with_mode(
                        &self.socket,
                        PollEvent::writable(BAICHUAN_POLL_KEY),
                        mode,
                    ) {
                        self.fail_closed();
                        return Err(error.into());
                    }
                    self.events.clear();
                    let wait_res = self.poller.wait(&mut self.events, Some(remaining));
                    let restore_res = self.poller.modify_with_mode(
                        &self.socket,
                        PollEvent::readable(BAICHUAN_POLL_KEY),
                        mode,
                    );
                    if let Err(error) = wait_res {
                        self.fail_closed();
                        return Err(error.into());
                    }
                    if let Err(error) = restore_res {
                        self.fail_closed();
                        return Err(error.into());
                    }
                }
                Err(error) => {
                    self.fail_closed();
                    return Err(error.into());
                }
            }
        }
        Ok(())
    }

    fn offer_speaker_packet(&mut self, data: &[u8]) -> anyhow::Result<bool> {
        anyhow::ensure!(!self.closed, "TCP transport closed");
        let written = self.socket.write(data);
        self.finish_speaker_write(data.len(), written)
    }

    fn close(&mut self) -> anyhow::Result<()> {
        self.fail_closed();
        Ok(())
    }
}

struct UdpBaichuanTransport {
    commands: SyncSender<UdpCommand>,
    payloads: Receiver<Result<Vec<u8>, String>>,
    poller: Arc<Poller>,
    stop_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

enum UdpCommand {
    Payload(Vec<u8>),
    Close,
}

fn bcudp_discovery_destinations(camera_ip: IpAddr, broadcasts: &[Ipv4Addr]) -> Vec<SocketAddr> {
    let mut destinations = Vec::with_capacity(4 + broadcasts.len() * 2);
    let mut push_pair = |ip: IpAddr| {
        for port in [2018, 2015] {
            let addr = SocketAddr::new(ip, port);
            if !destinations.contains(&addr) {
                destinations.push(addr);
            }
        }
    };
    push_pair(camera_ip);
    push_pair(IpAddr::V4(Ipv4Addr::BROADCAST));
    for &broadcast in broadcasts {
        if !broadcast.is_link_local() {
            push_pair(IpAddr::V4(broadcast));
        }
    }
    destinations
}

fn send_discovery_datagram(
    socket: &UdpSocket,
    packet: &[u8],
    destinations: &[SocketAddr],
    camera_ip: IpAddr,
) -> anyhow::Result<()> {
    let mut sent = 0usize;
    let mut last_error = None;
    for &destination in destinations {
        match socket.send_to(packet, destination) {
            Ok(_) => sent += 1,
            Err(error) => {
                tracing::debug!(
                    ip = %camera_ip,
                    %destination,
                    %error,
                    "skipping unreachable BCUDP discovery destination"
                );
                last_error = Some(error);
            }
        }
    }
    if sent > 0 {
        return Ok(());
    }
    Err(last_error.map_or_else(
        || anyhow::anyhow!("no BCUDP discovery destinations available for {camera_ip}"),
        Into::into,
    ))
}

impl UdpBaichuanTransport {
    fn connect(
        camera_ip: IpAddr,
        uid: &str,
        battery_wake: Option<&BatteryWakeHandle>,
        shutdown: &Shutdown,
    ) -> anyhow::Result<Self> {
        if shutdown.is_cancelled() {
            anyhow::bail!("BCUDP discovery cancelled for {camera_ip}");
        }
        let socket = UdpSocket::bind(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0))?;
        socket.set_broadcast(true)?;
        socket2::SockRef::from(&socket).set_recv_buffer_size(UDP_RECEIVE_BUFFER_SIZE)?;
        let local_port = socket.local_addr()?.port();
        let now = Instant::now();
        let client_id: i32 = 10_000 + (rand::random::<u32>() % 90_000) as i32;
        let transmission_id: u32 = 1_000 + (rand::random::<u32>() % 999_001);
        let config = BcUdpDiscoveryConfig {
            transmission_id,
            ..BcUdpDiscoveryConfig::new(uid, client_id, local_port)
        };
        if let Some(battery_wake) = battery_wake {
            match battery_wake.request_wake(&socket, camera_ip, uid, client_id, transmission_id) {
                Ok(true) => tracing::debug!(ip = %camera_ip, "battery camera wake accepted"),
                Ok(false) => {
                    tracing::debug!(ip = %camera_ip, "battery camera wake unavailable; continuing direct discovery");
                }
                Err(error) => {
                    tracing::warn!(ip = %camera_ip, %error, "battery camera wake failed; continuing direct discovery");
                }
            }
        }
        let mut discovery = BcUdpDiscovery::new(config, now)?;
        let discovery_deadline = now + UDP_DISCOVERY_TIMEOUT;
        let broadcasts = local_broadcasts().unwrap_or_default();
        let destinations = bcudp_discovery_destinations(camera_ip, &broadcasts);
        let mut datagram = vec![0u8; 65_535];
        let (connection, camera_addr) = loop {
            if shutdown.is_cancelled() {
                anyhow::bail!("BCUDP discovery cancelled for {camera_ip}");
            }
            let now = Instant::now();
            if now >= discovery_deadline {
                anyhow::bail!("BCUDP discovery timed out for {camera_ip}");
            }
            let next_send = match discovery.poll_output(now) {
                BcUdpDiscoveryOutput::Datagram(packet) => {
                    send_discovery_datagram(&socket, &packet, &destinations, camera_ip)?;
                    now + Duration::from_millis(500)
                }
                BcUdpDiscoveryOutput::Connected(_) => {
                    anyhow::bail!("BCUDP discovery completed without a camera address")
                }
                BcUdpDiscoveryOutput::Timeout(deadline) => deadline,
            };
            let timeout = next_send
                .min(discovery_deadline)
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(250))
                .max(Duration::from_millis(1));
            socket.set_read_timeout(Some(timeout))?;
            match socket.recv_from(&mut datagram) {
                Ok((read, source)) => {
                    if let Err(error) = discovery.handle_datagram(&datagram[..read]) {
                        tracing::debug!(
                            ip = %camera_ip,
                            %source,
                            %error,
                            "ignoring unexpected BCUDP discovery datagram"
                        );
                        continue;
                    }
                    if let BcUdpDiscoveryOutput::Connected(connection) =
                        discovery.poll_output(Instant::now())
                    {
                        break (connection, source);
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Err(error) => return Err(error.into()),
            }
        };
        tracing::debug!(
            ip = %camera_ip,
            %camera_addr,
            client_id = connection.client_id,
            camera_id = connection.camera_id,
            "BCUDP discovery connected"
        );
        socket.connect(camera_addr)?;
        socket.set_nonblocking(true)?;
        let now = Instant::now();
        let mut transport = connection.transport(now, BcUdpConfig::default())?;
        transport.set_payload_allocator(|cap| crate::buffer_pool::take(cap).into_raw_vec());
        let (command_tx, command_rx) = mpsc::sync_channel(UDP_COMMAND_QUEUE_CAPACITY);
        let (payload_tx, payload_rx) = mpsc::sync_channel(UDP_PAYLOAD_QUEUE_CAPACITY);
        let poller = Arc::new(Poller::new()?);
        let pump_poller = Arc::clone(&poller);
        let stop_requested = Arc::new(AtomicBool::new(false));
        let pump_stop_requested = Arc::clone(&stop_requested);
        let thread = std::thread::Builder::new()
            .name(format!("baichuan-udp-{camera_ip}"))
            .spawn(move || {
                if let Err(error) = run_udp_pump(
                    socket,
                    connection,
                    transport,
                    command_rx,
                    &payload_tx,
                    &pump_poller,
                    &pump_stop_requested,
                ) {
                    let _ = payload_tx.try_send(Err(error.to_string()));
                }
            })?;
        Ok(Self {
            commands: command_tx,
            payloads: payload_rx,
            poller,
            stop_requested,
            thread: Some(thread),
        })
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        self.stop_requested.store(true, Ordering::Release);
        let _ = self.commands.try_send(UdpCommand::Close);
        let _ = self.poller.notify();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            anyhow::bail!("BCUDP socket thread panicked");
        }
        Ok(())
    }
}

impl BaichuanTransport for UdpBaichuanTransport {
    fn receive(&mut self, deadline: Instant, buf: &mut [u8]) -> anyhow::Result<Option<usize>> {
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(250))
            .max(Duration::from_millis(1));
        match self.payloads.recv_timeout(timeout) {
            Ok(Ok(payload)) => {
                let payload = crate::buffer_pool::adopt(payload);
                if payload.len() > buf.len() {
                    anyhow::bail!(
                        "BCUDP payload of {} bytes exceeds receive buffer of {} bytes",
                        payload.len(),
                        buf.len()
                    );
                }
                let len = payload.len();
                buf[..len].copy_from_slice(&payload);
                Ok(Some(len))
            }
            Ok(Err(error)) => anyhow::bail!(error),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("BCUDP socket thread stopped"),
        }
    }

    fn send(&mut self, data: &[u8]) -> anyhow::Result<()> {
        if self.stop_requested.load(Ordering::Acquire) {
            anyhow::bail!("BCUDP socket thread stopped");
        }
        match self.commands.try_send(UdpCommand::Payload(data.to_vec())) {
            Ok(()) => {
                let _ = self.poller.notify();
                Ok(())
            }
            Err(TrySendError::Full(_)) => anyhow::bail!("BCUDP command queue is full"),
            Err(TrySendError::Disconnected(_)) => anyhow::bail!("BCUDP socket thread stopped"),
        }
    }

    // UNTESTED ON HARDWARE: No physical Reolink battery doorbell test covers BCUDP talkback yet.
    // Queues non-blocking talk frames onto the active BCUDP pump.
    fn offer_speaker_packet(&mut self, data: &[u8]) -> anyhow::Result<bool> {
        if self.stop_requested.load(Ordering::Acquire) {
            anyhow::bail!("BCUDP socket thread stopped");
        }
        match self.commands.try_send(UdpCommand::Payload(data.to_vec())) {
            Ok(()) => {
                let _ = self.poller.notify();
                Ok(true)
            }
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => anyhow::bail!("BCUDP socket thread stopped"),
        }
    }

    fn close(&mut self) -> anyhow::Result<()> {
        self.stop()
    }
}

impl Drop for UdpBaichuanTransport {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn is_transient_udp_error(error: &std::io::Error) -> bool {
    let timed_out_or_reset = matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::Interrupted
    );
    #[cfg(windows)]
    let windows_pending = error.raw_os_error() == Some(997);
    #[cfg(not(windows))]
    let windows_pending = false;
    timed_out_or_reset || windows_pending
}

fn send_udp_datagram(socket: &UdpSocket, bytes: &[u8]) -> anyhow::Result<()> {
    match socket.send(bytes) {
        Ok(_) => Ok(()),
        Err(error) if is_transient_udp_error(&error) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

struct PolledUdpSocket<'a> {
    poller: &'a Poller,
    socket: UdpSocket,
}

impl Drop for PolledUdpSocket<'_> {
    fn drop(&mut self) {
        let _ = self.poller.delete(&self.socket);
    }
}

fn run_udp_pump(
    socket: UdpSocket,
    connection: BcUdpConnection,
    mut transport: reo_proto::BcUdpTransport,
    commands: Receiver<UdpCommand>,
    payloads: &SyncSender<Result<Vec<u8>, String>>,
    poller: &Poller,
    stop_requested: &AtomicBool,
) -> anyhow::Result<()> {
    let mode = if poller.supports_level() {
        PollMode::Level
    } else {
        PollMode::Oneshot
    };
    // SAFETY: `PolledUdpSocket::drop` removes `socket` from `poller` before `socket` drops.
    unsafe {
        poller.add_with_mode(&socket, PollEvent::readable(BAICHUAN_POLL_KEY), mode)?;
    }
    let polled = PolledUdpSocket { poller, socket };
    run_udp_pump_loop(
        &polled.socket,
        connection,
        &mut transport,
        commands,
        payloads,
        poller,
        stop_requested,
    )
}

fn run_udp_pump_loop(
    socket: &UdpSocket,
    connection: BcUdpConnection,
    transport: &mut reo_proto::BcUdpTransport,
    commands: Receiver<UdpCommand>,
    payloads: &SyncSender<Result<Vec<u8>, String>>,
    poller: &Poller,
    stop_requested: &AtomicBool,
) -> anyhow::Result<()> {
    let mode = if poller.supports_level() {
        PollMode::Level
    } else {
        PollMode::Oneshot
    };
    let heartbeat = connection.heartbeat()?;
    let mut next_heartbeat = Instant::now();
    let mut events = PollEvents::new();
    let mut datagram = vec![0u8; 65_535];
    loop {
        loop {
            if stop_requested.load(Ordering::Acquire) {
                let _ = send_udp_datagram(socket, &connection.disconnect()?);
                return Ok(());
            }
            match commands.try_recv() {
                Ok(UdpCommand::Payload(payload)) => transport.queue_payload(&payload)?,
                Ok(UdpCommand::Close) | Err(TryRecvError::Disconnected) => {
                    let _ = send_udp_datagram(socket, &connection.disconnect()?);
                    return Ok(());
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        let now = Instant::now();
        if now >= next_heartbeat {
            send_udp_datagram(socket, &heartbeat)?;
            next_heartbeat = now + UDP_HEARTBEAT_INTERVAL;
        }

        let transport_deadline = loop {
            if stop_requested.load(Ordering::Acquire) {
                let _ = send_udp_datagram(socket, &connection.disconnect()?);
                return Ok(());
            }
            match transport.poll_output(now)? {
                BcUdpOutput::Datagram(datagram) => {
                    send_udp_datagram(socket, &datagram)?;
                }
                BcUdpOutput::Payload(payload) => match payloads.try_send(Ok(payload)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        anyhow::bail!("BCUDP payload queue is full")
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        anyhow::bail!("BCUDP payload receiver stopped")
                    }
                },
                BcUdpOutput::Timeout(deadline) => break deadline,
            }
        };

        // Cap each recv drain below `UDP_PAYLOAD_QUEUE_CAPACITY` so bursty IDR frames flush out.
        const MAX_UDP_RECV_BATCH: usize = 16;
        let mut received_count = 0usize;
        while received_count < MAX_UDP_RECV_BATCH {
            match socket.recv(&mut datagram) {
                Ok(read) => {
                    received_count += 1;
                    tracing::trace!(
                        bytes = read,
                        magic = ?&datagram[..read.min(4)],
                        "BCUDP datagram received"
                    );
                    transport.handle_datagram(&datagram[..read])?;
                }
                Err(error) if is_transient_udp_error(&error) => break,
                Err(error) => return Err(error.into()),
            }
        }
        if received_count > 0 {
            continue;
        }

        let timeout = transport_deadline
            .min(next_heartbeat)
            .saturating_duration_since(now)
            .min(UDP_HEARTBEAT_INTERVAL);
        if mode == PollMode::Oneshot {
            poller.modify_with_mode(socket, PollEvent::readable(BAICHUAN_POLL_KEY), mode)?;
        }
        events.clear();
        poller.wait(&mut events, Some(timeout))?;
    }
}

struct StreamEntry {
    stream_id: Option<u32>,
    kind: StreamKind,
    stats: IngressStats,
    prev: IngressSnapshot,
    audio_codec: Option<AudioEncoding>,
    meta: VideoMeta,
    timestamps: SessionTimestampNormalizer,
    media_deadline: Option<Instant>,
    keyframe_deadline: Option<Instant>,
}

struct PreSubscribeWatchdog {
    main_deadline: Option<Instant>,
    sub_deadline: Option<Instant>,
}

impl PreSubscribeWatchdog {
    fn new(enable_main: bool, enable_sub: bool, now: Instant) -> Self {
        Self {
            main_deadline: enable_main.then_some(now + MEDIA_IDLE_TIMEOUT),
            sub_deadline: enable_sub.then_some(now + MEDIA_IDLE_TIMEOUT),
        }
    }

    const fn mark_subscribed(&mut self, kind: StreamKind) {
        match kind {
            StreamKind::Main => self.main_deadline = None,
            StreamKind::Sub => self.sub_deadline = None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        match (self.main_deadline, self.sub_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn expired_stream(&self, now: Instant) -> Option<StreamKind> {
        if self.main_deadline.is_some_and(|deadline| now >= deadline) {
            Some(StreamKind::Main)
        } else if self.sub_deadline.is_some_and(|deadline| now >= deadline) {
            Some(StreamKind::Sub)
        } else {
            None
        }
    }
}

const fn map_baichuan_audio_codec(codec: BcAudioCodec) -> Option<AudioCodec> {
    match codec {
        BcAudioCodec::Aac => Some(AudioCodec::Aac),
        BcAudioCodec::G711Alaw => Some(AudioCodec::G711Alaw),
        BcAudioCodec::G711Ulaw => Some(AudioCodec::G711Ulaw),
        _ => None,
    }
}

const fn live_webrtc_audio_codec(codec: AudioCodec) -> Option<WebRtcAudioCodec> {
    match codec {
        AudioCodec::Aac => Some(WebRtcAudioCodec::Aac),
        AudioCodec::G711Alaw => Some(WebRtcAudioCodec::G711Alaw),
        AudioCodec::G711Ulaw => Some(WebRtcAudioCodec::G711Ulaw),
        AudioCodec::Adpcm => None,
    }
}

impl StreamEntry {
    fn observe_audio(
        &mut self,
        camera_ip: IpAddr,
        codec: BcAudioCodec,
        bytes: usize,
        preferred_kind: StreamKind,
        retains_event_audio: impl FnOnce(StreamKind) -> bool,
    ) -> Option<AudioCodec> {
        let frame_codec = map_baichuan_audio_codec(codec);
        let encoding = match codec {
            BcAudioCodec::Aac => AudioEncoding::AAC,
            BcAudioCodec::G711Alaw | BcAudioCodec::G711Ulaw => AudioEncoding::G711,
            other => AudioEncoding::Unknown(format!("{other:?}")),
        };
        if self.audio_codec.is_none() {
            tracing::debug!(ip = %camera_ip, stream = %self.kind, codec = %encoding, "first audio frame received");
        }
        self.audio_codec = Some(encoding);
        self.stats.on_audio_frame(bytes);
        if self.kind == preferred_kind || retains_event_audio(self.kind) {
            frame_codec
        } else {
            None
        }
    }
}

fn publish_live_reolink_audio(
    live: Option<&Publisher>,
    camera_ip: IpAddr,
    audio_stream: StreamKind,
    codec: BcAudioCodec,
    duration: Duration,
    received_at: Instant,
    bytes: &bytes::Bytes,
) -> bool {
    let Some(live) = live else {
        return false;
    };
    let Some(fc) = map_baichuan_audio_codec(codec) else {
        return false;
    };
    let Some(web_codec) = live_webrtc_audio_codec(fc) else {
        return false;
    };
    live.publish_audio(
        Source {
            camera_ip,
            stream: audio_stream,
        },
        WebRtcAudioFrame {
            codec: web_codec,
            sample_rate_hz: fc.default_sample_rate(),
            channel_count: 1,
            duration: Some(duration),
            timestamp: None,
            received_at,
            data: bytes.clone(),
        },
    );
    true
}

fn reset_stream_bindings(streams: &mut [StreamEntry]) {
    for entry in streams {
        entry.stream_id = None;
        entry.audio_codec = None;
        entry.timestamps.begin_session();
        entry.media_deadline = None;
        entry.keyframe_deadline = None;
        entry.prev = entry.stats.snapshot();
    }
}

fn bind_stream_entry(
    streams: &mut Vec<StreamEntry>,
    stream_id: u32,
    kind: StreamKind,
    expected_meta: VideoMeta,
    now: Instant,
) -> &mut StreamEntry {
    if let Some(index) = streams.iter().position(|entry| entry.kind == kind) {
        let entry = &mut streams[index];
        if entry.stream_id != Some(stream_id) {
            entry.stream_id = Some(stream_id);
            entry.timestamps.begin_session();
            entry.stats.on_connect();
            entry.media_deadline = Some(now + MEDIA_IDLE_TIMEOUT);
            entry.keyframe_deadline = Some(now + KEYFRAME_IDLE_TIMEOUT);
        }
        return entry;
    }

    let mut stats = IngressStats::new();
    stats.on_connect();
    let prev = stats.snapshot();
    streams.push(StreamEntry {
        stream_id: Some(stream_id),
        kind,
        stats,
        prev,
        audio_codec: None,
        meta: expected_meta,
        timestamps: SessionTimestampNormalizer::new(),
        media_deadline: Some(now + MEDIA_IDLE_TIMEOUT),
        keyframe_deadline: Some(now + KEYFRAME_IDLE_TIMEOUT),
    });
    streams
        .last_mut()
        .expect("stream entry was pushed immediately before borrowing it")
}

fn note_video_progress(entry: &mut StreamEntry, now: Instant, is_keyframe: bool) {
    entry.media_deadline = Some(now + MEDIA_IDLE_TIMEOUT);
    if is_keyframe || entry.keyframe_deadline.is_none() {
        entry.keyframe_deadline = Some(now + KEYFRAME_IDLE_TIMEOUT);
    }
}

fn merge_video_meta(meta: &mut VideoMeta, width: u32, height: u32, framerate: f64) {
    if width > 0 {
        meta.width = width;
    }
    if height > 0 {
        meta.height = height;
    }
    if framerate > 0.0 {
        meta.framerate = framerate;
    }
}

fn update_stream_info(entry: &mut StreamEntry, width: u32, height: u32, framerate: f64) {
    merge_video_meta(&mut entry.meta, width, height, framerate);
    entry.stats.set_stream_info(
        entry.meta.encoding.clone(),
        entry.meta.width,
        entry.meta.height,
        entry.meta.framerate,
    );
}

fn update_stream_info_by_kind(
    streams: &mut [StreamEntry],
    kind: StreamKind,
    width: u32,
    height: u32,
    framerate: f64,
) {
    if let Some(entry) = streams.iter_mut().find(|entry| entry.kind == kind) {
        update_stream_info(entry, width, height, framerate);
    }
}

fn infer_supported_fps(measured_fps: f64, candidates: &[f64]) -> Option<f64> {
    let expected_fps = candidates.iter().copied().min_by(|left, right| {
        (left - measured_fps)
            .abs()
            .total_cmp(&(right - measured_fps).abs())
    })?;
    let relative_error = (expected_fps - measured_fps).abs() / expected_fps;
    (relative_error <= 0.2).then_some(expected_fps)
}

fn next_media_deadline(streams: &[StreamEntry]) -> Option<Instant> {
    streams
        .iter()
        .flat_map(|entry| [entry.media_deadline, entry.keyframe_deadline])
        .flatten()
        .min()
}

fn expired_media_stream(streams: &[StreamEntry], now: Instant) -> Option<StreamKind> {
    streams
        .iter()
        .find(|entry| {
            entry.media_deadline.is_some_and(|deadline| now >= deadline)
                || entry
                    .keyframe_deadline
                    .is_some_and(|deadline| now >= deadline)
        })
        .map(|entry| entry.kind)
}

const IDLE_SLEEP_POLL_INTERVAL: Duration = Duration::from_millis(200);
const ACTIVE_DEMAND_POLL_INTERVAL: Duration = Duration::from_millis(500);
const INITIAL_WAKE_REPORT_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionOutcome {
    Shutdown,
    IdleSleep,
}

pub(crate) struct ReolinkLoop {
    pub camera_ip: IpAddr,
    pub baichuan_port: u16,
    pub camera_name: Option<String>,
    pub camera_brand: Option<String>,
    pub camera_uid: Option<String>,
    pub username: String,
    pub password: String,
    pub transport: CameraTransport,
    pub channel: u8,
    pub enable_main: bool,
    pub enable_sub: bool,
    pub main_expected_width: u32,
    pub main_expected_height: u32,
    pub main_expected_fps: f64,
    pub sub_expected_width: u32,
    pub sub_expected_height: u32,
    pub sub_expected_fps: f64,
    pub record_generic_motion_events: bool,
    pub storage: Option<StorageHandle>,
    pub live: Option<Publisher>,
    pub health: HealthRegistry,
    pub tx: SyncSender<KeepPeekEvent>,
    pub shutdown: Shutdown,
    pub battery_wake: Option<BatteryWakeHandle>,
    pub sleep_when_idle: bool,
    pub recording_demand: Option<RecordingDemand>,
    pub wake_registry: Option<WakeRegistry>,
}

impl ReolinkLoop {
    pub fn run(self) {
        let camera_id = self
            .camera_name
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| self.camera_ip.to_string());
        let storage_label = self.storage_label();
        let span = tracing::info_span!(
            "reolink_session",
            camera_id = %camera_id,
            camera_ip = %self.camera_ip,
            channel = self.channel,
            transport = ?self.transport,
        );
        let _guard = span.enter();
        let mut streams: Vec<StreamEntry> = Vec::new();
        let mut active_motion = HashMap::new();
        let mut doorbell_press = events::DoorbellPressState::default();

        let mut was_sleeping = false;
        let mut needs_sleep_reset = false;
        while !self.shutdown.is_cancelled() {
            if self.sleep_when_idle && !self.has_live_demand(&storage_label) {
                self.enter_idle_sleep(&mut streams, &mut was_sleeping, &mut needs_sleep_reset);
                if self.shutdown.wait_timeout(IDLE_SLEEP_POLL_INTERVAL) {
                    break;
                }
                continue;
            }
            if was_sleeping {
                was_sleeping = false;
                self.health.note_session_started(self.camera_ip);
                tracing::info!(
                    ip = %self.camera_ip,
                    storage_label = %storage_label,
                    "waking sleeping battery camera on demand",
                );
            }
            match self.run_session(&mut streams, &mut active_motion, &mut doorbell_press) {
                Ok(SessionOutcome::Shutdown) => break,
                Ok(SessionOutcome::IdleSleep) => {
                    needs_sleep_reset = false;
                    end_active_motion_events(&self.tx, &mut active_motion, unix_time_ms());
                    doorbell_press.clear();
                    // ponytail: Reset stats across intentional battery sleep so waking does not
                    // carry pre-sleep reports or sleep-gap frame deltas into the new session.
                    streams.clear();
                    self.health.remove(self.camera_ip);
                }
                Err(error) => {
                    needs_sleep_reset = true;
                    end_active_motion_events(&self.tx, &mut active_motion, unix_time_ms());
                    doorbell_press.clear();
                    tracing::warn!(
                        ip = %self.camera_ip,
                        error = %error,
                        delay_secs = RECONNECT_DELAY.as_secs(),
                        "reconnecting baichuan session",
                    );
                    self.report_session_error(&mut streams, &error);
                    if self.shutdown.wait_timeout(RECONNECT_DELAY) {
                        break;
                    }
                }
            }
        }

        end_active_motion_events(&self.tx, &mut active_motion, unix_time_ms());
    }

    fn enter_idle_sleep(
        &self,
        streams: &mut Vec<StreamEntry>,
        was_sleeping: &mut bool,
        needs_sleep_reset: &mut bool,
    ) {
        if !*was_sleeping {
            *was_sleeping = true;
            if *needs_sleep_reset {
                *needs_sleep_reset = false;
                // ponytail: Clear pre-sleep stats and error state if a wake attempt errored
                // before demand ended so idle sleep does not retain stale StreamError status.
                streams.clear();
                self.health.remove(self.camera_ip);
                let _ = self.tx.send(KeepPeekEvent::BatterySleeping {
                    camera_ip: self.camera_ip,
                });
            }
        }
    }

    pub(crate) fn has_live_demand(&self, storage_label: &str) -> bool {
        if !self.sleep_when_idle {
            return true;
        }
        let main_label = format!("{storage_label}/main");
        let sub_label = format!("{storage_label}/sub");
        let ip_label = self.camera_ip.to_string();
        self.has_live_demand_for(&main_label, &sub_label, &ip_label)
    }

    fn has_live_demand_for(&self, main_label: &str, sub_label: &str, ip_label: &str) -> bool {
        if !self.sleep_when_idle {
            return true;
        }
        let viewer_active = self.recording_demand.as_ref().is_some_and(|demand| {
            demand.is_live_active(main_label) || demand.is_live_active(sub_label)
        });
        let wake_active = self
            .wake_registry
            .as_ref()
            .is_some_and(|registry| registry.is_wake_active(self.camera_ip));
        // UNTESTED ON HARDWARE: keeps a woken battery camera online while talkback is armed.
        let talkback_active = self
            .live
            .as_ref()
            .is_some_and(|live| live.talkback_is_armed(ip_label));
        viewer_active || wake_active || talkback_active
    }

    fn close_session_cleanly(
        &self,
        session: &mut BcSession,
        wire: &mut dyn BaichuanTransport,
        out_buf: &mut Vec<u8>,
        active_ids: &[u32],
        speaker: &mut SpeakerSessionGuard<'_>,
        logout: bool,
    ) {
        for &id in active_ids {
            let _ =
                session.handle_input(Input::Command(Command::UnsubscribeStream { stream_id: id }));
        }
        let camera_id = self.camera_ip.to_string();
        let _ = speaker.fail(session, self.live.as_ref(), &camera_id);
        if logout {
            let _ = session.handle_input(Input::Command(Command::Logout));
        }
        let _ = drain_outputs_simple(session, wire, out_buf);
        let _ = wire.close();
        if let (Some(uid), Some(wake)) = (&self.camera_uid, &self.battery_wake) {
            wake.note_media_disconnected(uid);
        }
    }

    fn enabled_streams(&self) -> [Option<StreamKind>; 2] {
        [
            self.enable_main.then_some(StreamKind::Main),
            self.enable_sub.then_some(StreamKind::Sub),
        ]
    }

    fn report_session_error(&self, streams: &mut [StreamEntry], error: &anyhow::Error) {
        let error = error.to_string();
        for kind in self.enabled_streams().into_iter().flatten() {
            if let Some(entry) = streams.iter_mut().find(|entry| entry.kind == kind) {
                entry.stats.on_error();
            }
            let _ = self.tx.send(KeepPeekEvent::StreamError {
                camera_ip: self.camera_ip,
                stream: kind,
                error: error.clone(),
            });
        }
    }

    fn storage_label(&self) -> String {
        self.camera_name
            .clone()
            .unwrap_or_else(|| self.camera_ip.to_string())
    }

    fn finish_idle_sleep(
        &self,
        session: &mut BcSession,
        wire: &mut dyn BaichuanTransport,
        out_buf: &mut Vec<u8>,
        active_ids: &[u32],
        speaker: &mut SpeakerSessionGuard<'_>,
        streams: &mut [StreamEntry],
    ) -> SessionOutcome {
        tracing::info!(
            ip = %self.camera_ip,
            stats = ?session.stats(),
            "returning battery camera baichuan session to idle sleep",
        );
        self.close_session_cleanly(session, wire, out_buf, active_ids, speaker, true);
        reset_stream_bindings(streams);
        let _ = self.tx.send(KeepPeekEvent::BatterySleeping {
            camera_ip: self.camera_ip,
        });
        SessionOutcome::IdleSleep
    }

    fn run_session(
        &self,
        streams: &mut Vec<StreamEntry>,
        active_motion: &mut HashMap<String, String>,
        doorbell_press: &mut events::DoorbellPressState,
    ) -> anyhow::Result<SessionOutcome> {
        reset_stream_bindings(streams);
        if let Some(live) = &self.live {
            live.reset_camera_timing(self.camera_ip);
        }
        let camera_id = self.camera_ip.to_string();
        if let Some(storage) = &self.storage {
            storage.reset_event_recording(&camera_id);
        }
        let storage_label = self.storage_label();
        let addr = SocketAddr::new(self.camera_ip, self.baichuan_port);
        tracing::debug!(
            ip = %self.camera_ip,
            sub_enabled = self.enable_sub,
            "baichuan connecting to {}:{}",
            self.camera_ip,
            self.baichuan_port,
        );

        let mut wire: Box<dyn BaichuanTransport> = match self.transport {
            CameraTransport::Tcp => Box::new(TcpBaichuanTransport::connect(addr)?),
            CameraTransport::Udp => Box::new(UdpBaichuanTransport::connect(
                self.camera_ip,
                self.camera_uid
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("BCUDP requires the camera UID"))?,
                self.battery_wake.as_ref(),
                &self.shutdown,
            )?),
        };

        let now = Instant::now();
        let config = BcSessionConfig {
            role: Role::Client,
            keepalive_channel: self.channel,
            // Reconnect the transport on media silence instead of relogging in-band.
            relogin_interval: Duration::from_secs(86400),
            stream_watchdog_interval: MEDIA_IDLE_TIMEOUT,
            ..BcSessionConfig::default_client()
        };
        let mut session = BcSession::new(config, now);

        let requested_enc = if self.transport == CameraTransport::Udp {
            EncryptionMode::FullAes
        } else {
            EncryptionMode::BcEncrypt
        };
        session.handle_input(Input::Command(Command::Login(LoginParams::new(
            &self.username,
            &self.password,
            requested_enc,
        ))))?;

        let mut out_buf = vec![0u8; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
        let mut deadline = drain_outputs_simple(&mut session, wire.as_mut(), &mut out_buf)?;

        let mut tcp_buf = vec![0u8; 64 * 1024];
        let mut main_meta = VideoMeta {
            encoding: VideoEncoding::H265,
            width: self.main_expected_width,
            height: self.main_expected_height,
            framerate: self.main_expected_fps,
        };
        let mut sub_meta = VideoMeta {
            encoding: VideoEncoding::H265,
            width: self.sub_expected_width,
            height: self.sub_expected_height,
            framerate: self.sub_expected_fps,
        };
        let mut pending_metadata = HashMap::<u32, StreamMetadata>::new();
        let mut main_framerates = Vec::new();
        let mut sub_framerates = Vec::new();
        let mut active_ids: Vec<u32> = Vec::new();
        let mut last_report = Instant::now();
        let mut first_media_at: Option<Instant> = None;
        let mut initial_report_sent = false;
        let expected_stream_count = usize::from(self.enable_main) + usize::from(self.enable_sub);
        let mut pending_snapshots = VecDeque::<Vec<String>>::new();
        let mut snapshot_in_flight = false;
        let mut event_gate = events::Gate::default();
        let mut speaker = SpeakerSessionGuard {
            talkback: speaker::Talkback::new(self.channel),
            live: self.live.as_ref(),
            camera_id: &camera_id,
        };
        let mut pre_subscribe =
            PreSubscribeWatchdog::new(self.enable_main, self.enable_sub, Instant::now());
        let main_demand_label = format!("{storage_label}/main");
        let sub_demand_label = format!("{storage_label}/sub");
        let ip_demand_label = self.camera_ip.to_string();
        let main_recording_identity = RecordingStreamIdentity::new(
            camera_id.clone(),
            StreamKind::Main.to_string(),
            &storage_label,
        );
        let sub_recording_identity = RecordingStreamIdentity::new(
            camera_id.clone(),
            StreamKind::Sub.to_string(),
            &storage_label,
        );

        loop {
            if self.shutdown.is_cancelled() {
                tracing::info!(
                    ip = %self.camera_ip,
                    stats = ?session.stats(),
                    "shutting down baichuan session",
                );
                self.close_session_cleanly(
                    &mut session,
                    wire.as_mut(),
                    &mut out_buf,
                    &active_ids,
                    &mut speaker,
                    false,
                );
                return Ok(SessionOutcome::Shutdown);
            }

            if self.sleep_when_idle
                && !self.has_live_demand_for(
                    &main_demand_label,
                    &sub_demand_label,
                    &ip_demand_label,
                )
            {
                return Ok(self.finish_idle_sleep(
                    &mut session,
                    wire.as_mut(),
                    &mut out_buf,
                    &active_ids,
                    &mut speaker,
                    streams,
                ));
            }

            let base_deadline = next_media_deadline(streams)
                .into_iter()
                .chain(pre_subscribe.next_deadline())
                .chain(std::iter::once(deadline))
                .min()
                .unwrap_or(deadline);
            let receive_deadline = if self.sleep_when_idle {
                base_deadline.min(Instant::now() + ACTIVE_DEMAND_POLL_INTERVAL)
            } else {
                base_deadline
            };
            let received = wire.receive(receive_deadline, &mut tcp_buf)?;
            let now = Instant::now();
            if let Some(read) = received {
                match session.handle_input(Input::TcpData(now, &tcp_buf[..read])) {
                    Ok(()) => {}
                    Err(reo_proto::BcError::XmlParse(msg)) => {
                        tracing::warn!(ip = %self.camera_ip, msg, "ignoring XML parse error");
                    }
                    Err(error) => return Err(error.into()),
                }
            }

            session.handle_input(Input::Timeout(now))?;
            if self.poll_event_policy(&mut event_gate, active_motion, &mut session) {
                events::invalidate_snapshots(&mut pending_snapshots, snapshot_in_flight);
            }

            loop {
                match session.poll_output(&mut out_buf) {
                    Ok(Output::TcpSend { data }) => {
                        wire.send(data)?;
                    }
                    Ok(Output::Event(event)) => match event {
                        Event::LoggedIn(result) => {
                            tracing::debug!(
                                ip = %self.camera_ip,
                                model = %result.camera_identity.model,
                                firmware = %result.camera_identity.firmware,
                                sub_enabled = self.enable_sub,
                                "baichuan logged in",
                            );
                            if self.sleep_when_idle {
                                self.health.note_session_started(self.camera_ip);
                            }

                            if self.enable_main {
                                session.handle_input(Input::Command(Command::SubscribeStream(
                                    StreamSubscription {
                                        channel: self.channel,
                                        stream_type: StreamType::Main,
                                        expected_width: self.main_expected_width,
                                        expected_height: self.main_expected_height,
                                    },
                                )))?;
                            }

                            if self.enable_sub {
                                session.handle_input(Input::Command(Command::SubscribeStream(
                                    StreamSubscription {
                                        channel: self.channel,
                                        stream_type: StreamType::Sub,
                                        expected_width: self.sub_expected_width,
                                        expected_height: self.sub_expected_height,
                                    },
                                )))?;
                            }

                            session.handle_input(Input::Command(Command::Video(
                                VideoCommand::GetStreamCatalog,
                            )))?;
                            session.handle_input(Input::Command(Command::Video(
                                VideoCommand::GetCompression {
                                    channel: self.channel,
                                },
                            )))?;

                            event_gate.logged_in();
                        }
                        Event::StreamSubscribed {
                            stream_id,
                            channel,
                            stream_type,
                        } => {
                            if stream_type == StreamType::Extern {
                                if channel == self.channel {
                                    speaker.subscribed(stream_id, &mut session)?;
                                }
                                continue;
                            }
                            let kind = match stream_type {
                                StreamType::Main => StreamKind::Main,
                                StreamType::Sub => StreamKind::Sub,
                                StreamType::Extern => unreachable!("external stream handled above"),
                            };
                            if channel != self.channel {
                                continue;
                            }

                            if !active_ids.contains(&stream_id) {
                                active_ids.push(stream_id);
                            }

                            let expected_meta = match kind {
                                StreamKind::Main => main_meta.clone(),
                                StreamKind::Sub => sub_meta.clone(),
                            };
                            if streams.iter().any(|entry| {
                                entry.kind == kind
                                    && entry
                                        .stream_id
                                        .is_some_and(|previous| previous != stream_id)
                            }) && let Some(storage) = &self.storage
                            {
                                storage.reset_event_recording(&camera_id);
                            }
                            let entry =
                                bind_stream_entry(streams, stream_id, kind, expected_meta, now);
                            pre_subscribe.mark_subscribed(kind);
                            if let Some(info) = pending_metadata.remove(&stream_id) {
                                update_stream_info(entry, info.width, info.height, info.fps as f64);
                            } else {
                                update_stream_info(entry, 0, 0, 0.0);
                            }

                            let _ = self.tx.send(KeepPeekEvent::StreamConnected {
                                camera_ip: self.camera_ip,
                                stream: kind,
                            });

                            tracing::info!(
                                ip = %self.camera_ip,
                                channel,
                                stream_id,
                                stream = %kind,
                                codec = %entry.meta.encoding,
                                width = entry.meta.width,
                                height = entry.meta.height,
                                fps = entry.meta.framerate,
                                transport = ?self.transport,
                                "subscribed stream",
                            );
                        }
                        Event::Talk(event) => {
                            speaker.observe(event, &mut session, self.live.as_ref(), &camera_id)?;
                        }
                        Event::LoginFailed(status) => {
                            return Err(anyhow::anyhow!(
                                "baichuan login failed (status 0x{status:X})"
                            ));
                        }
                        Event::StreamMetadata { stream_id, info } => {
                            tracing::debug!(
                                stream_id,
                                width = info.width,
                                height = info.height,
                                fps = info.fps,
                                "baichuan stream metadata",
                            );
                            if let Some(entry) = streams
                                .iter_mut()
                                .find(|entry| entry.stream_id == Some(stream_id))
                            {
                                update_stream_info(entry, info.width, info.height, info.fps as f64);
                            } else {
                                pending_metadata.insert(stream_id, info);
                            }
                        }
                        Event::Video(VideoEvent::StreamCatalog(info)) => {
                            merge_video_meta(
                                &mut main_meta,
                                info.main_width,
                                info.main_height,
                                0.0,
                            );
                            merge_video_meta(&mut sub_meta, info.sub_width, info.sub_height, 0.0);
                            update_stream_info_by_kind(
                                streams,
                                StreamKind::Main,
                                info.main_width,
                                info.main_height,
                                0.0,
                            );
                            update_stream_info_by_kind(
                                streams,
                                StreamKind::Sub,
                                info.sub_width,
                                info.sub_height,
                                0.0,
                            );
                            main_framerates = info
                                .main_framerates
                                .iter()
                                .copied()
                                .map(f64::from)
                                .collect();
                            sub_framerates =
                                info.sub_framerates.iter().copied().map(f64::from).collect();
                            if main_framerates.is_empty() && info.main_default_fps > 0 {
                                main_framerates.push(info.main_default_fps as f64);
                            }
                            if sub_framerates.is_empty() && info.sub_default_fps > 0 {
                                sub_framerates.push(info.sub_default_fps as f64);
                            }
                        }
                        Event::Video(VideoEvent::Compression(profiles)) => {
                            for (kind, info) in [
                                (StreamKind::Main, profiles.main),
                                (StreamKind::Sub, profiles.sub),
                            ] {
                                let Some(info) = info else {
                                    continue;
                                };
                                let meta = match kind {
                                    StreamKind::Main => &mut main_meta,
                                    StreamKind::Sub => &mut sub_meta,
                                };
                                merge_video_meta(
                                    meta,
                                    info.resolution_width,
                                    info.resolution_height,
                                    info.fps as f64,
                                );
                                update_stream_info_by_kind(
                                    streams,
                                    kind,
                                    info.resolution_width,
                                    info.resolution_height,
                                    info.fps as f64,
                                );
                            }
                        }
                        Event::VideoFrame {
                            stream_id,
                            codec,
                            is_keyframe,
                            data,
                            timestamp,
                            ..
                        } => {
                            let (encoding, frame_codec) = match codec {
                                BcVideoCodec::H264 => (VideoEncoding::H264, VideoCodec::H264),
                                BcVideoCodec::H265 => (VideoEncoding::H265, VideoCodec::H265),
                            };

                            let Some(entry) = streams
                                .iter_mut()
                                .find(|entry| entry.stream_id == Some(stream_id))
                            else {
                                tracing::debug!(
                                    ip = %self.camera_ip,
                                    stream_id,
                                    "dropping video frame with unknown stream id",
                                );
                                continue;
                            };

                            let received_at = now;
                            note_video_progress(entry, received_at, is_keyframe);
                            let timestamp = entry.timestamps.normalize(timestamp);
                            let data_len = data.len();
                            if tracing::enabled!(tracing::Level::TRACE) {
                                tracing::trace!(
                                    stream_id,
                                    stream = %entry.kind,
                                    ?frame_codec,
                                    is_keyframe,
                                    bytes = data_len,
                                    pts = ?timestamp,
                                    "reolink video frame",
                                );
                            }
                            entry.meta.encoding = encoding.clone();
                            entry.stats.set_stream_info(
                                encoding,
                                entry.meta.width,
                                entry.meta.height,
                                entry.meta.framerate,
                            );
                            entry.stats.on_video_frame(is_keyframe, data_len);

                            let mut avcc_buf =
                                crate::buffer_pool::take(data.len().saturating_add(16));
                            nal::annexb_to_avcc_into(data, &mut avcc_buf);
                            let avcc = avcc_buf.into_bytes();
                            if let Some(live) = &self.live {
                                live.publish(
                                    Source {
                                        camera_ip: self.camera_ip,
                                        stream: entry.kind,
                                    },
                                    frame_codec,
                                    is_keyframe,
                                    received_at,
                                    Some(timestamp),
                                    avcc.clone(),
                                );
                            }
                            let frame = MediaFrame::Video(VideoFrame {
                                codec: frame_codec,
                                is_keyframe,
                                width: entry.meta.width,
                                height: entry.meta.height,
                                data: avcc,
                            });
                            if let Some(ref storage) = self.storage {
                                let identity = match entry.kind {
                                    StreamKind::Main => main_recording_identity.clone(),
                                    StreamKind::Sub => sub_recording_identity.clone(),
                                };
                                storage.ingest_stream(
                                    identity,
                                    RecordingFrame {
                                        source_rtp: None,
                                        received_at,
                                        timestamp: Some(timestamp),
                                        frame,
                                    },
                                );
                            }
                        }
                        Event::AudioFrame {
                            stream_id,
                            codec,
                            data,
                            duration,
                        } => {
                            let preferred_kind = self
                                .storage
                                .as_ref()
                                .map(|storage| storage.preferred_audio_stream(&camera_id))
                                .and_then(|stream| match stream {
                                    "main" => Some(StreamKind::Main),
                                    "sub" => Some(StreamKind::Sub),
                                    _ => None,
                                })
                                .filter(|kind| streams.iter().any(|entry| entry.kind == *kind))
                                .unwrap_or({
                                    if self.enable_main {
                                        StreamKind::Main
                                    } else {
                                        StreamKind::Sub
                                    }
                                });
                            let Some(entry) = streams
                                .iter_mut()
                                .find(|entry| entry.stream_id == Some(stream_id))
                            else {
                                tracing::debug!(
                                    stream_id,
                                    "dropping audio frame with unknown stream id"
                                );
                                continue;
                            };
                            let audio_stream = entry.kind;
                            let data_len = data.len();
                            let storage_codec = entry.observe_audio(
                                self.camera_ip,
                                codec,
                                data_len,
                                preferred_kind,
                                |kind| {
                                    let stream = match kind {
                                        StreamKind::Main => "main",
                                        StreamKind::Sub => "sub",
                                    };
                                    self.storage.as_ref().is_some_and(|storage| {
                                        storage.retains_event_audio(&camera_id, stream)
                                    })
                                },
                            );
                            let live_supported = self.live.is_some()
                                && map_baichuan_audio_codec(codec)
                                    .and_then(live_webrtc_audio_codec)
                                    .is_some();
                            let ingest_storage = self.storage.is_some() && storage_codec.is_some();
                            if live_supported || ingest_storage {
                                if tracing::enabled!(tracing::Level::TRACE) {
                                    tracing::trace!(
                                        stream_id,
                                        stream = %audio_stream,
                                        ?codec,
                                        bytes = data_len,
                                        ?duration,
                                        "reolink audio frame",
                                    );
                                }
                                let audio_bytes = crate::buffer_pool::copy_bytes(data);
                                // Always publish live audio for every active stream (main and sub)
                                // independently of storage's preferred_audio_stream policy so
                                // EventBoost transitions never leave an advertised main or sub
                                // WebRTC audio variant silent.
                                publish_live_reolink_audio(
                                    self.live.as_ref(),
                                    self.camera_ip,
                                    audio_stream,
                                    codec,
                                    duration,
                                    now,
                                    &audio_bytes,
                                );
                                if let (Some(storage), Some(fc)) = (&self.storage, storage_codec) {
                                    let frame = MediaFrame::Audio(AudioFrame {
                                        codec: fc,
                                        sample_rate: fc.default_sample_rate(),
                                        raw_aac_config: None,
                                        duration,
                                        data: audio_bytes,
                                    });
                                    let identity = match audio_stream {
                                        StreamKind::Main => main_recording_identity.clone(),
                                        StreamKind::Sub => sub_recording_identity.clone(),
                                    };
                                    storage.ingest_stream(
                                        identity,
                                        RecordingFrame {
                                            source_rtp: None,
                                            received_at: now,
                                            timestamp: None,
                                            frame,
                                        },
                                    );
                                }
                            }
                        }
                        Event::Alarm(AlertEvent::MotionAlarmStarted) => {
                            tracing::debug!(ip = %self.camera_ip, "camera motion event subscription active");
                        }
                        Event::Alarm(AlertEvent::AlarmEventList(events)) => {
                            let policy = self.event_policy();
                            if !event_gate.permits(policy) {
                                continue;
                            }
                            let started_event_ids = self.record_alarm_events(
                                &events.events,
                                policy.record_motion,
                                active_motion,
                                doorbell_press,
                            );
                            if !started_event_ids.is_empty() {
                                pending_snapshots.push_back(started_event_ids);
                                if let Err(error) = request_next_snapshot(
                                    &mut session,
                                    self.channel,
                                    &pending_snapshots,
                                    &mut snapshot_in_flight,
                                ) {
                                    let _ = pending_snapshots.pop_front();
                                    tracing::warn!(ip = %self.camera_ip, %error, "unable to request event snapshot");
                                }
                            }
                        }
                        Event::SnapshotData { data } => {
                            if !event_gate.permits(self.event_policy()) {
                                events::invalidate_snapshots(
                                    &mut pending_snapshots,
                                    snapshot_in_flight,
                                );
                            }
                            snapshot_in_flight = false;
                            if let Some(event_ids) = pending_snapshots.pop_front() {
                                for event_id in event_ids {
                                    let _ = self.tx.send(KeepPeekEvent::TimelineEventThumbnail {
                                        camera_id: self.camera_ip.to_string(),
                                        event_id,
                                        jpeg: data.to_vec(),
                                    });
                                }
                            }
                            if let Err(error) = request_next_snapshot(
                                &mut session,
                                self.channel,
                                &pending_snapshots,
                                &mut snapshot_in_flight,
                            ) {
                                let _ = pending_snapshots.pop_front();
                                tracing::warn!(ip = %self.camera_ip, %error, "unable to request event snapshot");
                            }
                        }
                        Event::SnapshotFailed { status } => {
                            if !event_gate.permits(self.event_policy()) {
                                events::invalidate_snapshots(
                                    &mut pending_snapshots,
                                    snapshot_in_flight,
                                );
                            }
                            snapshot_in_flight = false;
                            let event_count =
                                pending_snapshots.pop_front().map_or(0, |ids| ids.len());
                            tracing::warn!(
                                ip = %self.camera_ip,
                                status,
                                event_count,
                                "camera rejected event snapshot",
                            );
                            if let Err(error) = request_next_snapshot(
                                &mut session,
                                self.channel,
                                &pending_snapshots,
                                &mut snapshot_in_flight,
                            ) {
                                let _ = pending_snapshots.pop_front();
                                tracing::warn!(ip = %self.camera_ip, %error, "unable to request event snapshot");
                            }
                        }
                        Event::CommandFailed {
                            msg_id,
                            msg_num,
                            status,
                        } if msg_id == reo_proto::COMMAND_STREAM => {
                            let expected_media =
                                usize::from(self.enable_main) + usize::from(self.enable_sub);
                            let bound_media = streams
                                .iter()
                                .filter(|entry| entry.stream_id.is_some())
                                .count();
                            if speaker.is_subscription_pending() && bound_media >= expected_media {
                                tracing::warn!(
                                    ip = %self.camera_ip,
                                    msg_num,
                                    status,
                                    "camera rejected Reolink talkback external stream"
                                );
                                speaker.subscription_rejected(
                                    &mut session,
                                    self.live.as_ref(),
                                    &camera_id,
                                )?;
                            } else {
                                anyhow::bail!(
                                    "camera rejected stream request {msg_num} with status {status}"
                                );
                            }
                        }
                        Event::CommandFailed {
                            msg_id,
                            msg_num,
                            status,
                        } if msg_id == reo_proto::COMMAND_START_MOTION_ALARM => {
                            tracing::warn!(
                                ip = %self.camera_ip,
                                msg_num,
                                status,
                                "camera rejected motion event subscription",
                            );
                        }
                        Event::CommandFailed {
                            msg_id,
                            msg_num,
                            status,
                        } if msg_id == reo_proto::COMMAND_PING => {
                            anyhow::bail!(
                                "camera rejected keepalive request {msg_num} with status {status}"
                            );
                        }
                        Event::CommandFailed {
                            msg_id,
                            msg_num,
                            status,
                        } if matches!(
                            msg_id,
                            reo_proto::COMMAND_TALK_CAPABILITIES
                                | reo_proto::COMMAND_TALK_CONFIG
                                | reo_proto::COMMAND_TALK
                        ) && speaker.has_active_route() =>
                        {
                            tracing::warn!(
                                ip = %self.camera_ip,
                                msg_id,
                                msg_num,
                                status,
                                "camera rejected Reolink talkback command",
                            );
                            speaker.fail(&mut session, self.live.as_ref(), &camera_id)?;
                        }
                        Event::SessionTimeout => {
                            anyhow::bail!(
                                "baichuan media stream made no progress before its deadline"
                            );
                        }
                        Event::Pong => {}
                        _ => {}
                    },
                    Ok(Output::Timeout(dl)) => {
                        deadline = dl;
                        break;
                    }
                    Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => {
                        out_buf.resize(needed, 0);
                    }
                    Err(reo_proto::BcError::XmlParse(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }

            if let Some(live) = &self.live {
                if let Some(next) = speaker.drive(&mut session, live, &camera_id, now)? {
                    deadline = deadline.min(next);
                }
                speaker.flush(&mut session, &mut out_buf, wire.as_mut(), live, &camera_id)?;
            }

            if self.sleep_when_idle
                && !self.has_live_demand_for(
                    &main_demand_label,
                    &sub_demand_label,
                    &ip_demand_label,
                )
            {
                return Ok(self.finish_idle_sleep(
                    &mut session,
                    wire.as_mut(),
                    &mut out_buf,
                    &active_ids,
                    &mut speaker,
                    streams,
                ));
            }

            let check_at = now;
            if let Some(kind) = pre_subscribe.expired_stream(check_at) {
                anyhow::bail!("baichuan {kind} video stream did not subscribe before its deadline");
            }
            if let Some(kind) = expired_media_stream(streams, check_at) {
                anyhow::bail!(
                    "baichuan {kind} video stream made no media progress before its deadline"
                );
            }

            if self.sleep_when_idle
                && !initial_report_sent
                && first_media_at.is_none()
                && expected_stream_count > 0
                && streams.len() >= expected_stream_count
                && streams.iter().all(|entry| entry.stats.video_keyframes > 0)
            {
                first_media_at = Some(check_at);
                for entry in streams.iter_mut() {
                    entry.prev = entry.stats.snapshot();
                }
            }

            let initial_wake_report_due = self.sleep_when_idle
                && !initial_report_sent
                && first_media_at.is_some_and(|started| {
                    check_at.saturating_duration_since(started) >= INITIAL_WAKE_REPORT_WINDOW
                });
            if (check_at.saturating_duration_since(last_report) >= REPORT_INTERVAL
                || initial_wake_report_due)
                && !streams.is_empty()
            {
                initial_report_sent = true;
                last_report = check_at;
                tracing::debug!(ip = %self.camera_ip, stats = ?session.stats(), "baichuan session stats");
                let mut stream_reports = Vec::new();
                let mut local_sub_audio = None;
                for entry in streams.iter_mut() {
                    let snap = entry.stats.snapshot();
                    let rates = snap.rates_since(&entry.prev);
                    if entry.meta.framerate <= 0.0 {
                        let candidates = match entry.kind {
                            StreamKind::Main => &main_framerates,
                            StreamKind::Sub => &sub_framerates,
                        };
                        if let Some(expected_fps) = infer_supported_fps(rates.video_fps, candidates)
                        {
                            update_stream_info(entry, 0, 0, expected_fps);
                        }
                    }
                    stream_reports.push(video_report(
                        entry.kind,
                        &snap,
                        &rates,
                        entry.stats.codec.as_ref(),
                        entry.stats.width,
                        entry.stats.height,
                        entry.stats.expected_fps,
                    ));
                    if let Some(mut audio) = audio_report(
                        &snap,
                        &rates,
                        entry
                            .audio_codec
                            .as_ref()
                            .map(ToString::to_string)
                            .as_deref(),
                    ) {
                        match entry.kind {
                            StreamKind::Main => stream_reports.push(audio),
                            StreamKind::Sub => {
                                audio.kind = "audio_sub".into();
                                local_sub_audio = Some(audio);
                            }
                        }
                    }
                    entry.prev = snap;
                }
                let mut report = CameraReport {
                    ip: self.camera_ip,
                    name: self.camera_name.clone(),
                    brand: self.camera_brand.clone(),
                    port: self.baichuan_port,
                    streams: stream_reports,
                };
                log_camera_report(&report);
                report.streams.extend(local_sub_audio);
                self.health.publish(report);
            }
        }
    }
}

fn normalize_alarm_kind(kind: &str) -> String {
    let normalized = kind.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "1" | "true" | "md" | "motion" => "motion".to_owned(),
        "people" | "person" => "person".to_owned(),
        "dog_cat" | "dogcat" | "animal" => "animal".to_owned(),
        "car" | "vehicle" => "vehicle".to_owned(),
        "package" => "package".to_owned(),
        "visitor" | "doorbell" | "doorbell_press" => "doorbell_press".to_owned(),
        other => other.to_owned(),
    }
}

fn alarm_event_kinds(data: &AlarmEventData, record_generic_motion_events: bool) -> Vec<String> {
    if !data.is_active() {
        return Vec::new();
    }
    let legacy_alarm_type = if data.status.is_empty() {
        data.alarm_type.as_str()
    } else {
        ""
    };
    let mut kinds = Vec::with_capacity(4);
    for value in [
        data.status.as_str(),
        legacy_alarm_type,
        data.ai_types.as_str(),
    ] {
        for kind in value.split(',').map(str::trim) {
            if kind.is_empty()
                || kind.eq_ignore_ascii_case("none")
                || kind == "0"
                || kind.eq_ignore_ascii_case("false")
            {
                continue;
            }
            let kind = normalize_alarm_kind(kind);
            if (record_generic_motion_events || kind != "motion")
                && matches!(
                    kind.as_str(),
                    "motion" | "person" | "animal" | "vehicle" | "package" | "doorbell_press"
                )
                && !kinds.contains(&kind)
            {
                kinds.push(kind);
            }
        }
    }
    kinds
}

struct SpeakerSessionGuard<'a> {
    talkback: speaker::Talkback,
    live: Option<&'a Publisher>,
    camera_id: &'a str,
}

impl std::ops::Deref for SpeakerSessionGuard<'_> {
    type Target = speaker::Talkback;

    fn deref(&self) -> &Self::Target {
        &self.talkback
    }
}

impl std::ops::DerefMut for SpeakerSessionGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.talkback
    }
}

impl Drop for SpeakerSessionGuard<'_> {
    fn drop(&mut self) {
        self.talkback
            .retire_on_disconnect(self.live, self.camera_id);
    }
}

fn end_active_motion_events(
    tx: &SyncSender<KeepPeekEvent>,
    active_motion: &mut HashMap<String, String>,
    end_time_ms: i64,
) {
    for event_id in active_motion.drain().map(|(_, event_id)| event_id) {
        let _ = tx.send(KeepPeekEvent::TimelineEventEnded {
            id: event_id,
            end_time_ms,
        });
    }
}

fn request_next_snapshot(
    session: &mut BcSession,
    channel: u8,
    pending_snapshots: &VecDeque<Vec<String>>,
    snapshot_in_flight: &mut bool,
) -> Result<(), reo_proto::BcError> {
    if *snapshot_in_flight || pending_snapshots.is_empty() {
        return Ok(());
    }
    session.handle_input(Input::Command(Command::Snapshot(SnapshotRequest {
        channel,
    })))?;
    *snapshot_in_flight = true;
    Ok(())
}

fn random_event_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn unix_time_ms() -> i64 {
    let milliseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    i64::try_from(milliseconds).unwrap_or(i64::MAX)
}

fn drain_outputs_simple(
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    buf: &mut Vec<u8>,
) -> anyhow::Result<Instant> {
    loop {
        match session.poll_output(buf) {
            Ok(Output::TcpSend { data }) => {
                wire.send(data)?;
            }
            Ok(Output::Event(_)) => {}
            Ok(Output::Timeout(deadline)) => return Ok(deadline),
            Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => {
                buf.resize(needed, 0);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcudp_discovery_observes_pre_cancelled_shutdown() {
        let shutdown = Shutdown::new();
        shutdown.cancel();

        let result = UdpBaichuanTransport::connect(
            "192.0.2.1".parse().unwrap(),
            "camera-uid",
            None,
            &shutdown,
        );

        let Err(error) = result else {
            panic!("cancelled BCUDP discovery unexpectedly connected");
        };
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn bcudp_stop_does_not_wait_for_command_queue_capacity() {
        let (commands, command_receiver) = mpsc::sync_channel(1);
        commands.send(UdpCommand::Payload(Vec::new())).unwrap();
        let (_payload_sender, payloads) = mpsc::sync_channel(1);
        let mut transport = UdpBaichuanTransport {
            commands,
            payloads,
            poller: Arc::new(Poller::new().unwrap()),
            stop_requested: Arc::new(AtomicBool::new(false)),
            thread: Some(std::thread::spawn(|| {})),
        };
        let (started_sender, started_receiver) = mpsc::sync_channel(1);
        let (stopped_sender, stopped_receiver) = mpsc::sync_channel(1);
        let stopper = std::thread::spawn(move || {
            started_sender.send(()).unwrap();
            stopped_sender.send(transport.stop().is_ok()).unwrap();
        });
        started_receiver.recv().unwrap();

        let stopped_without_drain = stopped_receiver
            .recv_timeout(Duration::from_millis(100))
            .ok();
        drop(command_receiver);
        let stopped_cleanly = stopped_without_drain.unwrap_or_else(|| {
            stopped_receiver
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
        });
        stopper.join().unwrap();

        assert!(stopped_without_drain.is_some());
        assert!(stopped_cleanly);
    }

    #[test]
    fn alarm_kinds_are_normalized_without_discarding_unknown_types() {
        assert_eq!(normalize_alarm_kind("MD"), "motion");
        assert_eq!(normalize_alarm_kind("people"), "person");
        assert_eq!(normalize_alarm_kind("dog_cat"), "animal");
        assert_eq!(normalize_alarm_kind("vehicle"), "vehicle");
        assert_eq!(normalize_alarm_kind("visitor"), "doorbell_press");
    }

    #[test]
    fn bcudp_discovery_destinations_prioritize_unicast_and_filter_link_local() {
        let camera_ip: IpAddr = "192.168.6.142".parse().unwrap();
        let broadcasts = [
            Ipv4Addr::new(169, 254, 255, 255),
            Ipv4Addr::new(192, 168, 92, 255),
            Ipv4Addr::new(192, 168, 92, 255),
        ];

        let destinations = bcudp_discovery_destinations(camera_ip, &broadcasts);

        assert_eq!(
            destinations,
            vec![
                "192.168.6.142:2018".parse().unwrap(),
                "192.168.6.142:2015".parse().unwrap(),
                "255.255.255.255:2018".parse().unwrap(),
                "255.255.255.255:2015".parse().unwrap(),
                "192.168.92.255:2018".parse().unwrap(),
                "192.168.92.255:2015".parse().unwrap(),
            ]
        );
    }

    #[test]
    fn send_discovery_datagram_tolerates_partial_unreachable_destinations() {
        let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let camera_ip: IpAddr = "192.168.6.142".parse().unwrap();
        let unreachable: SocketAddr = "[::1]:2018".parse().unwrap();
        let loopback = receiver.local_addr().unwrap();

        assert!(send_discovery_datagram(&sender, b"ping", &[], camera_ip).is_err());
        assert!(send_discovery_datagram(&sender, b"ping", &[unreachable], camera_ip).is_err());
        send_discovery_datagram(&sender, b"ping", &[unreachable, loopback], camera_ip).unwrap();

        let mut buf = [0u8; 16];
        let (len, _) = receiver.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], b"ping");
    }

    #[test]
    fn alarm_event_kinds_include_supported_ai_types_only() {
        let alarm = AlarmEventData {
            status: "MD".try_into().unwrap(),
            ai_types: "people,vehicle".try_into().unwrap(),
            ..AlarmEventData::default()
        };

        assert_eq!(alarm_event_kinds(&alarm, false), vec!["person", "vehicle"]);
        assert_eq!(
            alarm_event_kinds(&alarm, true),
            vec!["motion", "person", "vehicle"]
        );
    }

    #[test]
    fn visitor_alarm_becomes_a_point_event_kind() {
        let alarm = AlarmEventData {
            status: "visitor".try_into().unwrap(),
            ..AlarmEventData::default()
        };

        assert_eq!(alarm_event_kinds(&alarm, false), vec!["doorbell_press"]);
    }

    #[test]
    fn generic_motion_alarm_has_no_timeline_kind() {
        let alarm = AlarmEventData {
            status: "MD".try_into().unwrap(),
            ..AlarmEventData::default()
        };

        assert!(alarm_event_kinds(&alarm, false).is_empty());
        assert_eq!(alarm_event_kinds(&alarm, true), vec!["motion"]);
    }

    #[test]
    fn inactive_alarm_event_has_no_timeline_kinds() {
        let alarm = AlarmEventData {
            status: "none".try_into().unwrap(),
            ai_types: "none".try_into().unwrap(),
            ..AlarmEventData::default()
        };

        assert!(alarm_event_kinds(&alarm, false).is_empty());
    }

    #[test]
    fn inactive_legacy_alarm_does_not_reopen_its_alarm_type() {
        let alarm = AlarmEventData {
            alarm_type: "motion".try_into().unwrap(),
            status: "0".try_into().unwrap(),
            ..AlarmEventData::default()
        };

        assert!(alarm_event_kinds(&alarm, false).is_empty());
    }

    #[test]
    fn reconnect_ends_all_active_camera_events() {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut active_motion = HashMap::from([
            ("motion".to_owned(), "event-motion".to_owned()),
            ("person".to_owned(), "event-person".to_owned()),
        ]);

        end_active_motion_events(&tx, &mut active_motion, 123);

        assert!(active_motion.is_empty());
        let mut ended_ids = [
            match rx.recv().unwrap() {
                KeepPeekEvent::TimelineEventEnded { id, end_time_ms } => {
                    assert_eq!(end_time_ms, 123);
                    id
                }
                _ => panic!("expected TimelineEventEnded"),
            },
            match rx.recv().unwrap() {
                KeepPeekEvent::TimelineEventEnded { id, end_time_ms } => {
                    assert_eq!(end_time_ms, 123);
                    id
                }
                _ => panic!("expected TimelineEventEnded"),
            },
        ];
        ended_ids.sort();
        assert_eq!(ended_ids, ["event-motion", "event-person"]);
    }

    #[test]
    fn snapshot_requests_are_serialized() {
        let now = Instant::now();
        let mut session = BcSession::default_client(now);
        session.set_state(reo_proto::SessionState::Connected);
        let pending_snapshots =
            VecDeque::from([vec!["event-one".to_owned()], vec!["event-two".to_owned()]]);
        let mut snapshot_in_flight = false;

        request_next_snapshot(&mut session, 0, &pending_snapshots, &mut snapshot_in_flight)
            .unwrap();
        request_next_snapshot(&mut session, 0, &pending_snapshots, &mut snapshot_in_flight)
            .unwrap();

        let mut output = [0u8; 4096];
        let mut request_count = 0;
        while let Output::TcpSend { data } = session.poll_output(&mut output).unwrap() {
            let (header, _) = reo_proto::PacketHeader::parse(data).unwrap();
            if header.msg_id == reo_proto::COMMAND_SNAP {
                request_count += 1;
            }
        }
        assert_eq!(request_count, 1);
    }

    #[test]
    fn generated_event_ids_are_safe_filename_components() {
        let id = random_event_id();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn unretained_reolink_sub_audio_is_observed_without_forwarding() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let now = Instant::now();
        let meta = VideoMeta {
            encoding: VideoEncoding::H264,
            width: 0,
            height: 0,
            framerate: 0.0,
        };
        let mut streams = Vec::new();
        let main = bind_stream_entry(&mut streams, 11, StreamKind::Main, meta.clone(), now);
        assert_eq!(
            main.observe_audio(ip, BcAudioCodec::Aac, 64, StreamKind::Main, |_| false),
            Some(AudioCodec::Aac)
        );
        let sub = bind_stream_entry(&mut streams, 22, StreamKind::Sub, meta, now);
        assert_eq!(
            sub.observe_audio(ip, BcAudioCodec::G711Ulaw, 96, StreamKind::Main, |_| false),
            None
        );
        let snapshot = sub.stats.snapshot();
        let report = audio_report(
            &snapshot,
            &snapshot.rates_since(&sub.prev),
            sub.audio_codec.as_ref().map(ToString::to_string).as_deref(),
        )
        .unwrap();
        assert_eq!(report.codec, Some(AudioEncoding::G711.to_string()));
        assert_eq!((report.frames, report.bytes), (Some(1), Some(96)));
        assert_eq!(
            sub.observe_audio(
                ip,
                BcAudioCodec::G711Ulaw,
                80,
                StreamKind::Main,
                |kind| kind == StreamKind::Sub
            ),
            Some(AudioCodec::G711Ulaw)
        );
        assert_eq!(
            (streams[0].stats.audio_bytes, streams[1].stats.audio_bytes),
            (64, 176)
        );
    }

    #[test]
    fn live_reolink_audio_publishes_both_streams_regardless_of_storage_preference() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let now = Instant::now();
        let meta = VideoMeta {
            encoding: VideoEncoding::H264,
            width: 0,
            height: 0,
            framerate: 0.0,
        };
        let mut streams = Vec::new();
        let _ = bind_stream_entry(&mut streams, 11, StreamKind::Main, meta.clone(), now);
        let _ = bind_stream_entry(&mut streams, 22, StreamKind::Sub, meta, now);

        let live = Publisher::default();
        let main_source = Source {
            camera_ip: ip,
            stream: StreamKind::Main,
        };
        let sub_source = Source {
            camera_ip: ip,
            stream: StreamKind::Sub,
        };
        let main_sub = live.subscribe_audio(main_source).unwrap();
        let sub_sub = live.subscribe_audio(sub_source).unwrap();

        let payload = bytes::Bytes::from_static(&[0x00, 0x00, 0x00, 0x07]);
        let duration = Duration::from_millis(20);

        // Simulate EventBoost idle: storage prefers `sub`, so `main` is not forwarded to storage,
        // yet live WebRTC must still publish `main` audio continuously alongside `sub`.
        assert_eq!(
            streams[0].observe_audio(
                ip,
                BcAudioCodec::Aac,
                payload.len(),
                StreamKind::Sub,
                |_| { false }
            ),
            None
        );
        assert!(publish_live_reolink_audio(
            Some(&live),
            ip,
            StreamKind::Main,
            BcAudioCodec::Aac,
            duration,
            Instant::now(),
            &payload,
        ));
        assert_eq!(
            streams[1].observe_audio(
                ip,
                BcAudioCodec::Aac,
                payload.len(),
                StreamKind::Sub,
                |_| { false }
            ),
            Some(AudioCodec::Aac)
        );
        assert!(publish_live_reolink_audio(
            Some(&live),
            ip,
            StreamKind::Sub,
            BcAudioCodec::Aac,
            duration,
            Instant::now(),
            &payload,
        ));

        let main_frame = main_sub.rx.try_recv().expect(
            "main live audio subscriber must still receive frames while storage prefers sub",
        );
        let sub_frame = sub_sub
            .rx
            .try_recv()
            .expect("sub live audio subscriber must receive frames");
        assert_eq!(main_frame.codec, WebRtcAudioCodec::Aac);
        assert_eq!(sub_frame.codec, WebRtcAudioCodec::Aac);
        assert_eq!(main_frame.data, payload);
        assert_eq!(sub_frame.data, payload);
    }

    #[test]
    fn reconnect_rebinds_protocol_stream_id_without_losing_ingress_history() {
        let meta = VideoMeta {
            encoding: VideoEncoding::H265,
            width: 3840,
            height: 2160,
            framerate: 25.0,
        };
        let mut streams = Vec::new();

        let now = Instant::now();
        let entry = bind_stream_entry(&mut streams, 1, StreamKind::Main, meta.clone(), now);
        entry.stats.on_video_frame(true, 512);
        assert_eq!(entry.timestamps.normalize(Duration::ZERO), Duration::ZERO);
        assert_eq!(
            entry.timestamps.normalize(Duration::from_secs(1)),
            Duration::from_secs(1)
        );

        reset_stream_bindings(&mut streams);
        assert_eq!(streams[0].stream_id, None);

        bind_stream_entry(&mut streams, 9, StreamKind::Main, meta, now);

        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].stream_id, Some(9));
        let snapshot = streams[0].stats.snapshot();
        assert_eq!(snapshot.reconnects, 2);
        assert_eq!(snapshot.video_frames, 1);
        assert_eq!(
            streams[0].timestamps.normalize(Duration::ZERO),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn metadata_is_applied_to_only_its_protocol_stream() {
        let now = Instant::now();
        let empty_meta = VideoMeta {
            encoding: VideoEncoding::H265,
            width: 0,
            height: 0,
            framerate: 0.0,
        };
        let mut streams = Vec::new();
        bind_stream_entry(&mut streams, 11, StreamKind::Main, empty_meta.clone(), now);
        bind_stream_entry(&mut streams, 22, StreamKind::Sub, empty_meta, now);

        let main = streams
            .iter_mut()
            .find(|entry| entry.stream_id == Some(11))
            .unwrap();
        update_stream_info(main, 3840, 2160, 25.0);
        main.stats.on_video_frame(true, 512);
        main.stats.on_video_frame(false, 256);

        let sub = streams
            .iter_mut()
            .find(|entry| entry.stream_id == Some(22))
            .unwrap();
        update_stream_info(sub, 640, 360, 15.0);

        assert_eq!(streams[0].meta.width, 3840);
        assert_eq!(streams[0].meta.height, 2160);
        assert_eq!(streams[0].meta.framerate, 25.0);
        assert_eq!(streams[1].meta.width, 640);
        assert_eq!(streams[1].meta.height, 360);
        assert_eq!(streams[1].meta.framerate, 15.0);
        assert_eq!(streams[0].stats.snapshot().jitter_samples, 1);
        assert_eq!(streams[1].stats.snapshot().jitter_samples, 0);
    }

    #[test]
    fn measured_fps_is_matched_to_a_supported_rate() {
        let supported = [25.0, 20.0, 15.0, 10.0, 7.0, 4.0, 2.0];

        assert_eq!(infer_supported_fps(24.6, &supported), Some(25.0));
        assert_eq!(infer_supported_fps(14.7, &supported), Some(15.0));
        assert_eq!(infer_supported_fps(9.9, &supported), Some(10.0));
        assert_eq!(infer_supported_fps(1.2, &supported), None);
    }

    #[test]
    fn media_watchdog_requires_video_not_merely_a_live_session() {
        let now = Instant::now();
        let mut streams = Vec::new();
        bind_stream_entry(
            &mut streams,
            1,
            StreamKind::Main,
            VideoMeta {
                encoding: VideoEncoding::H265,
                width: 3840,
                height: 2160,
                framerate: 25.0,
            },
            now,
        );
        bind_stream_entry(
            &mut streams,
            1,
            StreamKind::Main,
            VideoMeta {
                encoding: VideoEncoding::H265,
                width: 3840,
                height: 2160,
                framerate: 25.0,
            },
            now + MEDIA_IDLE_TIMEOUT,
        );

        assert_eq!(
            expired_media_stream(&streams, now + MEDIA_IDLE_TIMEOUT),
            Some(StreamKind::Main)
        );

        note_video_progress(&mut streams[0], now + MEDIA_IDLE_TIMEOUT, true);
        assert_eq!(
            expired_media_stream(&streams, now + MEDIA_IDLE_TIMEOUT),
            None
        );
        assert_eq!(
            expired_media_stream(&streams, now + MEDIA_IDLE_TIMEOUT * 2),
            Some(StreamKind::Main)
        );
    }

    #[test]
    fn pre_subscribe_watchdog_expires_unsubscribed_enabled_streams_only() {
        let now = Instant::now();
        let event_only = PreSubscribeWatchdog::new(false, false, now);
        assert_eq!(event_only.next_deadline(), None);
        assert_eq!(
            event_only.expired_stream(now + MEDIA_IDLE_TIMEOUT * 10),
            None
        );

        let mut watchdog = PreSubscribeWatchdog::new(true, true, now);
        assert_eq!(watchdog.next_deadline(), Some(now + MEDIA_IDLE_TIMEOUT));
        watchdog.mark_subscribed(StreamKind::Main);
        assert_eq!(
            watchdog.expired_stream(now + MEDIA_IDLE_TIMEOUT),
            Some(StreamKind::Sub)
        );
        watchdog.mark_subscribed(StreamKind::Sub);
        assert_eq!(watchdog.next_deadline(), None);
        assert_eq!(watchdog.expired_stream(now + MEDIA_IDLE_TIMEOUT), None);
    }

    #[test]
    fn media_watchdog_expires_when_p_frames_arrive_without_keyframe() {
        let now = Instant::now();
        let mut streams = Vec::new();
        bind_stream_entry(
            &mut streams,
            1,
            StreamKind::Main,
            VideoMeta {
                encoding: VideoEncoding::H265,
                width: 3840,
                height: 2160,
                framerate: 25.0,
            },
            now,
        );

        for sec in 1..30 {
            let t = now + Duration::from_secs(sec);
            note_video_progress(&mut streams[0], t, false);
            assert_eq!(expired_media_stream(&streams, t), None);
        }

        let at_expiry = now + KEYFRAME_IDLE_TIMEOUT;
        note_video_progress(&mut streams[0], at_expiry, false);
        assert_eq!(
            expired_media_stream(&streams, at_expiry),
            Some(StreamKind::Main)
        );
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

    fn make_bc_wire(msg_id: u32, xml: &[u8], status_class: u32) -> Vec<u8> {
        let mut body = xml.to_vec();
        reo_proto::encryption::bc_xor(&mut body, 0);
        let hdr = reo_proto::header::PacketHeader {
            msg_id,
            body_len: body.len() as u32,
            encryption_offset: 0,
            status_class,
            extension: Some(0),
        };
        let mut hdr_buf = [0u8; reo_proto::magic::HEADER_LEN_EXTENDED];
        let hdr_len = hdr.serialize(&mut hdr_buf);
        let mut pkt = hdr_buf[..hdr_len].to_vec();
        pkt.extend_from_slice(&body);
        pkt
    }

    fn run_bc_login_at(level: tracing::Level) -> String {
        let buf = LogBuf(std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(level)
            .with_ansi(false)
            .with_writer(LogBuf(std::sync::Arc::clone(&buf.0)))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let now = Instant::now();
            let mut client = BcSession::new(BcSessionConfig::default_client(), now);
            client
                .handle_input(Input::Command(Command::Login(LoginParams::new(
                    "admin",
                    "swordfish-secret",
                    EncryptionMode::BcEncrypt,
                ))))
                .unwrap();
            let mut out_c = vec![0u8; 64 * 1024];
            while let Ok(Output::TcpSend { .. }) = client.poll_output(&mut out_c) {}
            let status_dd02 =
                (0xDD02_u32) | (u32::from(reo_proto::magic::BC_CLASS_MODERN_EXT) << 16);
            let nonce_wire = make_bc_wire(
                reo_proto::COMMAND_LOGIN,
                br#"<body><Encryption version="2"><type>bc</type><nonce>SECRET_NONCE_VALUE</nonce></Encryption></body>"#,
                status_dd02,
            );
            client
                .handle_input(Input::TcpData(now, &nonce_wire))
                .unwrap();
            while let Ok(Output::TcpSend { .. }) = client.poll_output(&mut out_c) {}
            let ok_status = u32::from(reo_proto::magic::BC_CLASS_MODERN_EXT) << 16;
            let confirm_wire = make_bc_wire(
                reo_proto::COMMAND_LOGIN,
                br#"<body><LoginUser version="2"><userName>admin</userName><result>ok</result><userId>99</userId></LoginUser><DeviceInfo version="2"><model>RLC-810A</model><serialNumber>SN001</serialNumber><firmVer>v3.0</firmVer><channelNum>2</channelNum></DeviceInfo></body>"#,
                ok_status,
            );
            client
                .handle_input(Input::TcpData(now, &confirm_wire))
                .unwrap();
            while let Ok(Output::Event(_)) = client.poll_output(&mut out_c) {}
        });
        String::from_utf8(buf.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn baichuan_logging_tiers_remain_sparse_at_info_and_redact_secrets_at_trace() {
        let info_logs = run_bc_login_at(tracing::Level::INFO);
        assert!(info_logs.is_empty(), "INFO must stay sparse: {info_logs}");

        let debug_logs = run_bc_login_at(tracing::Level::DEBUG);
        assert!(debug_logs.contains("baichuan login encryption negotiated"));
        assert!(debug_logs.contains("baichuan login confirmed"));
        assert!(!debug_logs.contains("swordfish-secret"));
        assert!(!debug_logs.contains("SECRET_NONCE_VALUE"));

        let trace_logs = run_bc_login_at(tracing::Level::TRACE);
        assert!(trace_logs.contains("baichuan packet header"));
        assert!(!trace_logs.contains("swordfish-secret"));
        assert!(!trace_logs.contains("SECRET_NONCE_VALUE"));
    }

    #[test]
    fn enter_idle_sleep_after_errored_wake_clears_streams_health_and_emits_battery_sleeping() {
        let cam_ip: IpAddr = "192.0.2.66".parse().unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let health = HealthRegistry::default();
        health.note_session_started(cam_ip);
        assert!(health.in_session_grace(cam_ip));

        let loop_ = ReolinkLoop {
            camera_ip: cam_ip,
            baichuan_port: crate::cameras::BAICHUAN_PORT,
            camera_name: Some("argus_err_sleep".to_owned()),
            camera_brand: Some("Reolink".to_owned()),
            camera_uid: Some("95270001TESTUID1".to_owned()),
            username: "admin".to_owned(),
            password: "pw".to_owned(),
            transport: CameraTransport::Udp,
            channel: 0,
            enable_main: true,
            enable_sub: false,
            main_expected_width: 0,
            main_expected_height: 0,
            main_expected_fps: 0.0,
            sub_expected_width: 0,
            sub_expected_height: 0,
            sub_expected_fps: 0.0,
            record_generic_motion_events: false,
            storage: None,
            live: None,
            health: health.clone(),
            tx,
            shutdown: Shutdown::new(),
            battery_wake: None,
            sleep_when_idle: true,
            recording_demand: None,
            wake_registry: None,
        };

        let mut streams = Vec::new();
        bind_stream_entry(
            &mut streams,
            0,
            StreamKind::Main,
            VideoMeta {
                encoding: VideoEncoding::H264,
                width: 1920,
                height: 1080,
                framerate: 15.0,
            },
            Instant::now(),
        );
        let mut was_sleeping = false;
        let mut needs_sleep_reset = true;

        loop_.enter_idle_sleep(&mut streams, &mut was_sleeping, &mut needs_sleep_reset);
        assert!(was_sleeping);
        assert!(!needs_sleep_reset);
        assert!(streams.is_empty());
        assert!(!health.in_session_grace(cam_ip));
        assert!(matches!(
            rx.try_recv(),
            Ok(KeepPeekEvent::BatterySleeping { camera_ip }) if camera_ip == cam_ip
        ));
        assert!(rx.try_recv().is_err());

        // Subsequent poll iterations while sleeping must not emit duplicate BatterySleeping events.
        loop_.enter_idle_sleep(&mut streams, &mut was_sleeping, &mut needs_sleep_reset);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn udp_transport_offers_nonblocking_speaker_packets_and_keeps_talkback_awake() {
        let (command_tx, command_rx) = mpsc::sync_channel(1);
        let (_payload_tx, payload_rx) = mpsc::sync_channel(1);
        let mut udp = UdpBaichuanTransport {
            commands: command_tx,
            payloads: payload_rx,
            poller: Arc::new(Poller::new().unwrap()),
            stop_requested: Arc::new(AtomicBool::new(false)),
            thread: None,
        };
        assert!(udp.offer_speaker_packet(b"adpcm-1").unwrap());
        // Full queue sheds rather than blocking control/media loop.
        assert!(!udp.offer_speaker_packet(b"adpcm-2").unwrap());
        let Ok(UdpCommand::Payload(first)) = command_rx.try_recv() else {
            panic!("expected queued UDP speaker payload");
        };
        assert_eq!(first, b"adpcm-1");
        udp.stop_requested.store(true, Ordering::Release);
        assert!(udp.offer_speaker_packet(b"after-stop").is_err());
    }
}
