use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use digest_auth::{Algorithm, AlgorithmType, AuthContext, AuthorizationHeader, HttpMethod, Qop};
use subtle::ConstantTimeEq;

use crate::endpoints::{find_override, param_value, parse_query, route, split_target};
use crate::{
    AuthMode, EventPart, NONCE_HISTORY_MAX, NONCES_MAX, REQUESTS_MAX, Reply, Shared, State,
};

const REALM: &str = "Login to Dahua";
const HEADERS_BYTES_MAX: usize = 16 * 1024;
const BODY_BYTES_MAX: usize = 256 * 1024;
const DELAY_MAX: Duration = Duration::from_secs(60);
const LIVE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// One captured fixture request with redacted diagnostic output.
#[derive(Clone)]
pub struct CapturedRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    authenticated: bool,
}

impl CapturedRequest {
    /// Returns the received HTTP method.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Returns the exact received path and query string.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Returns a named header value using a case-insensitive lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Returns the captured request body bytes.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Reports whether the request passed authentication.
    pub const fn authenticated(&self) -> bool {
        self.authenticated
    }
}

impl fmt::Debug for CapturedRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CapturedRequest")
            .field("method", &self.method)
            .field("authenticated", &self.authenticated)
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

enum AuthOutcome {
    Authenticated,
    Unauthorized { stale: bool },
    LockedOut,
}

pub fn handle(socket: TcpStream, shared: &Shared) -> anyhow::Result<()> {
    let mut reader = BufReader::new(socket);
    let mut request = read_request(&mut reader)?;
    let is_audio_post =
        request.method == "POST" && split_target(&request.target).0 == "/cgi-bin/audio.cgi";
    let auth_outcome = authenticate(&request, shared);
    request.authenticated = matches!(auth_outcome, AuthOutcome::Authenticated);

    let (scripted, redirect_location) = {
        let mut state = shared.state.lock().unwrap();
        if shared.continuous {
            if state.requests.len() >= REQUESTS_MAX {
                state.requests.remove(0);
            }
        } else {
            anyhow::ensure!(
                state.requests.len() < REQUESTS_MAX,
                "fake request history exhausted"
            );
        }
        state.requests.push(request.clone());
        (state.scripts.pop_front(), state.redirect_location.clone())
    };
    shared.changed.notify_all();

    if let Some(reply) = scripted {
        return send_reply(reader.get_mut(), reply, shared);
    }
    if let Some(location) = redirect_location {
        let reply = Reply::redirect(302, &location);
        return send_reply(reader.get_mut(), reply, shared);
    }
    match auth_outcome {
        AuthOutcome::LockedOut => return send_reply(reader.get_mut(), lockout_reply(), shared),
        AuthOutcome::Unauthorized { stale } => {
            let reply = challenge_reply(shared, stale);
            return send_reply(reader.get_mut(), reply, shared);
        }
        AuthOutcome::Authenticated => {}
    }

    if is_audio_post {
        let override_reply = {
            let state = shared.state.lock().unwrap();
            let (path, _) = split_target(&request.target);
            find_override(&state.endpoint_replies, &request.target, path)
        };
        return match override_reply {
            Some(reply) => send_reply(reader.get_mut(), reply, shared),
            None => crate::audio::handle(&mut reader, &request, shared),
        };
    }

    if shared.continuous {
        let (path, query) = split_target(&request.target);
        let params = parse_query(query);
        if path == "/cgi-bin/eventManager.cgi" && param_value(&params, "action") == Some("attach") {
            let use_live = {
                let state = shared.state.lock().unwrap();
                find_override(&state.endpoint_replies, &request.target, path).is_none()
                    && state.event_scripts.is_empty()
            };
            if use_live {
                return stream_live_events(reader.get_mut(), shared);
            }
        }
    }

    let reply = route(&request, &mut shared.state.lock().unwrap())?;
    shared.changed.notify_all();
    send_reply(reader.get_mut(), reply, shared)
}

fn stream_live_events(socket: &mut TcpStream, shared: &Shared) -> anyhow::Result<()> {
    socket.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=myboundary\r\nConnection: close\r\n\r\n",
    )?;
    socket.flush()?;
    let mut cursor = shared.state.lock().unwrap().next_live_event_seq;
    let heartbeat = EventPart::new("Heartbeat", "Pulse", 0, None).render_default_bytes();
    while !shared.stopped.load(Ordering::Acquire) {
        let batch = {
            let state = shared.state.lock().unwrap();
            let (state, _) = shared
                .changed
                .wait_timeout_while(state, LIVE_HEARTBEAT_INTERVAL, |state| {
                    !shared.stopped.load(Ordering::Acquire) && state.next_live_event_seq <= cursor
                })
                .unwrap();
            if shared.stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut items = Vec::new();
            for (seq, bytes) in &state.live_events {
                if *seq > cursor {
                    items.push(bytes.clone());
                    cursor = *seq;
                }
            }
            items
        };
        if batch.is_empty() {
            socket.write_all(&heartbeat)?;
        } else {
            for bytes in batch {
                socket.write_all(&bytes)?;
            }
        }
        socket.flush()?;
    }
    Ok(())
}

fn send_reply(socket: &mut TcpStream, reply: Reply, shared: &Shared) -> anyhow::Result<()> {
    for (delay, bytes) in reply.fragments {
        anyhow::ensure!(delay <= DELAY_MAX, "fake response delay exceeds limit");
        if (!delay.is_zero() && shared.wait(delay)) || shared.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        socket.write_all(&bytes)?;
    }
    if reply.hold {
        shared.wait(DELAY_MAX);
    }
    Ok(())
}

fn read_request(reader: &mut BufReader<TcpStream>) -> anyhow::Result<CapturedRequest> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut bytes = Vec::new();
    let mut byte = [0_u8; 1];
    while !bytes.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(
            bytes.len() < HEADERS_BYTES_MAX && Instant::now() < deadline,
            "fake request headers exceeded limits"
        );
        reader.read_exact(&mut byte)?;
        bytes.push(byte[0]);
    }
    let mut slots = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut slots);
    anyhow::ensure!(
        parsed.parse(&bytes)?.is_complete(),
        "fake received incomplete headers"
    );
    let mut headers = BTreeMap::new();
    for header in parsed.headers {
        anyhow::ensure!(
            headers
                .insert(
                    header.name.to_ascii_lowercase(),
                    std::str::from_utf8(header.value)?.to_owned()
                )
                .is_none(),
            "fake received duplicate headers"
        );
    }
    let method = parsed.method.unwrap_or_default().to_owned();
    let target = parsed.path.unwrap_or_default().to_owned();
    let is_audio_post = method == "POST" && split_target(&target).0 == "/cgi-bin/audio.cgi";
    let body = if is_audio_post {
        Vec::new()
    } else {
        read_fixed_body(reader, &headers, deadline)?
    };
    Ok(CapturedRequest {
        method,
        target,
        headers,
        body,
        authenticated: false,
    })
}

fn read_fixed_body(
    reader: &mut BufReader<TcpStream>,
    headers: &BTreeMap<String, String>,
    deadline: Instant,
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        !headers.contains_key("transfer-encoding"),
        "fake requires explicit request length on non-audio requests"
    );
    let length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    anyhow::ensure!(length <= BODY_BYTES_MAX, "fake request body exceeded limit");
    let mut body = vec![0_u8; length];
    for chunk in body.chunks_mut(8192) {
        anyhow::ensure!(Instant::now() < deadline, "fake request deadline expired");
        reader.read_exact(chunk)?;
    }
    Ok(body)
}

fn authenticate(request: &CapturedRequest, shared: &Shared) -> AuthOutcome {
    {
        let state = shared.state.lock().unwrap();
        if state.locked_out {
            return AuthOutcome::LockedOut;
        }
    }
    if shared.auth_mode == AuthMode::None {
        return AuthOutcome::Authenticated;
    }
    let Some(header) = request.header("authorization") else {
        return AuthOutcome::Unauthorized { stale: false };
    };
    let Some((scheme, rest)) = header.split_once(' ') else {
        return record_auth_failure(shared, false);
    };
    if scheme.eq_ignore_ascii_case("Basic") {
        let allowed = matches!(shared.auth_mode, AuthMode::Basic | AuthMode::DigestOrBasic);
        if allowed && verify_basic(rest.trim(), shared) {
            shared.state.lock().unwrap().failed_auth_attempts = 0;
            return AuthOutcome::Authenticated;
        }
        return record_auth_failure(shared, false);
    }
    if scheme.eq_ignore_ascii_case("Digest") {
        let allowed = matches!(shared.auth_mode, AuthMode::Digest | AuthMode::DigestOrBasic);
        if !allowed {
            return record_auth_failure(shared, false);
        }
        return verify_digest(request, header, shared);
    }
    record_auth_failure(shared, false)
}

fn verify_basic(token: &str, shared: &Shared) -> bool {
    let raw = format!("{}:{}", shared.username, shared.password);
    let expected = encode_base64(raw.as_bytes());
    bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
}

fn verify_digest(request: &CapturedRequest, header: &str, shared: &Shared) -> AuthOutcome {
    let Ok(mut auth) = AuthorizationHeader::parse(header) else {
        return record_auth_failure(shared, false);
    };
    if auth.realm != REALM
        || auth.username != shared.username
        || auth.uri != request.target
        || auth.qop != Some(Qop::AUTH)
        || auth.cnonce.is_none()
        || auth.algorithm != Algorithm::new(AlgorithmType::MD5, false)
    {
        return record_auth_failure(shared, false);
    }
    let Ok(method) = http_method(&request.method) else {
        return record_auth_failure(shared, false);
    };
    let supplied = auth.response.clone();
    let context = AuthContext::new_with_method(
        shared.username.as_str(),
        shared.password.as_str(),
        request.target.as_str(),
        Some(request.body.as_slice()),
        method,
    );
    auth.digest(&context);
    if !bool::from(supplied.as_bytes().ct_eq(auth.response.as_bytes())) {
        return record_auth_failure(shared, false);
    }
    validate_digest_nonce(auth, shared)
}

fn validate_digest_nonce(auth: AuthorizationHeader, shared: &Shared) -> AuthOutcome {
    let mut state = shared.state.lock().unwrap();
    if state.stale_nonces_remaining > 0 {
        state.stale_nonces_remaining -= 1;
        rotate_nonce(&mut state);
        return AuthOutcome::Unauthorized { stale: true };
    }
    let current = format_nonce(state.nonce_counter);
    if auth.nonce != current {
        if state.previous_nonces.iter().any(|old| old == &auth.nonce) {
            return AuthOutcome::Unauthorized { stale: true };
        }
        return record_auth_failure_locked(&mut state, shared.lockout_after, false);
    }
    let Some(cnonce) = auth.cnonce else {
        return record_auth_failure_locked(&mut state, shared.lockout_after, false);
    };
    let key = (auth.nonce, cnonce);
    if state.digest_counts.len() >= NONCES_MAX && !state.digest_counts.contains_key(&key) {
        if shared.continuous {
            state.digest_counts.pop_first();
        } else {
            return record_auth_failure_locked(&mut state, shared.lockout_after, false);
        }
    }
    let count = state.digest_counts.entry(key).or_default();
    if auth.nc <= *count {
        return record_auth_failure_locked(&mut state, shared.lockout_after, false);
    }
    *count = auth.nc;
    state.failed_auth_attempts = 0;
    AuthOutcome::Authenticated
}

fn record_auth_failure(shared: &Shared, stale: bool) -> AuthOutcome {
    let mut state = shared.state.lock().unwrap();
    record_auth_failure_locked(&mut state, shared.lockout_after, stale)
}

fn record_auth_failure_locked(
    state: &mut State,
    lockout_after: Option<u32>,
    stale: bool,
) -> AuthOutcome {
    state.failed_auth_attempts = state.failed_auth_attempts.saturating_add(1);
    if lockout_after.is_some_and(|max| state.failed_auth_attempts >= max) {
        state.locked_out = true;
        return AuthOutcome::LockedOut;
    }
    AuthOutcome::Unauthorized { stale }
}

pub fn rotate_nonce(state: &mut State) {
    let old = format_nonce(state.nonce_counter);
    if state.previous_nonces.len() >= NONCE_HISTORY_MAX {
        state.previous_nonces.pop_front();
    }
    state.previous_nonces.push_back(old);
    state.nonce_counter = state.nonce_counter.saturating_add(1);
}

fn format_nonce(counter: u64) -> String {
    format!("dahua-nonce-{counter:016x}")
}

fn challenge_reply(shared: &Shared, stale: bool) -> Reply {
    if shared.auth_mode == AuthMode::Basic {
        return Reply::raw(
            format!(
                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"{REALM}\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes(),
        );
    }
    let nonce = format_nonce(shared.state.lock().unwrap().nonce_counter);
    let stale_attr = if stale { ", stale=true" } else { "" };
    Reply::raw(
        format!(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"{REALM}\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\"{stale_attr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes(),
    )
}

fn lockout_reply() -> Reply {
    let body = b"Error\r\nToo Many Attempts!\r\n";
    let mut bytes = format!(
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    Reply::raw(bytes)
}

fn http_method(method: &str) -> Result<HttpMethod<'_>, ()> {
    match method {
        "GET" => Ok(HttpMethod::GET),
        "PUT" => Ok(HttpMethod::PUT),
        "POST" => Ok(HttpMethod::POST),
        "DELETE" => Ok(HttpMethod::DELETE),
        _ => Err(()),
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[usize::from(b0 >> 2)] as char);
        out.push(TABLE[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        out.push(if chunk.len() > 1 {
            TABLE[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[usize::from(b2 & 0x3f)] as char
        } else {
            '='
        });
    }
    out
}
