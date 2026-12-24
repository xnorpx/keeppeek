use std::io::Write;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use serde_json::{Value, json};

use crate::crypto::{
    aes128_cbc_decrypt, aes128_cbc_encrypt, ct_eq_str, decode_base64, encode_base64,
    legacy_device_confirm, legacy_digest_passwd, legacy_password_hash, legacy_session_keys,
    legacy_tapo_tag, md5_hex_upper, sha256_hex_upper,
};
use crate::endpoints::{DispatchOutcome, dispatch_json, err_json, ok_json};
use crate::http::{RawHttpRequest, json_http_response, read_http_request, send_reply};
use crate::profile::LegacyLoginMode;
use crate::state::{CONNECTIONS_MAX, CapturedRequest, LegacySession, Shared, TlsCertInfo};

const START_SEQ: u64 = 100;

pub struct LegacyTlsServer {
    pub address: SocketAddr,
    pub cert_info: TlsCertInfo,
    handle: Option<JoinHandle<()>>,
}

impl LegacyTlsServer {
    pub fn start(bind_ip: Ipv4Addr, port: u16, shared: Arc<Shared>) -> anyhow::Result<Self> {
        let mut sans = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
        if !bind_ip.is_unspecified() && !bind_ip.is_loopback() {
            sans.push(bind_ip.to_string());
        }
        let certified = rcgen::generate_simple_self_signed(sans)?;
        let cert_der = certified.cert.der().to_vec();
        let cert_pem = certified.cert.pem();
        let sha256_hex = sha256_hex_upper(&cert_der);
        let key_der = PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
        let tls_config = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key_der.into())?,
        );
        let listener = TcpListener::bind((bind_ip, port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let handle = std::thread::Builder::new()
            .name("fake-tapo-legacy".to_owned())
            .spawn(move || serve(listener, &tls_config, &shared))?;
        Ok(Self {
            address,
            cert_info: TlsCertInfo {
                cert_der,
                cert_pem,
                sha256_hex,
            },
            handle: Some(handle),
        })
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().expect("fake-tapo legacy server panicked");
        }
    }
}

fn serve(listener: TcpListener, tls_config: &Arc<ServerConfig>, shared: &Arc<Shared>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !shared.stopped.load(Ordering::Acquire) {
        reap_finished(&mut workers);
        match listener.accept() {
            Ok((socket, _)) if workers.len() < CONNECTIONS_MAX => {
                let Some(id) = register_socket(shared, &socket) else {
                    continue;
                };
                let cfg = Arc::clone(tls_config);
                let worker_shared = Arc::clone(shared);
                workers.push(std::thread::spawn(move || {
                    let _ = handle_connection(socket, &cfg, &worker_shared);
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
        worker.join().expect("fake-tapo legacy worker panicked");
    }
}

pub fn reap_finished(workers: &mut Vec<JoinHandle<()>>) {
    for idx in (0..workers.len()).rev() {
        if workers[idx].is_finished() {
            workers
                .remove(idx)
                .join()
                .expect("fake-tapo worker panicked");
        }
    }
}

pub fn register_socket(shared: &Shared, socket: &TcpStream) -> Option<u64> {
    socket.set_nonblocking(false).ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    socket.set_nodelay(true).ok()?;
    let cloned = socket.try_clone().ok()?;
    let mut state = shared.state.lock().unwrap();
    let id = state.next_socket;
    state.next_socket = state.next_socket.saturating_add(1);
    state.sockets.insert(id, cloned);
    Some(id)
}

fn handle_connection(
    socket: TcpStream,
    tls_config: &Arc<ServerConfig>,
    shared: &Shared,
) -> anyhow::Result<()> {
    let conn = ServerConnection::new(Arc::clone(tls_config))?;
    let mut tls = StreamOwned::new(conn, socket);
    loop {
        let Some(req) = read_http_request(&mut tls, true)? else {
            break;
        };
        let keep_alive = !req.header_eq_ignore_case("connection", "close");
        let poisoned = {
            let mut state = shared.state.lock().unwrap();
            let poison = state.poison_next_legacy;
            state.poison_next_legacy = false;
            poison
        };
        if poisoned {
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 999\r\n\r\n{corrupt");
            let _ = tls.flush();
            break;
        }
        let close_after = process_request(&mut tls, req, shared, keep_alive)?;
        if close_after || !keep_alive {
            break;
        }
    }
    tls.conn.send_close_notify();
    let _ = tls.conn.complete_io(&mut tls.sock);
    Ok(())
}

impl RawHttpRequest {
    fn header_eq_ignore_case(&self, name: &str, expected: &str) -> bool {
        self.headers
            .get(&name.to_ascii_lowercase())
            .is_some_and(|v| v.eq_ignore_ascii_case(expected))
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

fn process_request(
    tls: &mut StreamOwned<ServerConnection, TcpStream>,
    req: RawHttpRequest,
    shared: &Shared,
    keep_alive: bool,
) -> anyhow::Result<bool> {
    let scripted = {
        let mut state = shared.state.lock().unwrap();
        state.push_request(CapturedRequest {
            server: "legacy",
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
        send_reply(tls, reply, shared)?;
        return Ok(true);
    }

    let (status, body) = route_legacy(&req, shared)?;
    let wire = json_http_response(status, &body, keep_alive);
    tls.write_all(&wire)?;
    tls.flush()?;
    Ok(false)
}

fn route_legacy(req: &RawHttpRequest, shared: &Shared) -> anyhow::Result<(u16, Vec<u8>)> {
    let json_req: Value = match serde_json::from_slice(&req.body) {
        Ok(val) => val,
        Err(_) => return Ok((400, serde_json::to_vec(&err_json(-40101, "invalid json"))?)),
    };
    let lockout = shared.state.lock().unwrap().lockout_retry_after;
    if let Some(retry_after) = lockout {
        let body = json!({
            "error_code": -40404,
            "result": { "data": { "code": -40404, "sec_left": retry_after, "retry_after": retry_after } }
        });
        return Ok((200, serde_json::to_vec(&body)?));
    }

    if req.target == "/" {
        let resp = handle_login(&json_req, shared);
        return Ok((200, serde_json::to_vec(&resp)?));
    }
    if let Some(stok) = req
        .target
        .strip_prefix("/stok=")
        .and_then(|rest| rest.strip_suffix("/ds"))
    {
        return handle_ds(req, &json_req, stok, shared);
    }
    Ok((404, serde_json::to_vec(&err_json(-40106, "not found"))?))
}

fn handle_login(json_req: &Value, shared: &Shared) -> Value {
    let method = json_req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if method != "login" {
        return err_json(-40401, "login required");
    }
    let params = json_req.get("params").unwrap_or(&Value::Null);
    let user = params
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !ct_eq_str(user, &shared.username) {
        return err_json(-40401, "invalid username");
    }

    let mode = shared.state.lock().unwrap().profile.legacy_login;
    match mode {
        LegacyLoginMode::OldHashed => handle_old_login(params, shared),
        LegacyLoginMode::SecureEncryptType3 { hash } => handle_secure_login(params, shared, hash),
    }
}

fn handle_old_login(params: &Value, shared: &Shared) -> Value {
    if params.get("encrypt_type").and_then(Value::as_str) == Some("3") {
        return err_json(-40401, "encrypt_type 3 not supported in old mode");
    }
    let supplied = params
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let expected = if params.get("hashed").and_then(Value::as_bool) == Some(true) {
        md5_hex_upper(shared.password.as_bytes())
    } else {
        shared.password.clone()
    };
    if !ct_eq_str(supplied, &expected) {
        return err_json(-40401, "invalid password");
    }
    let mut state = shared.state.lock().unwrap();
    state.session_counter = state.session_counter.saturating_add(1);
    let stok = format!("tapo-stok-{:06}", state.session_counter);
    state.legacy_session = Some(LegacySession {
        stok: stok.clone(),
        cnonce: String::new(),
        hashed_password: expected,
        lsk: [0_u8; 16],
        ivb: [0_u8; 16],
        next_seq: START_SEQ,
        secure: false,
    });
    ok_json(json!({ "stok": stok }))
}

fn handle_secure_login(
    params: &Value,
    shared: &Shared,
    hash_alg: crate::crypto::LegacyHashAlg,
) -> Value {
    if params.get("encrypt_type").and_then(Value::as_str) != Some("3") {
        return err_json(-40401, "encrypt_type 3 required");
    }
    let hashed_pw = legacy_password_hash(hash_alg, &shared.password);
    let cnonce = params
        .get("cnonce")
        .and_then(Value::as_str)
        .unwrap_or("0123456789ABCDEF");
    if let Some(digest_passwd) = params.get("digest_passwd").and_then(Value::as_str) {
        return finish_secure_login(shared, cnonce, digest_passwd, &hashed_pw);
    }

    let mut state = shared.state.lock().unwrap();
    state.session_counter = state.session_counter.saturating_add(1);
    let nonce = format!("SERVERNONCE{:05}", state.session_counter);
    let device_confirm = legacy_device_confirm(cnonce, &hashed_pw, &nonce);
    state
        .pending_nonces
        .insert(cnonce.to_owned(), nonce.clone());
    json!({
        "error_code": -40413,
        "result": {
            "data": {
                "code": -40401,
                "encrypt_type": ["3"],
                "key": "unused-rsa-placeholder",
                "nonce": nonce,
                "device_confirm": device_confirm,
                "max_time": 10,
                "time": 10
            }
        }
    })
}

fn finish_secure_login(
    shared: &Shared,
    cnonce: &str,
    digest_passwd: &str,
    hashed_pw: &str,
) -> Value {
    let mut state = shared.state.lock().unwrap();
    let Some(nonce) = state.pending_nonces.remove(cnonce) else {
        return err_json(-40401, "missing login nonce");
    };
    let expected = legacy_digest_passwd(hashed_pw, cnonce, &nonce);
    if !ct_eq_str(digest_passwd, &expected) {
        return err_json(-40401, "invalid digest_passwd");
    }
    state.session_counter = state.session_counter.saturating_add(1);
    let stok = format!("tapo-stok-{:06}", state.session_counter);
    let (lsk, ivb) = legacy_session_keys(cnonce, &nonce, hashed_pw);
    state.legacy_session = Some(LegacySession {
        stok: stok.clone(),
        cnonce: cnonce.to_owned(),
        hashed_password: hashed_pw.to_owned(),
        lsk,
        ivb,
        next_seq: START_SEQ,
        secure: true,
    });
    ok_json(json!({
        "stok": stok,
        "start_seq": START_SEQ
    }))
}

struct DsContext {
    secure: bool,
    lsk: [u8; 16],
    ivb: [u8; 16],
    cnonce: String,
    hashed_pw: String,
    expected_seq: u64,
}

fn handle_ds(
    req: &RawHttpRequest,
    json_req: &Value,
    stok: &str,
    shared: &Shared,
) -> anyhow::Result<(u16, Vec<u8>)> {
    let ctx = {
        let mut state = shared.state.lock().unwrap();
        if state.legacy_in_flight {
            return Ok((
                401,
                serde_json::to_vec(&err_json(-40401, "concurrent request rejected"))?,
            ));
        }
        let Some(sess) = state.legacy_session.as_ref() else {
            return Ok((200, serde_json::to_vec(&err_json(-40401, "expired stok"))?));
        };
        if !ct_eq_str(stok, &sess.stok) {
            return Ok((200, serde_json::to_vec(&err_json(-40401, "invalid stok"))?));
        }
        let ctx = DsContext {
            secure: sess.secure,
            lsk: sess.lsk,
            ivb: sess.ivb,
            cnonce: sess.cnonce.clone(),
            hashed_pw: sess.hashed_password.clone(),
            expected_seq: sess.next_seq,
        };
        state.legacy_in_flight = true;
        ctx
    };

    let result = execute_ds(req, json_req, shared, &ctx);
    shared.state.lock().unwrap().legacy_in_flight = false;
    result
}

fn execute_ds(
    req: &RawHttpRequest,
    json_req: &Value,
    shared: &Shared,
    ctx: &DsContext,
) -> anyhow::Result<(u16, Vec<u8>)> {
    if !ctx.secure {
        let mut state = shared.state.lock().unwrap();
        return match dispatch_json(json_req, &mut state, None)? {
            DispatchOutcome::Json(v) => Ok((200, serde_json::to_vec(&v)?)),
            DispatchOutcome::RawText(raw) => Ok((200, raw.into_bytes())),
        };
    }

    if json_req.get("method").and_then(Value::as_str) != Some("securePassthrough") {
        return Ok((
            400,
            serde_json::to_vec(&err_json(-40101, "securePassthrough required"))?,
        ));
    }
    let Some(seq) = req.header("seq").and_then(|s| s.parse::<u64>().ok()) else {
        return Ok((
            401,
            serde_json::to_vec(&err_json(-40401, "missing seq header"))?,
        ));
    };
    if seq != ctx.expected_seq {
        return Ok((
            401,
            serde_json::to_vec(&err_json(-40401, "out-of-order seq"))?,
        ));
    }
    let encrypted_b64 = json_req
        .get("params")
        .and_then(|p| p.get("request"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let wire_json = std::str::from_utf8(&req.body)?;
    let expected_tag = legacy_tapo_tag(&ctx.hashed_pw, &ctx.cnonce, wire_json, seq);
    let supplied_tag = req.header("tapo_tag").unwrap_or_default();
    if !ct_eq_str(supplied_tag, &expected_tag) {
        return Ok((
            401,
            serde_json::to_vec(&err_json(-40401, "Tapo_tag mismatch"))?,
        ));
    }

    let ciphertext = decode_base64(encrypted_b64)?;
    let plaintext = aes128_cbc_decrypt(&ctx.lsk, &ctx.ivb, &ciphertext)?;
    let inner_req: Value = serde_json::from_slice(&plaintext)?;

    let mut state = shared.state.lock().unwrap();
    if let Some(sess) = state.legacy_session.as_mut() {
        sess.next_seq = sess.next_seq.saturating_add(1);
    }
    let plain_resp = match dispatch_json(&inner_req, &mut state, None)? {
        DispatchOutcome::Json(v) => serde_json::to_vec(&v)?,
        DispatchOutcome::RawText(raw) => raw.into_bytes(),
    };
    let enc_resp = encode_base64(&aes128_cbc_encrypt(&ctx.lsk, &ctx.ivb, &plain_resp)?);
    let envelope = ok_json(json!({ "response": enc_resp }));
    Ok((200, serde_json::to_vec(&envelope)?))
}
