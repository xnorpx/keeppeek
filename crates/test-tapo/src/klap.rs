use std::io::Write;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::crypto::{
    KlapCipher, ct_eq_bytes, klap_v1_auth_hash, klap_v1_handshake1_hash, klap_v1_handshake2_hash,
    klap_v2_auth_hash, klap_v2_handshake1_hash, klap_v2_handshake2_hash,
};
use crate::endpoints::{DispatchOutcome, dispatch_json};
use crate::http::{RawHttpRequest, read_http_request, send_reply};
use crate::legacy::{reap_finished, register_socket};
use crate::profile::ControlTransport;
use crate::state::{CONNECTIONS_MAX, CapturedRequest, KlapSession, Shared};

pub struct KlapServer {
    pub address: SocketAddr,
    handle: Option<JoinHandle<()>>,
}

impl KlapServer {
    pub fn start(bind_ip: Ipv4Addr, port: u16, shared: Arc<Shared>) -> anyhow::Result<Self> {
        let listener = TcpListener::bind((bind_ip, port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let handle = std::thread::Builder::new()
            .name("fake-tapo-klap".to_owned())
            .spawn(move || serve(listener, &shared))?;
        Ok(Self {
            address,
            handle: Some(handle),
        })
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().expect("fake-tapo klap server panicked");
        }
    }
}

fn serve(listener: TcpListener, shared: &Arc<Shared>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !shared.stopped.load(Ordering::Acquire) {
        reap_finished(&mut workers);
        match listener.accept() {
            Ok((socket, _)) if workers.len() < CONNECTIONS_MAX => {
                let Some(id) = register_socket(shared, &socket) else {
                    continue;
                };
                let worker_shared = Arc::clone(shared);
                workers.push(std::thread::spawn(move || {
                    let _ = handle_connection(socket, &worker_shared);
                    worker_shared.state.lock().unwrap().sockets.remove(&id);
                    worker_shared.changed.notify_all();
                }));
            }
            Ok((socket, _)) => {
                let _ = socket.shutdown(Shutdown::Both);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                shared.wait(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    for worker in workers {
        worker.join().expect("fake-tapo klap worker panicked");
    }
}

fn handle_connection(mut socket: TcpStream, shared: &Shared) -> anyhow::Result<()> {
    loop {
        let Some(req) = read_http_request(&mut socket, true)? else {
            break;
        };
        let keep_alive = !req
            .header("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let scripted = {
            let mut state = shared.state.lock().unwrap();
            state.push_request(CapturedRequest {
                server: "klap",
                method: req.method.clone(),
                target: req.target.clone(),
                headers: req.headers.clone(),
                body: req.body.clone(),
                authenticated: false,
            })?;
            state.scripts.pop_front()
        };
        shared.changed.notify_all();
        if let Some(reply) = scripted {
            send_reply(&mut socket, reply, shared)?;
            break;
        }
        let wire = route_klap(&req, shared, keep_alive)?;
        socket.write_all(&wire)?;
        socket.flush()?;
        if !keep_alive {
            break;
        }
    }
    Ok(())
}

fn route_klap(req: &RawHttpRequest, shared: &Shared, keep_alive: bool) -> anyhow::Result<Vec<u8>> {
    let transport = shared.state.lock().unwrap().profile.control_transport;
    if transport == ControlTransport::KlapFalsePositiveText {
        return Ok(http_bytes(
            200,
            "text/html",
            b"<html><body>klap debug text</body></html>",
            None,
            keep_alive,
        ));
    }

    let (path, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
    match path {
        "/app/handshake1" => Ok(handle_handshake1(req, shared, transport, keep_alive)),
        "/app/handshake2" => Ok(handle_handshake2(req, shared, keep_alive)),
        "/app/request" => handle_app_request(req, query, shared, keep_alive),
        _ => Ok(http_bytes(
            404,
            "text/plain",
            b"Not Found",
            None,
            keep_alive,
        )),
    }
}

fn handle_handshake1(
    req: &RawHttpRequest,
    shared: &Shared,
    transport: ControlTransport,
    keep_alive: bool,
) -> Vec<u8> {
    if req.body.len() != 16 {
        return http_bytes(400, "text/plain", b"invalid local_seed", None, keep_alive);
    }
    let version = match transport {
        ControlTransport::KlapV1 => 1,
        ControlTransport::KlapV2
        | ControlTransport::KlapV1RejectToV2
        | ControlTransport::LegacyHttps => 2,
        ControlTransport::KlapFalsePositiveText => {
            return http_bytes(400, "text/plain", b"", None, keep_alive);
        }
    };
    let mut state = shared.state.lock().unwrap();
    state.session_counter = state.session_counter.saturating_add(1);
    let sid = format!("KLAPSID{:08}", state.session_counter);
    let remote_seed = format!("REMOTE_SEED_{:04}", state.session_counter).into_bytes();
    let auth_hash = if version == 1 {
        klap_v1_auth_hash(&shared.klap_username, &shared.klap_password)
    } else {
        klap_v2_auth_hash(&shared.klap_username, &shared.klap_password)
    };
    let server_hash = if version == 1 {
        klap_v1_handshake1_hash(&req.body, &auth_hash)
    } else {
        klap_v2_handshake1_hash(&req.body, &remote_seed, &auth_hash)
    };
    let mut payload = Vec::with_capacity(remote_seed.len() + server_hash.len());
    payload.extend_from_slice(&remote_seed);
    payload.extend_from_slice(&server_hash);
    state.klap_sessions.insert(
        sid.clone(),
        KlapSession {
            local_seed: req.body.clone(),
            remote_seed,
            auth_hash,
            version,
            verified: false,
            cipher: None,
            last_seq: None,
        },
    );
    let cookie = format!("TP_SESSIONID={sid};TIMEOUT=1440");
    http_bytes(
        200,
        "application/octet-stream",
        &payload,
        Some(&cookie),
        keep_alive,
    )
}

fn handle_handshake2(req: &RawHttpRequest, shared: &Shared, keep_alive: bool) -> Vec<u8> {
    let Some(sid) = extract_session_cookie(req) else {
        return http_bytes(403, "text/plain", b"missing TP_SESSIONID", None, keep_alive);
    };
    let mut state = shared.state.lock().unwrap();
    let Some(session) = state.klap_sessions.get_mut(&sid) else {
        return http_bytes(403, "text/plain", b"unknown TP_SESSIONID", None, keep_alive);
    };
    let expected = if session.version == 1 {
        klap_v1_handshake2_hash(&session.remote_seed, &session.auth_hash)
    } else {
        klap_v2_handshake2_hash(
            &session.remote_seed,
            &session.local_seed,
            &session.auth_hash,
        )
    };
    if !ct_eq_bytes(&req.body, &expected) {
        return http_bytes(403, "text/plain", b"handshake2 mismatch", None, keep_alive);
    }
    session.verified = true;
    session.cipher = Some(KlapCipher::derive(
        &session.local_seed,
        &session.remote_seed,
        &session.auth_hash,
    ));
    http_bytes(200, "application/octet-stream", b"", None, keep_alive)
}

fn handle_app_request(
    req: &RawHttpRequest,
    query: &str,
    shared: &Shared,
    keep_alive: bool,
) -> anyhow::Result<Vec<u8>> {
    let Some(sid) = extract_session_cookie(req) else {
        return Ok(http_bytes(
            403,
            "text/plain",
            b"missing TP_SESSIONID",
            None,
            keep_alive,
        ));
    };
    let Some(seq) = parse_seq_query(query) else {
        return Ok(http_bytes(
            400,
            "text/plain",
            b"missing seq",
            None,
            keep_alive,
        ));
    };

    let mut state = shared.state.lock().unwrap();
    let plaintext = match decrypt_klap_request(&mut state, &sid, seq, &req.body) {
        Ok(plain) => plain,
        Err((status, msg)) => return Ok(http_bytes(status, "text/plain", msg, None, keep_alive)),
    };

    let Ok(json_req) = serde_json::from_slice::<serde_json::Value>(&plaintext) else {
        return Ok(http_bytes(
            400,
            "text/plain",
            b"invalid json",
            None,
            keep_alive,
        ));
    };
    let resp_bytes = match dispatch_json(&json_req, &mut state, None)? {
        DispatchOutcome::Json(v) => serde_json::to_vec(&v)?,
        DispatchOutcome::RawText(raw) => raw.into_bytes(),
    };
    let session = state.klap_sessions.get(&sid).expect("session exists");
    let cipher = session.cipher.as_ref().expect("cipher exists");
    let encrypted = cipher.encrypt(seq, &resp_bytes)?;
    Ok(http_bytes(
        200,
        "application/octet-stream",
        &encrypted,
        None,
        keep_alive,
    ))
}

fn parse_seq_query(query: &str) -> Option<i32> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "seq")
        .and_then(|(_, v)| v.parse::<i32>().ok())
}

fn decrypt_klap_request(
    state: &mut crate::state::State,
    sid: &str,
    seq: i32,
    body: &[u8],
) -> Result<Vec<u8>, (u16, &'static [u8])> {
    let Some(session) = state.klap_sessions.get_mut(sid) else {
        return Err((403, b"unknown session"));
    };
    if !session.verified {
        return Err((403, b"unverified session"));
    }
    let Some(cipher) = session.cipher.as_ref() else {
        return Err((500, b"missing cipher"));
    };
    let expected_seq = session
        .last_seq
        .map_or_else(|| cipher.initial_seq.wrapping_add(1), |s| s.wrapping_add(1));
    if seq != expected_seq {
        return Err((403, b"replay or out-of-order seq"));
    }
    let Ok(plain) = cipher.decrypt(seq, body) else {
        return Err((400, b"decrypt failed"));
    };
    session.last_seq = Some(seq);
    Ok(plain)
}

fn extract_session_cookie(req: &RawHttpRequest) -> Option<String> {
    let cookie = req.header("cookie")?;
    for part in cookie.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == "TP_SESSIONID"
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

fn http_bytes(
    status: u16,
    content_type: &str,
    body: &[u8],
    set_cookie: Option<&str>,
    keep_alive: bool,
) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Test",
    };
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let cookie_hdr = set_cookie
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .unwrap_or_default();
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{cookie_hdr}Connection: {conn}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}
