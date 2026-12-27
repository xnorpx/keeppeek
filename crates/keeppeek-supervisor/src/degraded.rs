//! Self-contained degraded diagnostic HTTP server for supervisor failure states.
//!
//! Serves `503 Service Unavailable` diagnostics over plain HTTP/1.1 when the supervised core
//! process crash-loops or the host service cannot complete startup. Runs with zero database or
//! full-config dependencies and drops its `TcpListener` on stop so the core server can reclaim the
//! port cleanly.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tracing::{info, warn};

use crate::ChildPanicReport;
use crate::slots::SupervisorState;

/// Default host address when no config or persisted bind address is available.
pub const DEFAULT_DEGRADED_HOST: &str = "0.0.0.0";

/// Default HTTP port when no config or persisted bind address is available.
pub const DEFAULT_DEGRADED_PORT: u16 = 8081;

/// Maximum number of recent child crash records retained in degraded diagnostics.
pub const MAX_RECENT_CRASHES: usize = 10;

/// Maximum number of sanitized log lines included in degraded diagnostics.
pub const MAX_LOG_TAIL_LINES: usize = 30;

const MAX_LOG_TAIL_READ_BYTES: u64 = 64 * 1024;
const MAX_LOG_LINE_CHARS: usize = 512;
const MAX_CONFIG_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SECRETS_READ_BYTES: u64 = 256 * 1024;
const MAX_HTTP_REQUEST_BYTES: usize = 8 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const GENERIC_REMOTE_MESSAGE: &str =
    "KeepPeek Service Unavailable — inspect from the local network or host logs";

const _: () = {
    assert!(DEFAULT_DEGRADED_PORT > 0);
    assert!(MAX_RECENT_CRASHES > 0);
    assert!(MAX_LOG_TAIL_LINES > 0);
    assert!(MAX_HTTP_REQUEST_BYTES >= 1024);
    assert!(MAX_CONCURRENT_CONNECTIONS > 0);
};

/// Optional redaction hook supplied by host binaries to match their main log scrubber.
pub type TextRedactor = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Category explaining why the supervisor entered degraded diagnostic mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradedReason {
    /// Parsing or reading `config.toml` failed during service boot.
    ConfigError,
    /// Initializing service logging failed during service boot.
    LoggingError,
    /// Starting the child supervisor failed before spawning `keeppeek`.
    SupervisorStartError,
    /// The supervised `keeppeek` process exceeded the crash-loop threshold.
    ChildCrashLoop,
    /// The supervised `keeppeek` process did not reach readiness in time.
    StartupTimeout,
    /// The supervised `keeppeek` process entered a terminal failed state.
    ChildFailed,
}

impl DegradedReason {
    /// Returns the canonical snake-case wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfigError => "config_error",
            Self::LoggingError => "logging_error",
            Self::SupervisorStartError => "supervisor_start_error",
            Self::ChildCrashLoop => "child_crash_loop",
            Self::StartupTimeout => "startup_timeout",
            Self::ChildFailed => "child_failed",
        }
    }

    /// Returns a short operator-facing headline suffix for HTML output.
    #[must_use]
    pub const fn headline(self) -> &'static str {
        match self {
            Self::ConfigError => "Configuration Error",
            Self::LoggingError => "Logging Initialization Failed",
            Self::SupervisorStartError => "Supervisor Startup Failed",
            Self::ChildCrashLoop => "Child Crash Loop",
            Self::StartupTimeout => "Startup Timeout",
            Self::ChildFailed => "Startup Failed",
        }
    }
}

impl fmt::Display for DegradedReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Summary of one recent unexpected child exit or boot failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashRecord {
    /// Whole-millisecond Unix timestamp when the failure occurred.
    pub occurred_at_unix_ms: u64,
    /// RFC 3339 UTC timestamp string for display.
    pub occurred_at_utc: String,
    /// Operating system process identifier of the exited child, if spawned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Elapsed milliseconds between child spawn and failure.
    pub uptime_ms: u64,
    /// Signed OS exit code if the child returned one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Uppercase 8-digit hex formatting of `exit_code` (for Windows NTSTATUS values).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_hex: Option<String>,
    /// Redacted summary of the failure.
    pub detail: String,
}

/// Slot pointers included in degraded diagnostic responses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotSummary {
    /// Currently active slot identifier, if any.
    pub active: Option<String>,
    /// Recorded previous known-good slot identifier, if any.
    pub previous: Option<String>,
    /// Staged pending slot identifier, if any.
    pub pending: Option<String>,
    /// Quarantined slot identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quarantined: Vec<String>,
}

impl SlotSummary {
    /// Extracts core slot pointers from persisted [`SupervisorState`].
    #[must_use]
    pub fn from_state(state: &SupervisorState) -> Self {
        Self {
            active: state
                .core
                .active
                .as_ref()
                .map(|slot| slot.as_str().to_owned()),
            previous: state
                .core
                .previous
                .as_ref()
                .map(|slot| slot.as_str().to_owned()),
            pending: state
                .core
                .pending
                .as_ref()
                .map(|pending| pending.slot.as_str().to_owned()),
            quarantined: state
                .core
                .quarantined
                .iter()
                .map(|slot| slot.as_str().to_owned())
                .collect(),
        }
    }
}

/// Complete redacted diagnostic report served while in degraded mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradedReport {
    /// Structured failure category.
    pub reason: DegradedReason,
    /// Redacted failure message.
    pub detail: String,
    /// Most recent child exit code, if any.
    pub last_exit_code: Option<i32>,
    /// Hex representation of `last_exit_code`, if any.
    pub last_exit_hex: Option<String>,
    /// Compiled host service or supervisor version string.
    pub service_version: String,
    /// Supervisor root directory shown in recovery commands.
    pub supervisor_root: String,
    /// Current A/B slot pointers.
    pub slots: SlotSummary,
    /// Recent crash history (bounded by [`MAX_RECENT_CRASHES`]).
    pub recent_crashes: Vec<CrashRecord>,
    /// Most recent redacted panic report captured from a supervised child, if any.
    pub last_panic: Option<ChildPanicReport>,
    /// Sanitized tail of the service log (bounded by [`MAX_LOG_TAIL_LINES`]).
    pub log_tail: Vec<String>,
    /// RFC 3339 UTC timestamp when degraded mode started.
    pub occurred_at_utc: String,
}

/// Configuration enabling the supervisor's temporary degraded HTTP server.
#[derive(Clone)]
pub struct DegradedServerConfig {
    /// Explicit bind address override, or `None` to resolve via the 3-tier fallback chain.
    pub bind_addr: Option<SocketAddr>,
    /// Optional path to `config.toml` for lenient bind resolution and sibling secret scrubbing.
    pub config_path: Option<PathBuf>,
    /// Optional path to `keeppeek-service.log` for sanitized log tails.
    pub log_file_path: Option<PathBuf>,
    /// Compiled host version string included in diagnostics.
    pub service_version: String,
    /// Optional host-supplied text redactor (for example KeepPeek's `LogHub` redactor).
    pub redactor: Option<TextRedactor>,
    /// Optional resolved `KEEPPEEK_ACCESS_KEY` permitting authenticated remote diagnostics.
    pub access_key: Option<String>,
}

impl fmt::Debug for DegradedServerConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DegradedServerConfig")
            .field("bind_addr", &self.bind_addr)
            .field("config_path", &self.config_path)
            .field("log_file_path", &self.log_file_path)
            .field("service_version", &self.service_version)
            .field("has_redactor", &self.redactor.is_some())
            .field("has_access_key", &self.access_key.is_some())
            .finish()
    }
}

/// Running temporary HTTP server that releases its bound port immediately on stop or drop.
pub struct DegradedHttpServer {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl DegradedHttpServer {
    /// Binds `bind_addr` and spawns the bounded degraded HTTP accept loop.
    ///
    /// # Errors
    /// Returns an I/O error if binding `bind_addr`, enabling non-blocking mode, or spawning the
    /// accept thread fails.
    pub fn start(
        bind_addr: SocketAddr,
        report: DegradedReport,
        access_key: Option<String>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let loop_stop = Arc::clone(&stop);
        let reason_str = report.reason.as_str();
        let shared_report = Arc::new(report);
        let shared_key = access_key
            .filter(|key| !key.trim().is_empty())
            .map(Arc::new);
        let active_connections = Arc::new(AtomicUsize::new(0));

        let join_handle = thread::Builder::new()
            .name("supervisor-degraded-http".to_owned())
            .spawn(move || {
                run_accept_loop(
                    listener,
                    &loop_stop,
                    &shared_report,
                    shared_key.as_ref(),
                    &active_connections,
                );
            })?;

        info!(
            bind = %local_addr,
            reason = reason_str,
            "started degraded diagnostic HTTP server"
        );
        Ok(Self {
            local_addr,
            stop,
            join_handle: Some(join_handle),
        })
    }

    /// Returns the actual bound socket address.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops the accept loop, joins the listener thread, and drops the underlying socket.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
            info!(
                bind = %self.local_addr,
                "stopped degraded diagnostic HTTP server and released port"
            );
        }
    }
}

impl Drop for DegradedHttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Formats an OS exit code as an uppercase 8-digit hex string (such as `0xC0000409`).
#[must_use]
pub fn format_exit_code_hex(code: i32) -> String {
    format!("0x{:08X}", u32::from_ne_bytes(code.to_ne_bytes()))
}

/// Formats a whole-second Unix timestamp as an RFC 3339 UTC string (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_unix_secs_utc(unix_secs: u64) -> String {
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Returns the current RFC 3339 UTC timestamp string.
#[must_use]
pub fn current_utc_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    format_unix_secs_utc(secs)
}

/// Extracts top-level `host` and `port` from `config.toml` text without strict schema checks.
#[must_use]
pub fn parse_bind_from_config_toml(content: &str) -> (Option<String>, Option<u16>) {
    // ponytail: Minimal stdlib top-level `host`/`port` reader keeps zero `toml` dependency in
    // `keeppeek-supervisor`; upgrade to workspace `toml` if bind settings ever move into nested tables.
    let mut host: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut multiline_delim: Option<&'static str> = None;

    for raw_line in content.strip_prefix('\u{feff}').unwrap_or(content).lines() {
        let line = raw_line.trim();
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        let cleaned = strip_toml_comment(line).trim();
        if cleaned.is_empty() {
            continue;
        }
        if let Some(delim) = opens_unclosed_multiline_string(cleaned) {
            multiline_delim = Some(delim);
            continue;
        }
        if cleaned.starts_with('[') && cleaned.ends_with(']') {
            break;
        }
        let Some((raw_key, raw_value)) = cleaned.split_once('=') else {
            continue;
        };
        let value = raw_value.trim();
        match raw_key.trim() {
            "host" => {
                if let Some(parsed) = parse_toml_string(value)
                    && !parsed.is_empty()
                {
                    host = Some(parsed.to_owned());
                }
            }
            "port" => {
                if let Ok(parsed) = value.replace('_', "").parse::<u16>()
                    && parsed > 0
                {
                    port = Some(parsed);
                }
            }
            _ => {}
        }
    }
    (host, port)
}

/// Resolves the degraded server bind address using the 3-tier fallback chain.
///
/// Order: explicit override -> lenient `config.toml` top-level `host`/`port` ->
/// `last_known_bind` from `supervisor-state.json` -> `0.0.0.0:8081`.
#[must_use]
pub fn resolve_degraded_bind_addr(
    explicit: Option<SocketAddr>,
    config_path: Option<&Path>,
    last_known_bind: Option<&str>,
) -> SocketAddr {
    if let Some(addr) = explicit {
        return addr;
    }
    if let Some(path) = config_path
        && let Some(addr) = read_bind_from_config_file(path)
    {
        return addr;
    }
    if let Some(saved) = last_known_bind
        && let Some(addr) = parse_socket_addr_string(saved)
    {
        return addr;
    }
    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), DEFAULT_DEGRADED_PORT)
}

/// Parses a `host` and `port` pair into a concrete [`SocketAddr`].
#[must_use]
pub fn resolve_host_port(host: &str, port: u16) -> Option<SocketAddr> {
    let trimmed = host.trim();
    if trimmed.is_empty() || port == 0 {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, port));
    }
    (trimmed, port).to_socket_addrs().ok()?.next()
}

/// Converts a server listen address into a connectable local HTTP health probe address.
#[must_use]
pub const fn local_probe_addr_for_bind(bind_addr: SocketAddr) -> SocketAddr {
    match bind_addr {
        SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v4.port())
        }
        SocketAddr::V6(v6) if v6.ip().is_unspecified() => {
            SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), v6.port())
        }
        other => other,
    }
}

/// Probes `addr` with a bounded HTTP/1.1 `GET /` request and accepts any `2xx` or `3xx` status.
///
/// # Errors
/// Returns a concise reason when connecting, writing, reading, or status validation fails.
pub fn probe_http_health(addr: SocketAddr, timeout: Duration) -> Result<(), String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|error| format!("connect: {error}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|error| format!("write: {error}"))?;
    let _ = stream.flush();

    let mut buffer = [0_u8; 128];
    let read_bytes = stream
        .read(&mut buffer)
        .map_err(|error| format!("read: {error}"))?;
    if read_bytes == 0 {
        return Err("empty HTTP response".to_owned());
    }
    let header_line = String::from_utf8_lossy(&buffer[..read_bytes]);
    let status_line = header_line.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|token| token.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {status_line:?}"))?;
    if (200..400).contains(&status_code) {
        Ok(())
    } else {
        Err(format!("unhealthy HTTP status {status_code}"))
    }
}

/// Loads sibling `secrets.toml` values leniently for redaction and `KEEPPEEK_ACCESS_KEY` lookup.
#[must_use]
pub fn load_lenient_secrets_and_access_key(config_path: &Path) -> (Vec<String>, Option<String>) {
    let env_access_key = std::env::var("KEEPPEEK_ACCESS_KEY")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value != "0");

    let Some(parent) = config_path.parent() else {
        let mut secrets = Vec::new();
        if let Some(key) = env_access_key.as_ref() {
            secrets.push(key.clone());
        }
        return (secrets, env_access_key);
    };
    let secrets_path = parent.join("secrets.toml");
    let mut secret_values = Vec::new();
    let mut file_access_key = None;

    if let Some(content) = read_bounded_utf8(&secrets_path, MAX_SECRETS_READ_BYTES) {
        for line in content.strip_prefix('\u{feff}').unwrap_or(&content).lines() {
            let cleaned = strip_toml_comment(line.trim()).trim();
            let Some((raw_key, raw_value)) = cleaned.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            let Some(value) = parse_toml_string(raw_value.trim()) else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            secret_values.push(value.to_owned());
            if key == "KEEPPEEK_ACCESS_KEY" && value != "0" {
                file_access_key = Some(value.to_owned());
            }
        }
    }
    if let Some(key) = env_access_key.as_ref() {
        secret_values.push(key.clone());
    }
    (secret_values, env_access_key.or(file_access_key))
}

/// Scrubs credentials, configured secrets, and sensitive paths from diagnostic text.
#[must_use]
pub fn scrub_diagnostic_text(
    input: &str,
    custom_redactor: Option<&TextRedactor>,
    extra_secrets: &[String],
) -> String {
    let mut text = custom_redactor.map_or_else(|| input.to_owned(), |redactor| redactor(input));
    for secret in extra_secrets {
        if !secret.is_empty() {
            text = text.replace(secret, "[REDACTED]");
        }
    }
    scrub_url_credentials(&text)
}

/// Scrubs every text field of a [`ChildPanicReport`] before logging or HTTP display.
#[must_use]
pub fn scrub_panic_report(
    report: &ChildPanicReport,
    custom_redactor: Option<&TextRedactor>,
    extra_secrets: &[String],
) -> ChildPanicReport {
    ChildPanicReport {
        pid: report.pid,
        thread: report
            .thread
            .as_deref()
            .map(|value| scrub_diagnostic_text(value, custom_redactor, extra_secrets)),
        message: scrub_diagnostic_text(&report.message, custom_redactor, extra_secrets),
        location: report
            .location
            .as_deref()
            .map(|value| scrub_diagnostic_text(value, custom_redactor, extra_secrets)),
        backtrace: report
            .backtrace
            .as_deref()
            .map(|value| scrub_diagnostic_text(value, custom_redactor, extra_secrets)),
        occurred_at_unix_ms: report.occurred_at_unix_ms,
    }
}

/// Reads the bounded sanitized tail of a service log file.
#[must_use]
pub fn read_sanitized_log_tail(
    log_path: &Path,
    custom_redactor: Option<&TextRedactor>,
    extra_secrets: &[String],
) -> Vec<String> {
    let Ok(mut file) = File::open(log_path) else {
        return Vec::new();
    };
    let Ok(metadata) = file.metadata() else {
        return Vec::new();
    };
    let file_len = metadata.len();
    let start_offset = file_len.saturating_sub(MAX_LOG_TAIL_READ_BYTES);
    if start_offset > 0 && file.seek(SeekFrom::Start(start_offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_LOG_TAIL_READ_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = raw.lines().collect();
    if start_offset > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let non_empty: Vec<&str> = lines
        .into_iter()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    let skip = non_empty.len().saturating_sub(MAX_LOG_TAIL_LINES);
    non_empty
        .into_iter()
        .skip(skip)
        .map(|line| {
            let scrubbed = scrub_diagnostic_text(line, custom_redactor, extra_secrets);
            truncate_chars(&scrubbed, MAX_LOG_LINE_CHARS)
        })
        .collect()
}

/// Returns true when `ip` is loopback, private RFC1918/ULA, or link-local.
#[must_use]
pub const fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_private() || mapped.is_link_local();
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

fn run_accept_loop(
    listener: TcpListener,
    stop: &AtomicBool,
    report: &Arc<DegradedReport>,
    access_key: Option<&Arc<String>>,
    active_connections: &Arc<AtomicUsize>,
) {
    // Runs until `stop` is set. Non-blocking poll guarantees quick port release on stop.
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if active_connections.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                active_connections.fetch_add(1, Ordering::AcqRel);
                let conn_report = Arc::clone(report);
                let conn_key = access_key.cloned();
                let conn_counter = Arc::clone(active_connections);
                let spawned = thread::Builder::new()
                    .name("degraded-http-conn".to_owned())
                    .spawn(move || {
                        let _guard = ConnectionCountGuard(conn_counter);
                        handle_connection(stream, peer, &conn_report, conn_key.as_deref());
                    });
                if spawned.is_err() {
                    active_connections.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(error) => {
                warn!(%error, "degraded HTTP listener accept error");
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
        }
    }
}

struct ConnectionCountGuard(Arc<AtomicUsize>);

impl Drop for ConnectionCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
}

fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    report: &DegradedReport,
    access_key: Option<&String>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

    let Some(request) = read_http_request(&mut stream) else {
        return;
    };
    let is_head = request.method.eq_ignore_ascii_case("HEAD");
    let authorized =
        client_authorized_for_details(peer.ip(), &request.headers, access_key.map(String::as_str));
    let wants_json = request_prefers_json(&request.path, &request.headers);

    let (content_type, extra_headers, body) = if wants_json {
        (
            "application/json; charset=utf-8",
            "",
            render_json_body(report, authorized),
        )
    } else {
        (
            "text/html; charset=utf-8",
            "Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n",
            render_html_body(report, authorized),
        )
    };

    let response_head = format!(
        "HTTP/1.1 503 Service Unavailable\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Retry-After: 30\r\n\
         X-Content-Type-Options: nosniff\r\n\
         {extra_headers}\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(response_head.as_bytes());
    if !is_head {
        let _ = stream.write_all(body.as_bytes());
    }
    let _ = stream.flush();
}

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedHttpRequest> {
    let mut buffer = vec![0_u8; MAX_HTTP_REQUEST_BYTES];
    let mut total = 0_usize;
    while total < buffer.len() {
        match stream.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(read_bytes) => {
                total += read_bytes;
                if buffer[..total]
                    .windows(4)
                    .any(|window| window == b"\r\n\r\n")
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if total == 0 {
        return None;
    }
    let text = String::from_utf8_lossy(&buffer[..total]);
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let raw_target = parts.next()?;
    let path = raw_target
        .split_once('?')
        .map_or(raw_target, |(path_part, _)| path_part)
        .to_owned();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    Some(ParsedHttpRequest {
        method,
        path,
        headers,
    })
}

fn client_authorized_for_details(
    peer_ip: IpAddr,
    headers: &[(String, String)],
    access_key: Option<&str>,
) -> bool {
    if let Some(expected) = access_key.filter(|value| !value.is_empty())
        && has_matching_access_key(headers, expected)
    {
        return true;
    }
    let forwarded = headers
        .iter()
        .any(|(name, _)| name == "x-forwarded-for" || name == "forwarded");
    is_local_or_private_ip(peer_ip) && !forwarded
}

fn has_matching_access_key(headers: &[(String, String)], expected: &str) -> bool {
    for (name, value) in headers {
        let candidate = if name == "authorization" {
            let mut parts = value.split_whitespace();
            match (parts.next(), parts.next(), parts.next()) {
                (Some(scheme), Some(token), None) if scheme.eq_ignore_ascii_case("bearer") => {
                    Some(token)
                }
                _ => None,
            }
        } else if name == "x-keeppeek-access-key" {
            Some(value.as_str())
        } else {
            None
        };
        if let Some(token) = candidate
            && constant_time_str_eq(token, expected)
        {
            return true;
        }
    }
    false
}

fn constant_time_str_eq(left: &str, right: &str) -> bool {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    if left_bytes.len() != right_bytes.len() {
        return false;
    }
    bool::from(left_bytes.ct_eq(right_bytes))
}

fn request_prefers_json(path: &str, headers: &[(String, String)]) -> bool {
    if path == "/health" || path == "/api" || path.starts_with("/api/") {
        return true;
    }
    headers
        .iter()
        .find(|(name, _)| name == "accept")
        .is_some_and(|(_, value)| accept_header_prefers_json(value))
}

fn accept_header_prefers_json(accept: &str) -> bool {
    let lower = accept.to_ascii_lowercase();
    let Some(json_pos) = lower.find("application/json") else {
        return false;
    };
    lower
        .find("text/html")
        .is_none_or(|html_pos| json_pos < html_pos)
}

#[derive(Serialize)]
struct DetailedJsonPayload<'a> {
    status: &'static str,
    reason: &'static str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_exit_hex: Option<&'a str>,
    service_version: &'a str,
    slots: &'a SlotSummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recent_crashes: &'a Vec<CrashRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_panic: Option<&'a ChildPanicReport>,
    entered_degraded_at: &'a str,
}

#[derive(Serialize)]
struct GenericJsonPayload {
    status: &'static str,
    message: &'static str,
}

fn render_json_body(report: &DegradedReport, authorized: bool) -> String {
    if !authorized {
        let payload = GenericJsonPayload {
            status: "degraded",
            message: GENERIC_REMOTE_MESSAGE,
        };
        return serde_json::to_string_pretty(&payload)
            .unwrap_or_else(|_| "{\"status\":\"degraded\"}".to_owned());
    }
    let payload = DetailedJsonPayload {
        status: "degraded",
        reason: report.reason.as_str(),
        message: &report.detail,
        last_exit_code: report.last_exit_code,
        last_exit_hex: report.last_exit_hex.as_deref(),
        service_version: &report.service_version,
        slots: &report.slots,
        recent_crashes: &report.recent_crashes,
        last_panic: report.last_panic.as_ref(),
        entered_degraded_at: &report.occurred_at_utc,
    };
    serde_json::to_string_pretty(&payload)
        .unwrap_or_else(|_| "{\"status\":\"degraded\"}".to_owned())
}

fn render_html_body(report: &DegradedReport, authorized: bool) -> String {
    if !authorized {
        return format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
             <title>KeepPeek Service Unavailable</title>\
             <style>body{{font-family:system-ui,sans-serif;background:#111418;color:#e6edf3;\
             margin:0;padding:2rem;line-height:1.5}}.card{{max-width:44rem;margin:0 auto;\
             background:#161b22;border:1px solid #30363d;border-radius:8px;padding:1.5rem}}\
             h1{{margin:0 0 .75rem;font-size:1.35rem;color:#ff7b72}}</style></head>\
             <body><main class=\"card\"><h1>KeepPeek Service Unavailable</h1>\
             <p>{}</p></main></body></html>",
            escape_html(GENERIC_REMOTE_MESSAGE)
        );
    }

    let exit_summary = match (report.last_exit_code, report.last_exit_hex.as_deref()) {
        (Some(code), Some(hex)) => format!("{code} ({hex})"),
        (Some(code), None) => code.to_string(),
        _ => "n/a".to_owned(),
    };
    let crash_rows = render_crash_rows(&report.recent_crashes);
    let panic_block = render_panic_block(report.last_panic.as_ref());
    let log_block = render_log_tail_block(&report.log_tail);
    let recovery = render_recovery_commands(&report.supervisor_root);
    let quarantined = if report.slots.quarantined.is_empty() {
        "none".to_owned()
    } else {
        report.slots.quarantined.join(", ")
    };

    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>KeepPeek Service Degraded</title>\
         <style>\
         body{{font-family:system-ui,-apple-system,sans-serif;background:#0d1117;color:#e6edf3;\
         margin:0;padding:1.5rem;line-height:1.5}}\
         main{{max-width:60rem;margin:0 auto}}\
         .card{{background:#161b22;border:1px solid #30363d;border-radius:8px;padding:1.25rem;\
         margin-bottom:1rem}}\
         h1{{margin:0 0 .5rem;font-size:1.4rem;color:#ff7b72}}\
         h2{{margin:0 0 .75rem;font-size:1.05rem;color:#79c0ff}}\
         .badge{{display:inline-block;padding:.15rem .5rem;border-radius:4px;background:#3d1d20;\
         color:#ffa198;font-family:ui-monospace,monospace;font-size:.85rem}}\
         dl{{display:grid;grid-template-columns:max-content 1fr;gap:.35rem 1rem;margin:0}}\
         dt{{color:#8b949e;font-weight:600}}dd{{margin:0;word-break:break-word}}\
         pre,code{{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.85rem}}\
         pre{{background:#0d1117;border:1px solid #30363d;border-radius:6px;padding:.75rem;\
         overflow-x:auto;margin:.5rem 0 0;white-space:pre-wrap;word-break:break-word}}\
         table{{width:100%;border-collapse:collapse;font-size:.85rem}}\
         th,td{{text-align:left;padding:.4rem .5rem;border-bottom:1px solid #21262d;vertical-align:top}}\
         th{{color:#8b949e}}\
         </style></head><body><main>\
         <section class=\"card\">\
         <h1>KeepPeek Service Degraded — {}</h1>\
         <p><span class=\"badge\">{}</span></p>\
         <pre>{}</pre>\
         </section>\
         <section class=\"card\"><h2>Version &amp; Slot Summary</h2><dl>\
         <dt>Service Version</dt><dd><code>{}</code></dd>\
         <dt>Entered Degraded At</dt><dd><code>{}</code></dd>\
         <dt>Last Exit Code</dt><dd><code>{}</code></dd>\
         <dt>Active Slot</dt><dd><code>{}</code></dd>\
         <dt>Previous Slot</dt><dd><code>{}</code></dd>\
         <dt>Pending Slot</dt><dd><code>{}</code></dd>\
         <dt>Quarantined Slots</dt><dd><code>{}</code></dd>\
         </dl></section>\
         {panic_block}\
         {crash_rows}\
         {log_block}\
         <section class=\"card\"><h2>Recovery Commands</h2>\
         <p>Run on the host machine to roll back or reset to the installed fallback binary:</p>\
         <pre>{}</pre></section>\
         </main></body></html>",
        escape_html(report.reason.headline()),
        escape_html(report.reason.as_str()),
        escape_html(&report.detail),
        escape_html(&report.service_version),
        escape_html(&report.occurred_at_utc),
        escape_html(&exit_summary),
        escape_html(report.slots.active.as_deref().unwrap_or("fallback / none")),
        escape_html(report.slots.previous.as_deref().unwrap_or("none")),
        escape_html(report.slots.pending.as_deref().unwrap_or("none")),
        escape_html(&quarantined),
        escape_html(&recovery),
    )
}

fn render_crash_rows(crashes: &[CrashRecord]) -> String {
    if crashes.is_empty() {
        return String::new();
    }
    let mut rows = String::from(
        "<section class=\"card\"><h2>Recent Crash Timeline</h2>\
         <table><thead><tr><th>Time (UTC)</th><th>PID</th><th>Uptime</th>\
         <th>Exit</th><th>Detail</th></tr></thead><tbody>",
    );
    for crash in crashes {
        let pid_str = crash
            .pid
            .map_or_else(|| "-".to_owned(), |pid| pid.to_string());
        let exit_str = match (crash.exit_code, crash.exit_hex.as_deref()) {
            (Some(code), Some(hex)) => format!("{code} ({hex})"),
            (Some(code), None) => code.to_string(),
            _ => "-".to_owned(),
        };
        rows.push_str(&format!(
            "<tr><td><code>{}</code></td><td><code>{}</code></td>\
             <td><code>{} ms</code></td><td><code>{}</code></td><td>{}</td></tr>",
            escape_html(&crash.occurred_at_utc),
            escape_html(&pid_str),
            crash.uptime_ms,
            escape_html(&exit_str),
            escape_html(&crash.detail),
        ));
    }
    rows.push_str("</tbody></table></section>");
    rows
}

fn render_panic_block(panic: Option<&ChildPanicReport>) -> String {
    let Some(panic) = panic else {
        return String::new();
    };
    let thread = panic.thread.as_deref().unwrap_or("unnamed");
    let location = panic.location.as_deref().unwrap_or("unknown");
    let backtrace_html = panic.backtrace.as_deref().map_or_else(String::new, |bt| {
        format!(
            "<details><summary>Backtrace</summary><pre>{}</pre></details>",
            escape_html(bt)
        )
    });
    format!(
        "<section class=\"card\"><h2>Last Child Panic</h2><dl>\
         <dt>PID</dt><dd><code>{}</code></dd>\
         <dt>Thread</dt><dd><code>{}</code></dd>\
         <dt>Location</dt><dd><code>{}</code></dd>\
         </dl><pre>{}</pre>{backtrace_html}</section>",
        panic.pid,
        escape_html(thread),
        escape_html(location),
        escape_html(&panic.message),
    )
}

fn render_log_tail_block(log_tail: &[String]) -> String {
    if log_tail.is_empty() {
        return String::new();
    }
    let joined = log_tail.join("\n");
    format!(
        "<section class=\"card\"><h2>Recent Service Log (Sanitized)</h2><pre>{}</pre></section>",
        escape_html(&joined)
    )
}

fn render_recovery_commands(supervisor_root: &str) -> String {
    let quoted_root = quote_shell_arg(supervisor_root);
    format!(
        "keeppeek-supervisor rollback --root {quoted_root} --component core --apply --wait\n\
         keeppeek-supervisor reset-fallback --root {quoted_root} --component core\n\
         keeppeek-supervisor apply --root {quoted_root} --component core --restart-if-no-pending --wait"
    )
}

fn quote_shell_arg(value: &str) -> String {
    if value.contains(' ') || value.contains('\t') {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn read_bind_from_config_file(path: &Path) -> Option<SocketAddr> {
    let content = read_bounded_utf8(path, MAX_CONFIG_READ_BYTES)?;
    let (host, port) = parse_bind_from_config_toml(&content);
    if host.is_none() && port.is_none() {
        return None;
    }
    let resolved_host = host.as_deref().unwrap_or(DEFAULT_DEGRADED_HOST);
    let resolved_port = port.unwrap_or(DEFAULT_DEGRADED_PORT);
    resolve_host_port(resolved_host, resolved_port)
}

fn parse_socket_addr_string(raw: &str) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Some(addr);
    }
    let (host, port_str) = trimmed.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    resolve_host_port(clean_host, port)
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn scrub_url_credentials(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut cursor = input;
    while let Some(scheme_pos) = cursor.find("://") {
        let after_scheme = scheme_pos + 3;
        output.push_str(&cursor[..after_scheme]);
        let rest = &cursor[after_scheme..];
        let authority_end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '\'' | ')'))
            .unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            output.push_str("[REDACTED]@");
            output.push_str(&authority[at_pos + 1..]);
        } else {
            output.push_str(authority);
        }
        cursor = &rest[authority_end..];
    }
    output.push_str(cursor);
    output
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn opens_unclosed_multiline_string(line: &str) -> Option<&'static str> {
    for delim in ["\"\"\"", "'''"] {
        if let Some(pos) = line.find(delim)
            && !line[pos + 3..].contains(delim)
        {
            return Some(delim);
        }
    }
    None
}

fn parse_toml_string(raw: &str) -> Option<&str> {
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(inner.trim());
    }
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(inner.trim());
    }
    None
}

const fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm avoids external date crates in the supervisor.
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    fn sample_report() -> DegradedReport {
        DegradedReport {
            reason: DegradedReason::ChildCrashLoop,
            detail: "keeppeek exceeded 3 unexpected exits within 180000 ms".to_owned(),
            last_exit_code: Some(-1_073_740_791),
            last_exit_hex: Some(format_exit_code_hex(-1_073_740_791)),
            service_version: "0.1.0 (test)".to_owned(),
            supervisor_root: r"C:\ProgramData\KeepPeek\supervisor".to_owned(),
            slots: SlotSummary {
                active: Some("main-0.1.0+478-07d59acbe11b52ba".to_owned()),
                previous: Some("main-0.1.0+476-eb3123c3331a17ab".to_owned()),
                pending: None,
                quarantined: vec!["main-0.1.0+477-0123456789abcdef".to_owned()],
            },
            recent_crashes: vec![CrashRecord {
                occurred_at_unix_ms: 1_798_392_599_000,
                occurred_at_utc: "2026-12-27T17:29:59Z".to_owned(),
                pid: Some(4321),
                uptime_ms: 1200,
                exit_code: Some(-1_073_740_791),
                exit_hex: Some("0xC0000409".to_owned()),
                detail: "child exited with code -1073740791".to_owned(),
            }],
            last_panic: Some(ChildPanicReport {
                pid: 4321,
                thread: Some("notification-keeppeek-service".to_owned()),
                message: "uri scheme is https, provider is Rustls".to_owned(),
                location: Some("ureq/transport/mod.rs:517:17".to_owned()),
                backtrace: Some("0: keeppeek::notifications::send".to_owned()),
                occurred_at_unix_ms: 1_798_392_599_000,
            }),
            log_tail: vec!["2026-12-27T17:29:59Z ERROR crash <script>".to_owned()],
            occurred_at_utc: "2026-12-27T17:29:59Z".to_owned(),
        }
    }

    fn send_raw_http(addr: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(addr).expect("degraded server must accept");
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn formats_ntstatus_hex_and_utc_timestamps() {
        assert_eq!(format_exit_code_hex(-1_073_740_791), "0xC0000409");
        assert_eq!(format_exit_code_hex(1), "0x00000001");
        assert_eq!(format_unix_secs_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_secs_utc(1_798_392_599), "2026-12-27T17:29:59Z");
    }

    #[test]
    fn lenient_bind_parser_reads_top_level_host_and_port_despite_broken_later_sections() {
        let broken_toml = "\u{feff}\
            host = \"127.0.0.1\" # bind loopback\n\
            port = 9091\n\
            [server]\n\
            unknown_future_key = { broken syntax\n\
            host = \"10.0.0.1\"\n\
            port = 1234\n";
        let (host, port) = parse_bind_from_config_toml(broken_toml);
        assert_eq!(host.as_deref(), Some("127.0.0.1"));
        assert_eq!(port, Some(9091));
    }

    #[test]
    fn ip_scoping_and_access_key_authorization_enforced() {
        assert!(is_local_or_private_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_local_or_private_ip(IpAddr::V4(Ipv4Addr::new(
            192, 168, 1, 20
        ))));
        assert!(is_local_or_private_ip(IpAddr::V4(Ipv4Addr::new(
            10, 0, 0, 5
        ))));
        assert!(is_local_or_private_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_local_or_private_ip(IpAddr::V4(Ipv4Addr::new(
            203, 0, 113, 10
        ))));

        let public_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        assert!(!client_authorized_for_details(
            public_ip,
            &[],
            Some("secret-uuid")
        ));
        assert!(client_authorized_for_details(
            public_ip,
            &[("authorization".to_owned(), "Bearer secret-uuid".to_owned())],
            Some("secret-uuid"),
        ));
        assert!(!client_authorized_for_details(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            &[("x-forwarded-for".to_owned(), "203.0.113.10".to_owned())],
            Some("secret-uuid"),
        ));
    }

    #[test]
    fn degraded_http_server_serves_503_json_html_redacts_remote_and_releases_port() {
        let mut server = DegradedHttpServer::start(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            sample_report(),
            Some("valid-access-key".to_owned()),
        )
        .expect("server must start");
        let addr = server.local_addr();

        let json_resp = send_raw_http(
            addr,
            "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(json_resp.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
        assert!(json_resp.contains("Cache-Control: no-store\r\n"));
        assert!(json_resp.contains("Retry-After: 30\r\n"));
        assert!(json_resp.contains("\"reason\": \"child_crash_loop\""));
        assert!(json_resp.contains("\"last_exit_hex\": \"0xC0000409\""));

        let html_resp = send_raw_http(
            addr,
            "GET / HTTP/1.1\r\nHost: localhost\r\nAccept: text/html\r\nConnection: close\r\n\r\n",
        );
        assert!(html_resp.contains("Content-Type: text/html; charset=utf-8"));
        assert!(html_resp.contains("KeepPeek Service Degraded"));
        assert!(html_resp.contains("&lt;script&gt;"));
        assert!(html_resp.contains("keeppeek-supervisor rollback --root"));

        let proxied_unauth = send_raw_http(
            addr,
            "GET /health HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: 203.0.113.10\r\n\r\n",
        );
        assert!(proxied_unauth.contains(GENERIC_REMOTE_MESSAGE));
        assert!(!proxied_unauth.contains("main-0.1.0+478"));

        let proxied_auth = send_raw_http(
            addr,
            "GET /health HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: 203.0.113.10\r\nAuthorization: Bearer valid-access-key\r\n\r\n",
        );
        assert!(proxied_auth.contains("main-0.1.0+478"));

        server.stop();
        let rebound =
            TcpListener::bind(addr).expect("port must be released immediately after stop");
        drop(rebound);
    }

    #[test]
    fn scrub_diagnostic_text_redacts_secrets_and_url_credentials() {
        let scrubbed = scrub_diagnostic_text(
            "failed rtsp://admin:hunter2@192.168.1.50/stream with token super-secret",
            None,
            &["super-secret".to_owned()],
        );
        assert!(!scrubbed.contains("hunter2"));
        assert!(!scrubbed.contains("super-secret"));
        assert!(scrubbed.contains("rtsp://[REDACTED]@192.168.1.50/stream"));
        assert!(scrubbed.contains("[REDACTED]"));
    }
}
