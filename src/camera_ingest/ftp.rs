//! Pure synchronous FTP ingest server for Reolink/IP camera motion snapshots and MP4 clips.

use super::{
    auth::{
        AuthDirectory, CameraFence, CameraIngestTarget, ConnectionPermit, IngressBudgetGuard,
        MAX_GLOBAL_INGRESS_BYTES,
    },
    config::{FtpConfig, IngestProtocol},
    events::{
        acquire_media_permit, classify_event_kind, current_unix_ms,
        emit_normalized_image_event_span, emit_text_or_clip_event, has_jpeg_magic, has_mp4_magic,
        is_ftp_test_upload, normalize_event_jpeg, send_keeppeek_event,
    },
    mp4_ingest::{Mp4ClipParse, demux_mp4_clip_for_ingest, try_ingest_mp4_frames},
};
use crate::{
    keeppeek::KeepPeekEvent,
    privacy::{MediaPermit, PrivacyRegistry},
    shutdown::Shutdown,
    storage::StorageHandle,
};
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU16, AtomicUsize, Ordering},
        mpsc::SyncSender,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CLIENT_READ_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LINE_BYTES: usize = 4096;
const MAX_COMMANDS_PER_SESSION: usize = 256;
const MAX_VIRTUAL_PATH_BYTES: usize = 512;
const IO_CHUNK_BYTES: usize = 32 * 1024;
const SESSION_TIMEOUT_MULTIPLIER: u32 = 4;
const MAX_RECENT_JPEG_CAMERAS: usize = 64;
const RECENT_JPEG_MATCH_TTL: Duration = Duration::from_secs(120);
const RECENT_JPEG_SHORT_TTL: Duration = Duration::from_secs(90);
const RECENT_ALERT_DEDUP_WINDOW: Duration = Duration::from_secs(15);
const CLIP_START_INSET_MS: i64 = 10;

#[derive(Clone)]
pub(super) struct RecentJpeg {
    pub(super) at: Instant,
    pub(super) stem: String,
    pub(super) bytes: Vec<u8>,
}

pub(super) type RecentJpegCache = Arc<Mutex<HashMap<String, RecentJpeg>>>;
type RecentAlertCache = Arc<Mutex<HashMap<String, RecentAlert>>>;

#[derive(Clone)]
struct RecentAlert {
    at: Instant,
    stem: String,
    is_mp4: bool,
    event_id: Option<String>,
    has_thumbnail: bool,
}

pub(super) struct FtpServer {
    addr: SocketAddr,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    listener_thread: Option<JoinHandle<()>>,
    recent_jpegs: RecentJpegCache,
    recent_alerts: RecentAlertCache,
}

#[derive(Clone)]
struct FtpServerState {
    config: FtpConfig,
    auth: Arc<AuthDirectory>,
    tx: SyncSender<KeepPeekEvent>,
    storage: Option<StorageHandle>,
    privacy: Option<Arc<PrivacyRegistry>>,
    shutdown: Shutdown,
    active_connections: Arc<AtomicUsize>,
    global_ingress_bytes: Arc<AtomicUsize>,
    next_passive_port: Arc<AtomicU16>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    recent_jpegs: RecentJpegCache,
    recent_alerts: RecentAlertCache,
}

struct FtpSession<'a> {
    state: &'a FtpServerState,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer_ip: IpAddr,
    local_ip: IpAddr,
    pending_username: Option<String>,
    authenticated: Option<(Arc<CameraIngestTarget>, CameraFence)>,
    cwd: String,
    passive: Option<TcpListener>,
    session_deadline: Instant,
    idle_timeout: Duration,
}

pub(super) struct FtpServerStart {
    pub config: FtpConfig,
    pub auth: Arc<AuthDirectory>,
    pub tx: SyncSender<KeepPeekEvent>,
    pub storage: Option<StorageHandle>,
    pub privacy: Option<Arc<PrivacyRegistry>>,
    pub global_ingress_bytes: Arc<AtomicUsize>,
    pub recent_jpegs: RecentJpegCache,
    pub shutdown: Shutdown,
}

impl FtpServer {
    pub(super) fn start(start: FtpServerStart) -> anyhow::Result<Self> {
        let FtpServerStart {
            config,
            auth,
            tx,
            storage,
            privacy,
            global_ingress_bytes,
            recent_jpegs,
            shutdown,
        } = start;
        let listener = TcpListener::bind(config.bind)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let workers = Arc::new(Mutex::new(Vec::new()));
        let recent_alerts = Arc::new(Mutex::new(HashMap::new()));
        let state = FtpServerState {
            next_passive_port: Arc::new(AtomicU16::new(config.passive_port_min)),
            config,
            auth,
            tx,
            storage,
            privacy,
            shutdown,
            active_connections: Arc::new(AtomicUsize::new(0)),
            global_ingress_bytes,
            workers: Arc::clone(&workers),
            recent_jpegs: Arc::clone(&recent_jpegs),
            recent_alerts: Arc::clone(&recent_alerts),
        };
        let listener_thread = thread::Builder::new()
            .name("ftp-ingest-accept".to_owned())
            .spawn(move || run_accept_loop(listener, state))?;
        Ok(Self {
            addr,
            workers,
            listener_thread: Some(listener_thread),
            recent_jpegs,
            recent_alerts,
        })
    }

    pub(super) const fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub(super) fn clear_camera_state(&self, camera_id: &str) {
        self.recent_jpegs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(camera_id);
        self.recent_alerts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(camera_id);
    }

    pub(super) fn is_finished(&self) -> bool {
        self.listener_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
            && self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .all(JoinHandle::is_finished)
    }

    pub(super) fn join(mut self) {
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        let handles = std::mem::take(
            &mut *self
                .workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for handle in handles {
            let _ = handle.join();
        }
    }
}

struct PolledListener {
    poller: Option<Poller>,
    mode: PollMode,
    registered: bool,
    listener: TcpListener,
}

impl Drop for PolledListener {
    fn drop(&mut self) {
        if self.registered
            && let Some(poller) = &self.poller
        {
            let _ = poller.delete(&self.listener);
        }
    }
}

fn run_accept_loop(listener: TcpListener, state: FtpServerState) {
    let poller = Poller::new().ok();
    let mode = poller.as_ref().map_or(PollMode::Oneshot, |p| {
        if p.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        }
    });
    let registered = poller.as_ref().is_some_and(|p| {
        // SAFETY: `PolledListener::drop` deletes `listener` from `poller` before `listener` drops.
        unsafe { p.add_with_mode(&listener, PollEvent::readable(0), mode) }.is_ok()
    });
    let polled = PolledListener {
        poller,
        mode,
        registered,
        listener,
    };
    let mut events = PollEvents::new();
    while !state.shutdown.is_cancelled() {
        reap_finished_workers(&state.workers);
        match polled.listener.accept() {
            Ok((stream, peer)) => accept_connection(stream, peer, &state),
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let polled_ok = polled
                    .poller
                    .as_ref()
                    .filter(|_| polled.registered)
                    .is_some_and(|poller| {
                        let rearm = if polled.mode == PollMode::Oneshot {
                            poller.modify_with_mode(
                                &polled.listener,
                                PollEvent::readable(0),
                                polled.mode,
                            )
                        } else {
                            Ok(())
                        };
                        events.clear();
                        rearm
                            .and_then(|()| poller.wait(&mut events, Some(ACCEPT_POLL_INTERVAL)))
                            .is_ok()
                    });
                if !polled_ok && state.shutdown.wait_timeout(ACCEPT_POLL_INTERVAL) {
                    break;
                }
            }
            Err(error) => {
                if !state.shutdown.is_cancelled() {
                    tracing::warn!(%error, "FTP ingest accept error");
                    if state.shutdown.wait_timeout(ACCEPT_POLL_INTERVAL) {
                        break;
                    }
                }
            }
        }
    }
}

fn accept_connection(mut stream: TcpStream, peer: SocketAddr, state: &FtpServerState) {
    let _ = stream.set_nodelay(true);
    let Some(permit) =
        ConnectionPermit::try_acquire(&state.active_connections, state.config.max_connections)
    else {
        let _ = write_ftp_line(&mut stream, "421 Too many connections; try again later");
        return;
    };
    let worker_state = state.clone();
    let peer_ip = peer.ip().to_canonical();
    let Ok(handle) = thread::Builder::new()
        .name(format!("ftp-ingest-{peer_ip}"))
        .spawn(move || {
            let _permit = permit;
            if let Err(error) = handle_client(stream, peer_ip, &worker_state) {
                tracing::debug!(peer = %peer_ip, %error, "FTP ingest session closed");
            }
        })
    else {
        return;
    };
    state
        .workers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(handle);
}

fn reap_finished_workers(workers: &Mutex<Vec<JoinHandle<()>>>) {
    let mut guard = workers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut idx = 0usize;
    while idx < guard.len() {
        if guard[idx].is_finished() {
            let handle = guard.swap_remove(idx);
            let _ = handle.join();
        } else {
            idx += 1;
        }
    }
}

fn handle_client(stream: TcpStream, peer_ip: IpAddr, state: &FtpServerState) -> anyhow::Result<()> {
    tracing::debug!(peer = %peer_ip, "FTP ingest connection accepted");
    let idle_timeout = Duration::from_secs(state.config.idle_timeout_secs);
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(CLIENT_READ_POLL_INTERVAL.min(idle_timeout)))?;
    stream.set_write_timeout(Some(idle_timeout))?;
    let local_ip = stream
        .local_addr()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |addr| {
            addr.ip().to_canonical()
        });
    let writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    let session_deadline = Instant::now() + idle_timeout.saturating_mul(SESSION_TIMEOUT_MULTIPLIER);
    let mut session = FtpSession {
        state,
        reader,
        writer,
        peer_ip,
        local_ip,
        pending_username: None,
        authenticated: None,
        cwd: "/".to_owned(),
        passive: None,
        session_deadline,
        idle_timeout,
    };
    session.reply("220 keeppeek.local FTP ready")?;
    for _ in 0..MAX_COMMANDS_PER_SESSION {
        let idle_deadline = Instant::now() + idle_timeout;
        let deadline = session.session_deadline.min(idle_deadline);
        let Some(line) = read_bounded_line(
            &mut session.reader,
            MAX_LINE_BYTES,
            deadline,
            &state.shutdown,
        )?
        else {
            break;
        };
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        let (verb, arg) = split_command(trimmed);
        if session.dispatch(&verb, arg)? {
            break;
        }
    }
    Ok(())
}

impl<'a> FtpSession<'a> {
    fn reply(&mut self, line: &str) -> std::io::Result<()> {
        write_ftp_line(&mut self.writer, line)
    }

    fn dispatch(&mut self, verb: &str, arg: &str) -> anyhow::Result<bool> {
        match verb {
            "USER" => self.handle_user(arg)?,
            "PASS" => self.handle_pass(arg)?,
            "SYST" => self.reply("215 UNIX Type: L8")?,
            "FEAT" => self.reply_feat()?,
            "OPTS" => self.reply("200 UTF8 mode enabled")?,
            "TYPE" => self.reply("200 Type set")?,
            "MODE" => {
                if arg.trim().eq_ignore_ascii_case("S") {
                    self.reply("200 Mode set")?;
                } else {
                    self.reply("504 Mode not supported")?;
                }
            }
            "NOOP" => self.reply("200 OK")?,
            "AUTH" => {
                tracing::debug!(
                    peer = %self.peer_ip,
                    arg = %arg.trim(),
                    "FTP ingest rejected unsupported AUTH command",
                );
                self.reply("502 TLS not available on local ingest listener")?;
            }
            "QUIT" => {
                self.reply("221 Goodbye")?;
                return Ok(true);
            }
            _ if self.authenticated.is_none() => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    command = %verb,
                    "FTP ingest rejected unauthenticated command",
                );
                self.reply("530 Please login with USER and PASS")?;
            }
            "PWD" | "XPWD" => self.reply(&format!("257 \"{}\" is current directory", self.cwd))?,
            "CWD" | "XCWD" => self.handle_cwd(arg)?,
            "CDUP" => self.handle_cdup()?,
            "MKD" | "XMKD" => self.handle_mkd(arg)?,
            "DELE" | "RMD" => self.handle_delete(arg)?,
            "SIZE" => self.reply("550 File not found")?,
            "PORT" | "EPRT" => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    command = %verb,
                    "FTP ingest rejected active mode request",
                );
                self.reply("502 Active mode disabled; use PASV")?;
            }
            "PASV" => self.handle_pasv()?,
            "EPSV" => self.handle_epsv()?,
            "STOR" | "APPE" => self.handle_stor(arg)?,
            "LIST" | "NLST" => self.handle_list()?,
            _ => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    command = %verb,
                    "FTP ingest rejected unsupported command",
                );
                self.reply("502 Command not implemented")?;
            }
        }
        Ok(false)
    }

    fn handle_user(&mut self, arg: &str) -> std::io::Result<()> {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return self.reply("501 Invalid username");
        }
        self.pending_username = Some(trimmed.to_owned());
        self.authenticated = None;
        self.reply("331 Password required")
    }

    fn handle_pass(&mut self, arg: &str) -> std::io::Result<()> {
        let Some(username) = self.pending_username.take() else {
            return self.reply("503 Send USER first");
        };
        match self
            .state
            .auth
            .authenticate_fenced(IngestProtocol::Ftp, self.peer_ip, &username, arg)
        {
            Ok((target, fence)) => {
                tracing::info!(
                    peer = %self.peer_ip,
                    camera_id = %target.camera_id,
                    username = %username,
                    "FTP ingest authenticated",
                );
                self.authenticated = Some((target, fence));
                self.reply("230 Login successful")
            }
            Err(reason) => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    username = %username,
                    ?reason,
                    "FTP ingest authentication rejected",
                );
                self.authenticated = None;
                self.reply("530 Login incorrect")
            }
        }
    }

    fn reply_feat(&mut self) -> std::io::Result<()> {
        self.writer.write_all(
            b"211-Extensions supported:\r\n UTF8\r\n SIZE\r\n PASV\r\n EPSV\r\n211 End\r\n",
        )?;
        self.writer.flush()
    }

    fn handle_cwd(&mut self, arg: &str) -> std::io::Result<()> {
        match resolve_virtual_path(&self.cwd, arg) {
            Ok(next) => {
                self.cwd = next;
                self.reply("250 Directory changed")
            }
            Err(_) => self.reply("550 Invalid directory path"),
        }
    }

    fn handle_cdup(&mut self) -> std::io::Result<()> {
        if let Some((parent, _)) = self.cwd.rsplit_once('/') {
            self.cwd = if parent.is_empty() {
                "/".to_owned()
            } else {
                parent.to_owned()
            };
        }
        self.reply("250 Directory changed")
    }

    fn handle_mkd(&mut self, arg: &str) -> std::io::Result<()> {
        match resolve_virtual_path(&self.cwd, arg) {
            Ok(path) => self.reply(&format!("257 \"{path}\" created")),
            Err(_) => self.reply("550 Invalid directory name"),
        }
    }

    fn handle_delete(&mut self, arg: &str) -> std::io::Result<()> {
        match resolve_virtual_path(&self.cwd, arg) {
            Ok(_) => self.reply("250 OK"),
            Err(_) => self.reply("550 Invalid path"),
        }
    }

    fn handle_pasv(&mut self) -> std::io::Result<()> {
        let advertised_ip = match self.state.config.public_ip {
            Some(ip) => ip,
            None => match self.local_ip.to_canonical() {
                IpAddr::V4(v4) if !v4.is_unspecified() => v4,
                _ => {
                    return self.reply(
                        "425 Cannot advertise IPv4 PASV address on IPv6 socket; use EPSV or set public_ip",
                    );
                }
            },
        };
        self.passive = None;
        let Ok((listener, port)) = self.bind_passive_listener() else {
            return self.reply("425 Cannot open passive connection");
        };
        let [a, b, c, d] = advertised_ip.octets();
        let p1 = port >> 8;
        let p2 = port & 0xFF;
        self.passive = Some(listener);
        self.reply(&format!(
            "227 Entering Passive Mode ({a},{b},{c},{d},{p1},{p2})"
        ))
    }

    fn handle_epsv(&mut self) -> std::io::Result<()> {
        self.passive = None;
        let Ok((listener, port)) = self.bind_passive_listener() else {
            return self.reply("425 Cannot open passive connection");
        };
        self.passive = Some(listener);
        self.reply(&format!("229 Entering Extended Passive Mode (|||{port}|)"))
    }

    fn bind_passive_listener(&self) -> std::io::Result<(TcpListener, u16)> {
        let min_port = self.state.config.passive_port_min;
        let max_port = self.state.config.passive_port_max;
        let span = max_port - min_port + 1;
        let bind_ip = self.state.config.bind.ip();
        let start = self.state.next_passive_port.fetch_add(1, Ordering::Relaxed);
        for offset in 0..span {
            let port = min_port + ((start.wrapping_sub(min_port).wrapping_add(offset)) % span);
            if let Ok(listener) = TcpListener::bind(SocketAddr::new(bind_ip, port)) {
                listener.set_nonblocking(true)?;
                let actual_port = listener.local_addr()?.port();
                return Ok((listener, actual_port));
            }
        }
        Err(std::io::Error::new(
            ErrorKind::AddrInUse,
            "all configured FTP passive ports are busy",
        ))
    }

    fn handle_list(&mut self) -> std::io::Result<()> {
        let Some(listener) = self.passive.take() else {
            return self.reply("425 Use PASV first");
        };
        let allowed_target_ip = self
            .authenticated
            .as_ref()
            .filter(|(_, fence)| fence.is_current())
            .map(|(target, _)| target.ip);
        self.reply("150 Opening ASCII mode data connection for file list")?;
        match accept_passive_stream(
            &listener,
            self.peer_ip,
            allowed_target_ip,
            self.idle_timeout,
            &self.state.shutdown,
        ) {
            Ok(data_stream) => {
                drop(data_stream);
                self.reply("226 Transfer complete")
            }
            Err(error) => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    %error,
                    "FTP ingest passive LIST data connection failed",
                );
                self.reply("425 Data connection timed out")
            }
        }
    }

    fn handle_stor(&mut self, arg: &str) -> std::io::Result<()> {
        let Ok(virtual_path) = resolve_virtual_path(&self.cwd, arg) else {
            self.passive = None;
            return self.reply("553 Invalid filename");
        };
        let Some(listener) = self.passive.take() else {
            return self.reply("425 Use PASV or EPSV before STOR");
        };
        let Some((target, fence)) = self
            .authenticated
            .as_ref()
            .map(|(t, f)| (Arc::clone(t), f.clone()))
        else {
            return self.reply("530 Not logged in");
        };
        if !fence.is_current() {
            self.authenticated = None;
            return self.reply("530 Camera ingest disabled");
        }
        let permit = acquire_media_permit(self.state.privacy.as_ref(), &target.camera_id);
        if permit.is_none() {
            evict_recent_jpeg(&self.state.recent_jpegs, &target.camera_id);
        }
        self.reply("150 Opening binary mode data connection")?;
        let data_stream = match accept_passive_stream(
            &listener,
            self.peer_ip,
            Some(target.ip),
            self.idle_timeout,
            &self.state.shutdown,
        ) {
            Ok(stream) => stream,
            Err(error) => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    camera_id = %target.camera_id,
                    path = %virtual_path,
                    %error,
                    "FTP ingest passive STOR data connection failed",
                );
                return self.reply("425 Data connection timed out or rejected");
            }
        };
        let mut budget = IngressBudgetGuard::new(
            Arc::clone(&self.state.global_ingress_bytes),
            MAX_GLOBAL_INGRESS_BYTES,
        );
        let transfer_deadline = self
            .session_deadline
            .min(Instant::now() + self.idle_timeout.saturating_mul(SESSION_TIMEOUT_MULTIPLIER));
        let payload = match read_bounded_stream(
            data_stream,
            self.state.config.max_file_bytes,
            self.idle_timeout,
            transfer_deadline,
            &mut budget,
            &self.state.shutdown,
        ) {
            Ok(payload) => payload,
            Err(ReadUploadError::TooLarge) => return self.reply("552 Exceeded maximum file size"),
            Err(ReadUploadError::Io) => {
                return self.reply("426 Connection closed; transfer aborted");
            }
        };
        tracing::info!(
            peer = %self.peer_ip,
            camera_id = %target.camera_id,
            path = %virtual_path,
            bytes = payload.len(),
            "FTP ingest received upload",
        );
        process_ftp_upload(self.state, &target, &fence, &virtual_path, payload, permit);
        self.reply("226 Transfer complete")
    }
}

enum JpegAlertAction {
    EmitStandalone,
    AttachThumbnail { event_id: String },
    SuppressDuplicate,
}

pub(super) fn evict_recent_jpeg(cache: &RecentJpegCache, camera_id: &str) {
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(camera_id);
}

fn deliver_or_evict<T>(
    permit: Option<&MediaPermit>,
    recent_jpegs: &RecentJpegCache,
    camera_id: &str,
    op: impl FnOnce() -> T,
) -> Option<T> {
    match permit {
        Some(guard) => {
            let result = guard.deliver(op);
            if result.is_none() {
                evict_recent_jpeg(recent_jpegs, camera_id);
            }
            result
        }
        None => Some(op()),
    }
}

fn process_ftp_upload(
    state: &FtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    virtual_path: &str,
    payload: Vec<u8>,
    permit: Option<Option<MediaPermit>>,
) {
    let filename = virtual_path.rsplit('/').next().unwrap_or(virtual_path);
    if is_ftp_test_upload(filename, &payload) {
        tracing::info!(ip = %target.ip, path = virtual_path, "ignored FTP test upload");
        return;
    }
    let Some(permit) = permit else {
        evict_recent_jpeg(&state.recent_jpegs, &target.camera_id);
        tracing::debug!(ip = %target.ip, path = virtual_path, "ignored FTP upload while privacy active");
        return;
    };
    if !fence.is_current() {
        tracing::debug!(ip = %target.ip, path = virtual_path, "ignored FTP upload for inactive or superseded camera");
        return;
    }
    if has_jpeg_magic(&payload) {
        handle_ftp_jpeg(state, target, fence, virtual_path, payload, permit);
        return;
    }
    if has_mp4_magic(&payload) {
        handle_ftp_mp4(state, target, fence, virtual_path, payload, permit);
        return;
    }
    tracing::debug!(
        ip = %target.ip,
        path = virtual_path,
        bytes = payload.len(),
        "ignored unsupported FTP upload format",
    );
}

fn handle_ftp_jpeg(
    state: &FtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    virtual_path: &str,
    payload: Vec<u8>,
    permit: Option<MediaPermit>,
) {
    let filename = virtual_path.rsplit('/').next().unwrap_or(virtual_path);
    let kind = classify_event_kind(virtual_path);
    let text = Some(format!("FTP upload: {filename}"));
    let now_ms = current_unix_ms();
    let Some(normalized) = normalize_event_jpeg(payload) else {
        return;
    };
    let stem = filename_stem(filename);
    deliver_or_evict(
        permit.as_ref(),
        &state.recent_jpegs,
        &target.camera_id,
        || {
            if !fence.is_current() {
                return;
            }
            cache_recent_jpeg(&state.recent_jpegs, &target.camera_id, stem, &normalized);
            match classify_ftp_jpeg_alert(&state.recent_alerts, &target.camera_id, stem) {
                JpegAlertAction::AttachThumbnail { event_id } => {
                    let thumb_event = KeepPeekEvent::TimelineEventThumbnail {
                        camera_id: target.camera_id.clone(),
                        event_id: event_id.clone(),
                        jpeg: normalized,
                    };
                    if let Err(error) = send_keeppeek_event(&state.tx, thumb_event) {
                        tracing::warn!(%error, camera_id = %target.camera_id, %event_id, "failed to attach trailing FTP JPEG thumbnail");
                    }
                }
                JpegAlertAction::SuppressDuplicate => {
                    tracing::debug!(
                        ip = %target.ip,
                        camera_id = %target.camera_id,
                        path = virtual_path,
                        "cached FTP JPEG thumbnail and suppressed duplicate alert event",
                    );
                }
                JpegAlertAction::EmitStandalone => {
                    let event_id = emit_normalized_image_event_span(
                        &state.tx,
                        target,
                        kind,
                        "ftp",
                        vec![normalized],
                        text,
                        (now_ms, now_ms),
                    );
                    record_recent_alert(
                        &state.recent_alerts,
                        &target.camera_id,
                        stem,
                        false,
                        event_id,
                        true,
                    );
                }
            }
        },
    );
}

fn handle_ftp_mp4(
    state: &FtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    virtual_path: &str,
    payload: Vec<u8>,
    permit: Option<MediaPermit>,
) {
    let filename = virtual_path.rsplit('/').next().unwrap_or(virtual_path);
    let kind = classify_event_kind(virtual_path);
    let text = Some(format!("FTP upload: {filename}"));
    let stem = filename_stem(filename);
    let (start_ms, end_ms) = match demux_mp4_clip_for_ingest(&payload) {
        Ok(Mp4ClipParse::Demuxed(frames, clip)) => {
            if !fence.is_current()
                || deliver_or_evict(
                    permit.as_ref(),
                    &state.recent_jpegs,
                    &target.camera_id,
                    || (),
                )
                .is_none()
            {
                return;
            }
            record_ftp_mp4_clip(state, target, virtual_path, frames, clip)
        }
        Ok(Mp4ClipParse::TooLargeForClipStorage) => {
            tracing::warn!(
                ip = %target.ip,
                path = virtual_path,
                bytes = payload.len(),
                "FTP MP4 clip exceeds clip storage limit; emitting alert event without clip frames",
            );
            let now_ms = current_unix_ms();
            (now_ms, now_ms)
        }
        Err(error) => {
            tracing::warn!(ip = %target.ip, path = virtual_path, %error, "FTP MP4 clip demux failed");
            return;
        }
    };
    emit_ftp_mp4_alert(
        state,
        target,
        fence,
        permit,
        Mp4AlertMeta {
            kind,
            stem,
            text,
            start_ms,
            end_ms: end_ms.max(start_ms),
        },
    );
}

fn record_ftp_mp4_clip(
    state: &FtpServerState,
    target: &CameraIngestTarget,
    virtual_path: &str,
    frames: Vec<crate::storage::RecordingFrame>,
    clip: super::mp4_ingest::IngestedClip,
) -> (i64, i64) {
    let post_demux_ms = current_unix_ms();
    let inset_ms = (clip.video_duration_ms / 2).clamp(0, CLIP_START_INSET_MS);
    let start_ms = clip.started_at_ms.saturating_add(inset_ms);
    let mut end_ms = post_demux_ms.max(start_ms.saturating_add(clip.duration_ms));
    if let Some(storage) = &state.storage {
        if try_ingest_mp4_frames(storage, target, target.clip_stream, frames) {
            end_ms = current_unix_ms().max(start_ms.saturating_add(clip.duration_ms));
            tracing::info!(
                ip = %target.ip,
                path = virtual_path,
                stream = target.clip_stream,
                video_frames = clip.video_frames,
                audio_frames = clip.audio_frames,
                duration_ms = clip.duration_ms,
                "ingested FTP MP4 motion clip",
            );
        } else {
            tracing::debug!(
                ip = %target.ip,
                path = virtual_path,
                stream = target.clip_stream,
                "FTP MP4 clip frames not recorded; emitting timeline event",
            );
        }
    }
    (start_ms, end_ms)
}

struct Mp4AlertMeta<'a> {
    kind: &'a str,
    stem: &'a str,
    text: Option<String>,
    start_ms: i64,
    end_ms: i64,
}

fn emit_ftp_mp4_alert(
    state: &FtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    permit: Option<MediaPermit>,
    meta: Mp4AlertMeta<'_>,
) {
    deliver_or_evict(
        permit.as_ref(),
        &state.recent_jpegs,
        &target.camera_id,
        || {
            if !fence.is_current() {
                return;
            }
            let cached_jpeg = peek_recent_jpeg(&state.recent_jpegs, &target.camera_id, meta.stem);
            let has_thumbnail = cached_jpeg.is_some();
            let event_id = if let Some(jpeg) = cached_jpeg {
                emit_normalized_image_event_span(
                    &state.tx,
                    target,
                    meta.kind,
                    "ftp",
                    vec![jpeg],
                    meta.text,
                    (meta.start_ms, meta.end_ms),
                )
            } else {
                emit_text_or_clip_event(
                    &state.tx,
                    target,
                    meta.kind,
                    "ftp",
                    meta.start_ms,
                    meta.end_ms,
                    meta.text,
                )
            };
            record_recent_alert(
                &state.recent_alerts,
                &target.camera_id,
                meta.stem,
                true,
                event_id,
                has_thumbnail,
            );
        },
    );
}

fn cache_recent_jpeg(
    cache: &Mutex<HashMap<String, RecentJpeg>>,
    camera_id: &str,
    stem: &str,
    jpeg: &[u8],
) {
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, entry| now.saturating_duration_since(entry.at) <= RECENT_JPEG_MATCH_TTL);
    if guard.len() >= MAX_RECENT_JPEG_CAMERAS
        && !guard.contains_key(camera_id)
        && let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, entry)| entry.at)
            .map(|(k, _)| k.clone())
    {
        guard.remove(&oldest_key);
    }
    guard.insert(
        camera_id.to_owned(),
        RecentJpeg {
            at: now,
            stem: stem.to_owned(),
            bytes: jpeg.to_vec(),
        },
    );
}

pub(super) fn peek_recent_jpeg(
    cache: &Mutex<HashMap<String, RecentJpeg>>,
    camera_id: &str,
    mp4_stem: &str,
) -> Option<Vec<u8>> {
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, entry| now.saturating_duration_since(entry.at) <= RECENT_JPEG_MATCH_TTL);
    let entry = guard.get_mut(camera_id)?;
    let age = now.saturating_duration_since(entry.at);
    let same_stem = !mp4_stem.is_empty() && entry.stem.eq_ignore_ascii_case(mp4_stem);
    if same_stem || age <= RECENT_JPEG_SHORT_TTL {
        entry.at = now;
        Some(entry.bytes.clone())
    } else {
        None
    }
}

fn filename_stem(filename: &str) -> &str {
    filename.rsplit_once('.').map_or(filename, |(stem, _)| stem)
}

fn record_recent_alert(
    cache: &Mutex<HashMap<String, RecentAlert>>,
    camera_id: &str,
    stem: &str,
    is_mp4: bool,
    event_id: Option<String>,
    has_thumbnail: bool,
) {
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, entry| now.saturating_duration_since(entry.at) <= RECENT_JPEG_MATCH_TTL);
    if guard.len() >= MAX_RECENT_JPEG_CAMERAS
        && !guard.contains_key(camera_id)
        && let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, entry)| entry.at)
            .map(|(k, _)| k.clone())
    {
        guard.remove(&oldest_key);
    }
    guard.insert(
        camera_id.to_owned(),
        RecentAlert {
            at: now,
            stem: stem.to_owned(),
            is_mp4,
            event_id,
            has_thumbnail,
        },
    );
}

fn classify_ftp_jpeg_alert(
    cache: &Mutex<HashMap<String, RecentAlert>>,
    camera_id: &str,
    stem: &str,
) -> JpegAlertAction {
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, entry| now.saturating_duration_since(entry.at) <= RECENT_JPEG_MATCH_TTL);
    let Some(entry) = guard.get_mut(camera_id) else {
        return JpegAlertAction::EmitStandalone;
    };
    let within_mp4_window =
        entry.is_mp4 && now.saturating_duration_since(entry.at) <= RECENT_ALERT_DEDUP_WINDOW;
    let same_stem = !stem.is_empty() && entry.stem.eq_ignore_ascii_case(stem);
    if within_mp4_window || (entry.is_mp4 && same_stem) {
        if !entry.has_thumbnail
            && let Some(event_id) = entry.event_id.clone()
        {
            entry.has_thumbnail = true;
            return JpegAlertAction::AttachThumbnail { event_id };
        }
        return JpegAlertAction::SuppressDuplicate;
    }
    if same_stem {
        JpegAlertAction::SuppressDuplicate
    } else {
        JpegAlertAction::EmitStandalone
    }
}

enum ReadUploadError {
    TooLarge,
    Io,
}

pub(super) fn accept_passive_stream(
    listener: &TcpListener,
    expected_peer_ip: IpAddr,
    allowed_target_ip: Option<IpAddr>,
    timeout: Duration,
    shutdown: &Shutdown,
) -> anyhow::Result<TcpStream> {
    let expected = expected_peer_ip.to_canonical();
    let target_ip = allowed_target_ip.map(|ip| ip.to_canonical());
    let deadline = Instant::now() + timeout;
    while !shutdown.is_cancelled() && Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, peer)) => {
                let actual = peer.ip().to_canonical();
                if actual == expected || target_ip == Some(actual) {
                    stream.set_nonblocking(false)?;
                    return Ok(stream);
                }
                tracing::warn!(
                    expected = %expected,
                    actual = %peer.ip(),
                    "rejected hijacked FTP passive data connection",
                );
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if shutdown.wait_timeout(remaining.min(ACCEPT_POLL_INTERVAL)) {
                    break;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("FTP passive data connection timed out")
}

fn read_bounded_stream(
    mut stream: TcpStream,
    max_bytes: usize,
    timeout: Duration,
    transfer_deadline: Instant,
    budget: &mut IngressBudgetGuard,
    shutdown: &Shutdown,
) -> Result<Vec<u8>, ReadUploadError> {
    if stream
        .set_read_timeout(Some(CLIENT_READ_POLL_INTERVAL.min(timeout)))
        .is_err()
    {
        return Err(ReadUploadError::Io);
    }
    let mut idle_deadline = Instant::now() + timeout;
    let mut payload = Vec::new();
    let mut chunk = [0u8; IO_CHUNK_BYTES];
    loop {
        if shutdown.is_cancelled() || Instant::now() >= transfer_deadline.min(idle_deadline) {
            return Err(ReadUploadError::Io);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(payload),
            Ok(read) => {
                idle_deadline = Instant::now() + timeout;
                if payload.len().saturating_add(read) > max_bytes || !budget.try_reserve(read) {
                    return Err(ReadUploadError::TooLarge);
                }
                payload.extend_from_slice(&chunk[..read]);
            }
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(_) => return Err(ReadUploadError::Io),
        }
    }
}

fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    deadline: Instant,
    shutdown: &Shutdown,
) -> std::io::Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        if shutdown.is_cancelled() || Instant::now() >= deadline {
            return Ok(None);
        }
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok((!bytes.is_empty()).then(|| String::from_utf8_lossy(&bytes).into_owned()));
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |pos| pos + 1);
        if bytes.len().saturating_add(take) > max_bytes {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "FTP control line exceeds limit",
            ));
        }
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

fn split_command(line: &str) -> (String, &str) {
    match line.split_once(' ') {
        Some((verb, rest)) => (verb.trim().to_ascii_uppercase(), rest.trim_start()),
        None => (line.trim().to_ascii_uppercase(), ""),
    }
}

pub(super) fn resolve_virtual_path(cwd: &str, raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        !trimmed.is_empty()
            && trimmed.len() <= MAX_VIRTUAL_PATH_BYTES
            && !trimmed
                .bytes()
                .any(|b| b == 0 || b == b'\r' || b == b'\n' || b == b'\\'),
        "unsafe FTP path"
    );
    let mut parts: Vec<&str> = if trimmed.starts_with('/') {
        Vec::new()
    } else {
        cwd.split('/')
            .filter(|segment| !segment.is_empty())
            .collect()
    };
    for segment in trimmed.split('/') {
        match segment {
            "" | "." => continue,
            ".." => anyhow::bail!("FTP path traversal rejected"),
            name => parts.push(name),
        }
    }
    let resolved = if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    };
    anyhow::ensure!(
        resolved.len() <= MAX_VIRTUAL_PATH_BYTES,
        "FTP path too long"
    );
    Ok(resolved)
}

fn write_ftp_line(writer: &mut TcpStream, line: &str) -> std::io::Result<()> {
    let bytes = line.as_bytes();
    let total = bytes.len() + 2;
    if total <= 256 {
        let mut buf = [0u8; 256];
        buf[..bytes.len()].copy_from_slice(bytes);
        buf[bytes.len()] = b'\r';
        buf[bytes.len() + 1] = b'\n';
        writer.write_all(&buf[..total])
    } else {
        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(bytes);
        buf.extend_from_slice(b"\r\n");
        writer.write_all(&buf)
    }
}
