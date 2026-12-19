//! Pure synchronous SMTP alert receiver and MIME attachment parser for IP cameras.

use super::{
    auth::{
        AuthDirectory, CameraFence, CameraIngestTarget, ConnectionPermit, IngressBudgetGuard,
        MAX_GLOBAL_INGRESS_BYTES,
    },
    config::{IngestProtocol, SmtpConfig},
    events::{
        acquire_media_permit, bound_event_text, classify_event_kind, current_unix_ms,
        emit_normalized_image_event_span, emit_text_or_clip_event, is_smtp_test_message,
        normalize_event_jpeg,
    },
    ftp::{RecentJpegCache, evict_recent_jpeg},
    runtime::WakeRegistry,
    snapshot::SnapshotTrigger,
};
use crate::{
    keeppeek::KeepPeekEvent,
    privacy::{MediaPermit, PrivacyRegistry},
    shutdown::Shutdown,
};
use base64::Engine;
use polling::{Event as PollEvent, Events as PollEvents, PollMode, Poller};
use std::{
    io::{BufRead, BufReader, ErrorKind, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex, atomic::AtomicUsize, mpsc::SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(50);
const CLIENT_READ_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LINE_BYTES: usize = 4096;
const MAX_COMMANDS_PER_SESSION: usize = 128;
const MAX_SMTP_IMAGES: usize = 4;
const MAX_MIME_DEPTH: usize = 3;
const MAX_MIME_PARTS: usize = 32;
const SESSION_TIMEOUT_MULTIPLIER: u32 = 4;

pub(super) struct SmtpServer {
    addr: SocketAddr,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    listener_thread: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct SmtpServerState {
    config: SmtpConfig,
    auth: Arc<AuthDirectory>,
    tx: SyncSender<KeepPeekEvent>,
    wake_registry: WakeRegistry,
    snapshot_trigger: SnapshotTrigger,
    privacy: Option<Arc<PrivacyRegistry>>,
    recent_jpegs: RecentJpegCache,
    shutdown: Shutdown,
    active_connections: Arc<AtomicUsize>,
    global_ingress_bytes: Arc<AtomicUsize>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

struct SmtpSession<'a> {
    state: &'a SmtpServerState,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer_ip: IpAddr,
    authenticated: Option<(Arc<CameraIngestTarget>, CameraFence)>,
    mail_from: bool,
    rcpt_to: bool,
    session_deadline: Instant,
    idle_timeout: Duration,
}

pub(super) struct ParsedEmail {
    pub subject: String,
    pub body_text: String,
    pub images: Vec<Vec<u8>>,
}

pub(super) struct SmtpServerStart {
    pub config: SmtpConfig,
    pub auth: Arc<AuthDirectory>,
    pub tx: SyncSender<KeepPeekEvent>,
    pub wake_registry: WakeRegistry,
    pub snapshot_trigger: SnapshotTrigger,
    pub privacy: Option<Arc<PrivacyRegistry>>,
    pub global_ingress_bytes: Arc<AtomicUsize>,
    pub recent_jpegs: RecentJpegCache,
    pub shutdown: Shutdown,
}

impl SmtpServer {
    pub(super) fn start(params: SmtpServerStart) -> anyhow::Result<Self> {
        let listener = TcpListener::bind(params.config.bind)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let workers = Arc::new(Mutex::new(Vec::new()));
        let state = SmtpServerState {
            config: params.config,
            auth: params.auth,
            tx: params.tx,
            wake_registry: params.wake_registry,
            snapshot_trigger: params.snapshot_trigger,
            privacy: params.privacy,
            recent_jpegs: params.recent_jpegs,
            shutdown: params.shutdown,
            active_connections: Arc::new(AtomicUsize::new(0)),
            global_ingress_bytes: params.global_ingress_bytes,
            workers: Arc::clone(&workers),
        };
        let listener_thread = thread::Builder::new()
            .name("smtp-ingest-accept".to_owned())
            .spawn(move || run_accept_loop(listener, state))?;
        Ok(Self {
            addr,
            workers,
            listener_thread: Some(listener_thread),
        })
    }

    pub(super) const fn addr(&self) -> SocketAddr {
        self.addr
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

fn run_accept_loop(listener: TcpListener, state: SmtpServerState) {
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
                    tracing::warn!(%error, "SMTP ingest accept error");
                    if state.shutdown.wait_timeout(ACCEPT_POLL_INTERVAL) {
                        break;
                    }
                }
            }
        }
    }
}

fn accept_connection(mut stream: TcpStream, peer: SocketAddr, state: &SmtpServerState) {
    let _ = stream.set_nodelay(true);
    let Some(permit) =
        ConnectionPermit::try_acquire(&state.active_connections, state.config.max_connections)
    else {
        let _ = write_smtp_line(&mut stream, "421 Too many connections; try again later");
        return;
    };
    let worker_state = state.clone();
    let peer_ip = peer.ip().to_canonical();
    let Ok(handle) = thread::Builder::new()
        .name(format!("smtp-ingest-{peer_ip}"))
        .spawn(move || {
            let _permit = permit;
            if let Err(error) = handle_client(stream, peer_ip, &worker_state) {
                tracing::debug!(peer = %peer_ip, %error, "SMTP ingest session closed");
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

fn handle_client(
    stream: TcpStream,
    peer_ip: IpAddr,
    state: &SmtpServerState,
) -> anyhow::Result<()> {
    tracing::debug!(peer = %peer_ip, "SMTP ingest connection accepted");
    let idle_timeout = Duration::from_secs(state.config.idle_timeout_secs);
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(CLIENT_READ_POLL_INTERVAL.min(idle_timeout)))?;
    stream.set_write_timeout(Some(idle_timeout))?;
    let writer = stream.try_clone()?;
    let reader = BufReader::new(stream);
    let session_deadline = Instant::now() + idle_timeout.saturating_mul(SESSION_TIMEOUT_MULTIPLIER);
    let mut session = SmtpSession {
        state,
        reader,
        writer,
        peer_ip,
        authenticated: None,
        mail_from: false,
        rcpt_to: false,
        session_deadline,
        idle_timeout,
    };
    session.reply("220 keeppeek.local ESMTP ready")?;
    for _ in 0..MAX_COMMANDS_PER_SESSION {
        let deadline = session.session_deadline.min(Instant::now() + idle_timeout);
        let line = match read_bounded_line(
            &mut session.reader,
            MAX_LINE_BYTES,
            deadline,
            &state.shutdown,
        ) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                let _ = session.reply("500 5.5.2 Line too long");
                break;
            }
            Err(error) => return Err(error.into()),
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
    let _ = session.writer.shutdown(std::net::Shutdown::Write);
    Ok(())
}

impl<'a> SmtpSession<'a> {
    fn reply(&mut self, line: &str) -> std::io::Result<()> {
        write_smtp_line(&mut self.writer, line)
    }

    fn dispatch(&mut self, verb: &str, arg: &str) -> anyhow::Result<bool> {
        match verb {
            "EHLO" => self.reply_ehlo()?,
            "HELO" => self.reply("250 keeppeek.local")?,
            "STARTTLS" => {
                tracing::warn!(peer = %self.peer_ip, "SMTP ingest rejected STARTTLS request");
                self.reply("454 TLS not available on local ingest listener")?;
            }
            "NOOP" => self.reply("250 2.0.0 OK")?,
            "RSET" => {
                self.mail_from = false;
                self.rcpt_to = false;
                self.reply("250 2.0.0 Reset OK")?;
            }
            "QUIT" => {
                self.reply("221 2.0.0 Bye")?;
                return Ok(true);
            }
            "AUTH" => self.handle_auth(arg)?,
            "MAIL" | "RCPT" | "DATA" if self.authenticated.is_none() => {
                self.reply("530 5.7.0 Authentication required")?;
            }
            "MAIL" if arg.to_ascii_uppercase().starts_with("FROM:") => {
                self.mail_from = true;
                self.rcpt_to = false;
                self.reply("250 2.1.0 Sender OK")?;
            }
            "RCPT" if arg.to_ascii_uppercase().starts_with("TO:") => {
                if !self.mail_from {
                    self.reply("503 5.5.1 Send MAIL FROM first")?;
                } else {
                    self.rcpt_to = true;
                    self.reply("250 2.1.5 Recipient OK")?;
                }
            }
            "DATA" => return Ok(self.handle_data()?),
            _ => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    command = %verb,
                    "SMTP ingest rejected unsupported command",
                );
                self.reply("502 5.5.1 Command not implemented")?;
            }
        }
        Ok(false)
    }

    fn reply_ehlo(&mut self) -> std::io::Result<()> {
        let max_bytes = self.state.config.max_message_bytes;
        let response =
            format!("250-keeppeek.local\r\n250-AUTH PLAIN LOGIN\r\n250 SIZE {max_bytes}\r\n");
        self.writer.write_all(response.as_bytes())?;
        self.writer.flush()
    }

    fn handle_auth(&mut self, arg: &str) -> std::io::Result<()> {
        let (mech, rest) = split_command(arg);
        match mech.as_str() {
            "PLAIN" => self.handle_auth_plain(rest),
            "LOGIN" => self.handle_auth_login(rest),
            _ => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    mechanism = %mech,
                    "SMTP ingest rejected unsupported AUTH mechanism",
                );
                self.reply("504 5.5.4 Unrecognized authentication type")
            }
        }
    }

    fn read_auth_line(&mut self) -> std::io::Result<Option<String>> {
        let deadline = self
            .session_deadline
            .min(Instant::now() + self.idle_timeout);
        match read_bounded_line(
            &mut self.reader,
            MAX_LINE_BYTES,
            deadline,
            &self.state.shutdown,
        ) {
            Ok(opt) => Ok(opt),
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                let _ = self.reply("500 5.5.2 Line too long");
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    fn handle_auth_plain(&mut self, initial: &str) -> std::io::Result<()> {
        let token = if initial.is_empty() {
            self.reply("334 ")?;
            let Some(line) = self.read_auth_line()? else {
                return Ok(());
            };
            line.trim().to_owned()
        } else {
            initial.trim().to_owned()
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(token.as_bytes()) else {
            return self.reply("501 5.5.4 Invalid base64 encoding");
        };
        let parts: Vec<&[u8]> = decoded.split(|&b| b == 0).collect();
        if parts.len() != 3 {
            return self.reply("501 5.5.4 Invalid AUTH PLAIN payload");
        }
        let Ok(username) = std::str::from_utf8(parts[1]) else {
            return self.reply("535 5.7.8 Authentication failed");
        };
        let Ok(password) = std::str::from_utf8(parts[2]) else {
            return self.reply("535 5.7.8 Authentication failed");
        };
        self.finish_auth(username, password)
    }

    fn handle_auth_login(&mut self, initial: &str) -> std::io::Result<()> {
        let user_token = if initial.is_empty() {
            self.reply("334 VXNlcm5hbWU6")?;
            let Some(line) = self.read_auth_line()? else {
                return Ok(());
            };
            line.trim().to_owned()
        } else {
            initial.trim().to_owned()
        };
        self.reply("334 UGFzc3dvcmQ6")?;
        let Some(pass_line) = self.read_auth_line()? else {
            return Ok(());
        };
        let Ok(user_bytes) =
            base64::engine::general_purpose::STANDARD.decode(user_token.as_bytes())
        else {
            return self.reply("501 5.5.4 Invalid base64 encoding");
        };
        let Ok(pass_bytes) =
            base64::engine::general_purpose::STANDARD.decode(pass_line.trim().as_bytes())
        else {
            return self.reply("501 5.5.4 Invalid base64 encoding");
        };
        let (Ok(username), Ok(password)) = (
            std::str::from_utf8(&user_bytes),
            std::str::from_utf8(&pass_bytes),
        ) else {
            return self.reply("535 5.7.8 Authentication failed");
        };
        self.finish_auth(username, password)
    }

    fn finish_auth(&mut self, username: &str, password: &str) -> std::io::Result<()> {
        match self.state.auth.authenticate_fenced(
            IngestProtocol::Smtp,
            self.peer_ip,
            username,
            password,
        ) {
            Ok((target, fence)) => {
                tracing::info!(
                    peer = %self.peer_ip,
                    camera_id = %target.camera_id,
                    username = %username,
                    "SMTP ingest authenticated",
                );
                self.authenticated = Some((target, fence));
                self.reply("235 2.7.0 Authentication successful")
            }
            Err(reason) => {
                tracing::warn!(
                    peer = %self.peer_ip,
                    username = %username,
                    ?reason,
                    "SMTP ingest authentication rejected",
                );
                self.authenticated = None;
                self.reply("535 5.7.8 Authentication failed")
            }
        }
    }

    fn handle_data(&mut self) -> std::io::Result<bool> {
        if !self.mail_from || !self.rcpt_to {
            self.reply("503 5.5.1 Bad sequence of commands")?;
            return Ok(false);
        }
        let Some((target, fence)) = self
            .authenticated
            .as_ref()
            .map(|(t, f)| (Arc::clone(t), f.clone()))
        else {
            self.reply("530 5.7.0 Authentication required")?;
            return Ok(false);
        };
        if !fence.is_current() {
            self.authenticated = None;
            self.mail_from = false;
            self.rcpt_to = false;
            self.reply("530 5.7.0 Camera ingest inactive")?;
            return Ok(false);
        }
        let permit = acquire_media_permit(self.state.privacy.as_ref(), &target.camera_id);
        if permit.is_none() {
            evict_recent_jpeg(&self.state.recent_jpegs, &target.camera_id);
        }
        self.reply("354 End data with <CR><LF>.<CR><LF>")?;
        let mut budget = IngressBudgetGuard::new(
            Arc::clone(&self.state.global_ingress_bytes),
            MAX_GLOBAL_INGRESS_BYTES,
        );
        let raw_message = match read_smtp_data(
            &mut self.reader,
            self.state.config.max_message_bytes,
            self.idle_timeout,
            self.session_deadline,
            &mut budget,
            &self.state.shutdown,
        ) {
            Ok(bytes) => bytes,
            Err(DataReadError::TooLarge) => {
                self.mail_from = false;
                self.rcpt_to = false;
                self.reply("552 5.3.4 Message size exceeds fixed maximum")?;
                return Ok(false);
            }
            Err(DataReadError::LineTooLong) => {
                self.mail_from = false;
                self.rcpt_to = false;
                self.reply("500 5.5.2 Line too long")?;
                return Ok(true);
            }
            Err(DataReadError::Io) => return Ok(true),
        };
        self.mail_from = false;
        self.rcpt_to = false;
        process_smtp_message(self.state, &target, &fence, &raw_message, permit);
        self.reply("250 2.0.0 OK")?;
        Ok(false)
    }
}

enum DataReadError {
    TooLarge,
    LineTooLong,
    Io,
}

fn read_smtp_data(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    idle_timeout: Duration,
    session_deadline: Instant,
    budget: &mut IngressBudgetGuard,
    shutdown: &Shutdown,
) -> Result<Vec<u8>, DataReadError> {
    let mut message = Vec::new();
    let mut oversized = false;
    loop {
        let deadline = session_deadline.min(Instant::now() + idle_timeout);
        let line = match read_raw_line_until_lf(reader, MAX_LINE_BYTES, deadline, shutdown) {
            Ok(Some(line)) => line,
            Ok(None) => return Err(DataReadError::Io),
            Err(error) if error.kind() == ErrorKind::InvalidData => {
                return Err(DataReadError::LineTooLong);
            }
            Err(_) => return Err(DataReadError::Io),
        };
        let stripped = line
            .strip_suffix(b"\r\n")
            .or_else(|| line.strip_suffix(b"\n"));
        let content = stripped.unwrap_or(&line);
        if content == b"." {
            return if oversized {
                Err(DataReadError::TooLarge)
            } else {
                Ok(message)
            };
        }
        let unstuffed = if content.starts_with(b"..") {
            &content[1..]
        } else {
            content
        };
        if !oversized {
            let add_len = unstuffed.len().saturating_add(2);
            if message.len().saturating_add(add_len) > max_bytes || !budget.try_reserve(add_len) {
                oversized = true;
                message.clear();
                budget.release_all();
            } else {
                message.extend_from_slice(unstuffed);
                message.extend_from_slice(b"\r\n");
            }
        }
    }
}

fn process_smtp_message(
    state: &SmtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    raw_message: &[u8],
    permit: Option<Option<MediaPermit>>,
) {
    let parsed = parse_email_message(raw_message);
    tracing::info!(
        ip = %target.ip,
        camera_id = %target.camera_id,
        bytes = raw_message.len(),
        subject = %parsed.subject,
        image_count = parsed.images.len(),
        "SMTP ingest received message",
    );
    if is_smtp_test_message(&parsed.subject, &parsed.body_text, parsed.images.len()) {
        tracing::info!(ip = %target.ip, subject = %parsed.subject, "ignored SMTP test email");
        return;
    }
    let Some(permit) = permit else {
        evict_recent_jpeg(&state.recent_jpegs, &target.camera_id);
        tracing::debug!(ip = %target.ip, "ignored SMTP alert while privacy active");
        return;
    };
    if !fence.is_current() {
        tracing::debug!(ip = %target.ip, "ignored SMTP alert for inactive or superseded camera");
        return;
    }
    let hint = format!("{}\n{}", parsed.subject, parsed.body_text);
    let kind = classify_event_kind(&hint);
    let text = format_smtp_event_text(&parsed.subject, &parsed.body_text);
    let snap_permit = permit.clone();
    let emit_and_wake =
        || emit_smtp_alert_and_wake(state, target, fence, kind, text, parsed.images);
    let delivered = match permit {
        Some(guard) => {
            let res = guard.deliver(emit_and_wake);
            if res.is_none() {
                evict_recent_jpeg(&state.recent_jpegs, &target.camera_id);
            }
            res
        }
        None => Some(emit_and_wake()),
    };
    if let Some(Some(event_id)) = delivered {
        state
            .snapshot_trigger
            .trigger_with_permit(target, fence, event_id, snap_permit);
    }
}

fn emit_smtp_alert_and_wake(
    state: &SmtpServerState,
    target: &CameraIngestTarget,
    fence: &CameraFence,
    kind: &str,
    text: Option<String>,
    images: Vec<Vec<u8>>,
) -> Option<String> {
    if !fence.is_current() {
        return None;
    }
    let now_ms = current_unix_ms();
    let mut snap_event_id = None;
    if !images.is_empty() {
        emit_normalized_image_event_span(
            &state.tx,
            target,
            kind,
            "smtp",
            images,
            text,
            (now_ms, now_ms),
        );
    } else if let Some(event_id) =
        emit_text_or_clip_event(&state.tx, target, kind, "smtp", now_ms, now_ms, text)
        && target.smtp_wake_snapshot
    {
        snap_event_id = Some(event_id);
    }
    if target.smtp_wake_record_secs > 0 {
        state
            .wake_registry
            .request_wake(target.ip, Duration::from_secs(target.smtp_wake_record_secs));
    }
    snap_event_id
}

pub(super) fn parse_email_message(raw: &[u8]) -> ParsedEmail {
    let (headers_raw, body_raw) = split_header_and_body(raw);
    let headers = unfold_headers(headers_raw);
    let subject = decode_rfc2047_header(&header_value(&headers, "subject").unwrap_or_default());
    let content_type = header_value(&headers, "content-type")
        .unwrap_or_else(|| "text/plain; charset=utf-8".to_owned());
    let cte = header_value(&headers, "content-transfer-encoding").unwrap_or_default();

    let mut collector = MimeCollector::default();
    collector.collect(
        MimePartInput {
            content_type: &content_type,
            cte: &cte,
            disposition: "",
            body: body_raw,
        },
        0,
    );
    let body_text = if !collector.plain_parts.is_empty() {
        collector.plain_parts.join("\n")
    } else {
        collector.html_parts.join("\n")
    };
    ParsedEmail {
        subject,
        body_text,
        images: collector.images,
    }
}

pub(super) fn format_smtp_event_text(subject: &str, body_text: &str) -> Option<String> {
    let subj = subject.trim();
    let cleaned_lines: Vec<&str> = body_text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !is_reolink_boilerplate_line(line)
                && (subj.is_empty() || !line.eq_ignore_ascii_case(subj))
        })
        .collect();
    let cleaned_body = cleaned_lines.join(" · ");
    match (subj, cleaned_body.as_str()) {
        ("", "") => None,
        ("", body) => bound_event_text(body),
        (s, "") => bound_event_text(s),
        (s, body) => bound_event_text(&format!("{s} - {body}")),
    }
}

fn is_reolink_boilerplate_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "please check the attached",
        "please see the attached",
        "this is an automatically generated",
        "do not reply",
        "sent from reolink",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

fn strip_html_tags(raw: &str) -> String {
    let without_style = strip_html_element_blocks(raw, "style");
    let without_script = strip_html_element_blocks(&without_style, "script");
    let replaced = without_script.replace("&nbsp;", " ");
    let mut out = String::with_capacity(replaced.len());
    let mut in_tag = false;
    for ch in replaced.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !out.ends_with('\n') && !out.is_empty() {
                    out.push(' ');
                }
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn strip_html_element_blocks(raw: &str, tag: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = lower[cursor..].find(&open_pat) {
        let start = cursor + rel_start;
        let after_name = start + open_pat.len();
        let valid_open = lower
            .as_bytes()
            .get(after_name)
            .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace());
        if !valid_open {
            out.push_str(&raw[cursor..after_name]);
            cursor = after_name;
            continue;
        }
        out.push_str(&raw[cursor..start]);
        let Some(rel_open_end) = lower[after_name..].find('>') else {
            return out;
        };
        let content_start = after_name + rel_open_end + 1;
        let mut search = content_start;
        let mut closed_at = None;
        while let Some(rel_close) = lower[search..].find(&close_pat) {
            let close_pos = search + rel_close;
            let after_close = close_pos + close_pat.len();
            let valid_close = lower
                .as_bytes()
                .get(after_close)
                .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace());
            if valid_close && let Some(rel_gt) = lower[after_close..].find('>') {
                closed_at = Some(after_close + rel_gt + 1);
                break;
            }
            search = after_close;
        }
        match closed_at {
            Some(end) => cursor = end,
            None => return out,
        }
    }
    out.push_str(&raw[cursor..]);
    out
}

fn split_header_and_body(raw: &[u8]) -> (&[u8], &[u8]) {
    let crlf = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4));
    let lf = raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2));
    match (crlf, lf) {
        (Some((p1, l1)), Some((p2, l2))) => {
            if p1 <= p2 {
                (&raw[..p1], &raw[p1 + l1..])
            } else {
                (&raw[..p2], &raw[p2 + l2..])
            }
        }
        (Some((p, l)), None) | (None, Some((p, l))) => (&raw[..p], &raw[p + l..]),
        (None, None) => (raw, &[]),
    }
}

fn unfold_headers(headers_raw: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(headers_raw);
    let mut unfolded: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed_end = line.trim_end_matches('\r');
        if (trimmed_end.starts_with(' ') || trimmed_end.starts_with('\t'))
            && let Some(prev) = unfolded.last_mut()
        {
            prev.push(' ');
            prev.push_str(trimmed_end.trim());
        } else if !trimmed_end.is_empty() {
            unfolded.push(trimmed_end.to_owned());
        }
    }
    unfolded
        .into_iter()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect()
}

fn header_value(headers: &[(String, String)], key: &str) -> Option<String> {
    headers
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

#[derive(Default)]
struct MimeCollector {
    part_count: usize,
    plain_parts: Vec<String>,
    html_parts: Vec<String>,
    images: Vec<Vec<u8>>,
}

struct MimePartInput<'a> {
    content_type: &'a str,
    cte: &'a str,
    disposition: &'a str,
    body: &'a [u8],
}

impl MimeCollector {
    fn collect(&mut self, part: MimePartInput<'_>, depth: usize) {
        if depth > MAX_MIME_DEPTH || self.part_count >= MAX_MIME_PARTS {
            return;
        }
        let ct_lower = part.content_type.to_ascii_lowercase();
        if ct_lower.contains("multipart/")
            && let Some(boundary) = extract_param(part.content_type, "boundary")
        {
            self.collect_multipart(part.body, &boundary, depth);
            return;
        }
        if is_jpeg_part(&ct_lower, part.disposition, part.content_type) {
            if self.images.len() < MAX_SMTP_IMAGES
                && let Some(bytes) =
                    decode_transfer_encoding(part.cte, part.body).and_then(normalize_event_jpeg)
            {
                self.images.push(bytes);
            }
            return;
        }
        if ct_lower.starts_with("text/plain") {
            self.push_text_part(part.cte, part.body, false);
        } else if ct_lower.starts_with("text/html") {
            self.push_text_part(part.cte, part.body, true);
        }
    }

    fn collect_multipart(&mut self, body: &[u8], boundary: &str, depth: usize) {
        for sub_part in split_multipart(body, boundary) {
            if self.part_count >= MAX_MIME_PARTS {
                break;
            }
            self.part_count += 1;
            let (part_hdr_bytes, part_body) = split_header_and_body(sub_part);
            let part_hdrs = unfold_headers(part_hdr_bytes);
            let sub_ct =
                header_value(&part_hdrs, "content-type").unwrap_or_else(|| "text/plain".to_owned());
            let sub_cte = header_value(&part_hdrs, "content-transfer-encoding").unwrap_or_default();
            let sub_disp = header_value(&part_hdrs, "content-disposition").unwrap_or_default();
            self.collect(
                MimePartInput {
                    content_type: &sub_ct,
                    cte: &sub_cte,
                    disposition: &sub_disp,
                    body: part_body,
                },
                depth + 1,
            );
        }
    }

    fn push_text_part(&mut self, cte: &str, body: &[u8], is_html: bool) {
        let Some(bytes) = decode_transfer_encoding(cte, body) else {
            return;
        };
        let raw_text = String::from_utf8_lossy(&bytes);
        let extracted = if is_html {
            strip_html_tags(&raw_text)
        } else {
            raw_text.into_owned()
        };
        let trimmed = extracted.trim();
        let target = if is_html {
            &mut self.html_parts
        } else {
            &mut self.plain_parts
        };
        if !trimmed.is_empty() && target.len() < 4 {
            target.push(trimmed.chars().take(512).collect());
        }
    }
}

fn decode_transfer_encoding(cte: &str, body: &[u8]) -> Option<Vec<u8>> {
    let normalized = cte.trim();
    if normalized.eq_ignore_ascii_case("base64") {
        decode_base64_ignoring_ws(body)
    } else if normalized.eq_ignore_ascii_case("quoted-printable") {
        Some(decode_quoted_printable(body))
    } else {
        Some(body.to_vec())
    }
}

fn decode_quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut idx = 0usize;
    while idx < input.len() {
        if input[idx] == b'=' {
            if let Some(after_break) = match_qp_soft_break(input, idx) {
                idx = after_break;
                continue;
            }
            if idx + 2 < input.len()
                && let Some(byte) = decode_hex_pair(input[idx + 1], input[idx + 2])
            {
                out.push(byte);
                idx += 3;
                continue;
            }
        }
        out.push(input[idx]);
        idx += 1;
    }
    out
}

fn match_qp_soft_break(input: &[u8], eq_pos: usize) -> Option<usize> {
    let mut cursor = eq_pos + 1;
    while matches!(input.get(cursor), Some(b' ' | b'\t')) {
        cursor += 1;
    }
    if input.get(cursor..cursor + 2) == Some(b"\r\n") {
        Some(cursor + 2)
    } else if input.get(cursor) == Some(&b'\n') {
        Some(cursor + 1)
    } else {
        None
    }
}

fn decode_hex_pair(hi: u8, lo: u8) -> Option<u8> {
    let high = char::from(hi).to_digit(16)?;
    let low = char::from(lo).to_digit(16)?;
    u8::try_from((high << 4) | low).ok()
}

fn is_jpeg_part(ct_lower: &str, disposition: &str, raw_ct: &str) -> bool {
    if ct_lower.starts_with("image/jpeg") || ct_lower.starts_with("image/jpg") {
        return true;
    }
    let filename = extract_param(disposition, "filename")
        .or_else(|| extract_param(raw_ct, "name"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    filename.ends_with(".jpg") || filename.ends_with(".jpeg")
}

fn decode_base64_ignoring_ws(input: &[u8]) -> Option<Vec<u8>> {
    let mut clean = Vec::with_capacity(input.len());
    for &b in input {
        if !b.is_ascii_whitespace() {
            clean.push(b);
        }
    }
    base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .ok()
}

pub(super) fn decode_rfc2047_header(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut prev_was_encoded = false;
    while let Some(start) = rest.find("=?") {
        let prefix = &rest[..start];
        if !prev_was_encoded || !prefix.trim().is_empty() {
            out.push_str(prefix);
        }
        let after_start = &rest[start + 2..];
        let Some((decoded, remaining)) = try_decode_rfc2047_word(after_start) else {
            out.push_str("=?");
            rest = after_start;
            prev_was_encoded = false;
            continue;
        };
        out.push_str(&decoded);
        rest = remaining;
        prev_was_encoded = true;
    }
    out.push_str(rest);
    out
}

fn try_decode_rfc2047_word(after_prefix: &str) -> Option<(String, &str)> {
    let charset_end = after_prefix.find('?')?;
    let after_charset = &after_prefix[charset_end + 1..];
    let enc_end = after_charset.find('?')?;
    let encoding = &after_charset[..enc_end];
    let payload_and_rest = &after_charset[enc_end + 1..];
    let close = payload_and_rest.find("?=")?;
    let encoded = &payload_and_rest[..close];
    let remaining = &payload_and_rest[close + 2..];

    let bytes = match encoding {
        "B" | "b" => decode_base64_ignoring_ws(encoded.as_bytes())?,
        "Q" | "q" => decode_rfc2047_q_word(encoded.as_bytes())?,
        _ => return None,
    };
    Some((String::from_utf8_lossy(&bytes).into_owned(), remaining))
}

fn decode_rfc2047_q_word(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'_' => {
                out.push(b' ');
                i += 1;
            }
            b'=' if i + 2 < input.len() => {
                let hex = std::str::from_utf8(&input[i + 1..i + 3]).ok()?;
                let val = u8::from_str_radix(hex, 16).ok()?;
                out.push(val);
                i += 3;
            }
            b'=' => return None,
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    Some(out)
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut parts = Vec::new();
    let mut search_from = 0usize;
    let mut current_start: Option<usize> = None;

    while let Some(rel) = find_bytes(&body[search_from..], delim_bytes) {
        let pos = search_from + rel;
        let Some((is_closing, next_start)) = match_boundary_at(body, pos, delim_bytes) else {
            search_from = pos + 1;
            continue;
        };
        if let Some(start) = current_start
            && start <= pos
        {
            let slice = strip_trailing_crlf(&body[start..pos]);
            if !slice.is_empty() {
                parts.push(slice);
            }
        }
        if is_closing {
            break;
        }
        current_start = Some(next_start);
        search_from = next_start;
    }
    parts
}

fn match_boundary_at(body: &[u8], pos: usize, delim_bytes: &[u8]) -> Option<(bool, usize)> {
    if pos > 0 && body[pos - 1] != b'\n' {
        return None;
    }
    if !body[pos..].starts_with(delim_bytes) {
        return None;
    }
    let mut cursor = pos + delim_bytes.len();
    let is_closing = body[cursor..].starts_with(b"--");
    if is_closing {
        cursor += 2;
    }
    while matches!(body.get(cursor), Some(b' ' | b'\t')) {
        cursor += 1;
    }
    if body[cursor..].starts_with(b"\r\n") {
        Some((is_closing, cursor + 2))
    } else if body[cursor..].starts_with(b"\n") {
        Some((is_closing, cursor + 1))
    } else if cursor == body.len() {
        Some((is_closing, cursor))
    } else {
        None
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn strip_trailing_crlf(bytes: &[u8]) -> &[u8] {
    bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes)
}

fn extract_param(header: &str, key: &str) -> Option<String> {
    for segment in header.split(';').skip(1) {
        let Some((name, val)) = segment.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(key) {
            let trimmed = val.trim().trim_matches('"');
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    deadline: Instant,
    shutdown: &Shutdown,
) -> std::io::Result<Option<String>> {
    read_raw_line_until_lf(reader, max_bytes, deadline, shutdown)
        .map(|opt| opt.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

fn read_raw_line_until_lf(
    reader: &mut BufReader<TcpStream>,
    max_bytes: usize,
    deadline: Instant,
    shutdown: &Shutdown,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    let mut exceeded = false;
    let mut discarded = 0usize;
    let discard_limit = max_bytes.saturating_mul(16);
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
            if exceeded {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidData,
                    "SMTP line exceeds limit",
                ));
            }
            return Ok((!bytes.is_empty()).then_some(bytes));
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |pos| pos + 1);
        if exceeded || bytes.len().saturating_add(take) > max_bytes {
            exceeded = true;
            bytes.clear();
            reader.consume(take);
            discarded = discarded.saturating_add(take);
            if newline.is_some() || discarded >= discard_limit {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidData,
                    "SMTP line exceeds limit",
                ));
            }
            continue;
        }
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            return Ok(Some(bytes));
        }
    }
}

fn split_command(line: &str) -> (String, &str) {
    match line.split_once(' ') {
        Some((verb, rest)) => (verb.trim().to_ascii_uppercase(), rest.trim_start()),
        None => (line.trim().to_ascii_uppercase(), ""),
    }
}

fn write_smtp_line(writer: &mut TcpStream, line: &str) -> std::io::Result<()> {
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
