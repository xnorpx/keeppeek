use std::io::{BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use digest_auth::{Algorithm, AlgorithmType, AuthContext, AuthorizationHeader, HttpMethod, Qop};
use serde_json::{Value, json};

use crate::crypto::{
    MediaDigestAlg, aes128_cbc_decrypt, aes128_cbc_encrypt, ct_eq_str, md5_hex_upper,
    media_aes_key_iv, sha256_hex_upper,
};
use crate::http::{RawHttpRequest, read_http_request, send_reply};
use crate::legacy::{reap_finished, register_socket};
use crate::profile::MultipartBoundaryMode;
use crate::state::{
    CONNECTIONS_MAX, CapturedRequest, NONCE_HISTORY_MAX, NONCES_MAX, Shared, State, TALK_BYTES_MAX,
    TalkUpload,
};
use crate::ts::{AudioCodecFixture, VideoCodecFixture, generate_mpeg_ts};

const REALM: &str = "TP-Link IP-Camera";
const PART_BYTES_MAX: usize = 1024 * 1024;
const ADVERTISED_BOUNDARY: &str = "--client-stream-boundary--";
const LEGACY_BOUNDARY: &str = "--data-boundary--";

pub struct MediaServer {
    pub address: SocketAddr,
    handle: Option<JoinHandle<()>>,
}

impl MediaServer {
    pub fn start(bind_ip: Ipv4Addr, port: u16, shared: Arc<Shared>) -> anyhow::Result<Self> {
        let listener = TcpListener::bind((bind_ip, port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let handle = std::thread::Builder::new()
            .name("fake-tapo-media".to_owned())
            .spawn(move || serve(listener, &shared))?;
        Ok(Self {
            address,
            handle: Some(handle),
        })
    }

    pub fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().expect("fake-tapo media server panicked");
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
                    let _ = handle_connection(id, socket, &worker_shared);
                    release_connection_slots(id, &worker_shared);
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
        worker.join().expect("fake-tapo media worker panicked");
    }
}

fn release_connection_slots(conn_id: u64, shared: &Shared) {
    let mut state = shared.state.lock().unwrap();
    if state.media_slots.talk_owner_conn == Some(conn_id) {
        state.media_slots.talk_active = false;
        state.media_slots.talk_owner_conn = None;
    }
    if state.media_slots.preview_owner_conn == Some(conn_id) {
        state.media_slots.preview_active = false;
        state.media_slots.preview_owner_conn = None;
    }
}

fn handle_connection(conn_id: u64, socket: TcpStream, shared: &Shared) -> anyhow::Result<()> {
    let mut reader = BufReader::new(socket);
    let keep_alive_401 = shared
        .state
        .lock()
        .unwrap()
        .profile
        .auth_401_keep_alive_cookie_body;
    for _ in 0..4 {
        let Some(req) = read_http_request(&mut reader, false)? else {
            return Ok(());
        };
        let auth_outcome = authenticate_digest(&req, shared);
        let authenticated = matches!(auth_outcome, DigestOutcome::Authenticated);
        if authenticated && keep_alive_401 {
            let cookie = req.header("cookie").unwrap_or_default();
            anyhow::ensure!(
                cookie.contains("TP_HTTP_COOKIE=testcookie123"),
                "expected Cookie header on keep-alive retry, got {cookie:?}"
            );
        }
        let scripted = {
            let mut state = shared.state.lock().unwrap();
            state.push_request(CapturedRequest {
                server: "media",
                method: req.method.clone(),
                target: req.target.clone(),
                headers: req.headers.clone(),
                body: Vec::new(),
                authenticated,
            })?;
            state.scripts.pop_front()
        };
        shared.changed.notify_all();
        if let Some(reply) = scripted {
            return send_reply(reader.get_mut(), reply, shared);
        }

        match auth_outcome {
            DigestOutcome::Unauthorized { stale } => {
                let challenge = build_digest_challenge(shared, stale);
                reader.get_mut().write_all(&challenge)?;
                reader.get_mut().flush()?;
                if !keep_alive_401 {
                    return Ok(());
                }
                continue;
            }
            DigestOutcome::Authenticated => {}
        }

        let (path, query) = req.target.split_once('?').unwrap_or((&req.target, ""));
        if req.method != "POST" || path != "/stream" {
            let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            reader.get_mut().write_all(resp)?;
            return Ok(());
        }
        return serve_stream_session(conn_id, &mut reader, &req, query, shared);
    }
    Ok(())
}

enum DigestOutcome {
    Authenticated,
    Unauthorized { stale: bool },
}

fn authenticate_digest(req: &RawHttpRequest, shared: &Shared) -> DigestOutcome {
    let Some(header) = req.header("authorization") else {
        return DigestOutcome::Unauthorized { stale: false };
    };
    let Ok(mut auth) = AuthorizationHeader::parse(header) else {
        return DigestOutcome::Unauthorized { stale: false };
    };
    let media_digest = shared.state.lock().unwrap().profile.media_digest;
    let (expected_alg, digest_pw) = match media_digest {
        MediaDigestAlg::Md5 => (
            Algorithm::new(AlgorithmType::MD5, false),
            md5_hex_upper(shared.media_password.as_bytes()),
        ),
        MediaDigestAlg::Sha256 => (
            Algorithm::new(AlgorithmType::MD5, false),
            sha256_hex_upper(shared.media_password.as_bytes()),
        ),
    };
    if auth.realm != REALM
        || !ct_eq_str(&auth.username, &shared.media_username)
        || auth.uri != req.target
        || auth.qop != Some(Qop::AUTH)
        || auth.cnonce.is_none()
        || auth.algorithm != expected_alg
    {
        return DigestOutcome::Unauthorized { stale: false };
    }
    let supplied = auth.response.clone();
    let context = AuthContext::new_with_method(
        shared.media_username.as_str(),
        digest_pw.as_str(),
        req.target.as_str(),
        None::<&[u8]>,
        HttpMethod::POST,
    );
    auth.digest(&context);
    if !ct_eq_str(&supplied, &auth.response) {
        return DigestOutcome::Unauthorized { stale: false };
    }
    validate_media_nonce(auth, shared)
}

fn validate_media_nonce(auth: AuthorizationHeader, shared: &Shared) -> DigestOutcome {
    let mut state = shared.state.lock().unwrap();
    if state.stale_media_nonces_remaining > 0 {
        state.stale_media_nonces_remaining -= 1;
        rotate_media_nonce(&mut state);
        return DigestOutcome::Unauthorized { stale: true };
    }
    let current = format_media_nonce(state.media_nonce_counter);
    if auth.nonce != current {
        if state
            .previous_media_nonces
            .iter()
            .any(|old| old == &auth.nonce)
        {
            return DigestOutcome::Unauthorized { stale: true };
        }
        return DigestOutcome::Unauthorized { stale: false };
    }
    let Some(cnonce) = auth.cnonce else {
        return DigestOutcome::Unauthorized { stale: false };
    };
    let key = (auth.nonce, cnonce);
    if state.digest_counts.len() >= NONCES_MAX && !state.digest_counts.contains_key(&key) {
        if state.continuous {
            state.digest_counts.pop_first();
        } else {
            return DigestOutcome::Unauthorized { stale: false };
        }
    }
    let count = state.digest_counts.entry(key).or_default();
    if auth.nc <= *count {
        return DigestOutcome::Unauthorized { stale: false };
    }
    *count = auth.nc;
    DigestOutcome::Authenticated
}

fn rotate_media_nonce(state: &mut State) {
    let old = format_media_nonce(state.media_nonce_counter);
    if state.previous_media_nonces.len() >= NONCE_HISTORY_MAX {
        state.previous_media_nonces.pop_front();
    }
    state.previous_media_nonces.push_back(old);
    state.media_nonce_counter = state.media_nonce_counter.saturating_add(1);
}

fn format_media_nonce(counter: u64) -> String {
    format!("tapo-media-nonce-{counter:012x}")
}

fn build_digest_challenge(shared: &Shared, stale: bool) -> Vec<u8> {
    let state = shared.state.lock().unwrap();
    let nonce = format_media_nonce(state.media_nonce_counter);
    let enc_attr = match state.profile.media_digest {
        MediaDigestAlg::Md5 => "",
        MediaDigestAlg::Sha256 => ", encrypt_type=\"3\"",
    };
    let opaque_attr = state
        .profile
        .media_opaque
        .as_ref()
        .map(|o| format!(", opaque=\"{o}\""))
        .unwrap_or_default();
    let stale_attr = if stale { ", stale=true" } else { "" };
    if state.profile.auth_401_keep_alive_cookie_body {
        return format!(
            "HTTP/1.1 401 Unauthorized\r\nServer: Streamd\r\nX-Preconn: 1\r\nX-Hb: 5\r\nWWW-Authenticate: Digest realm=\"{REALM}\", nonce=\"{nonce}\", algorithm=\"MD5\"{enc_attr}, qop=\"auth\"{opaque_attr}{stale_attr}\r\nSet-Cookie: TP_HTTP_COOKIE=testcookie123; path=/\r\nContent-Length: 14\r\nConnection: keep-alive\r\n\r\nUnauthorized!\n"
        )
        .into_bytes();
    }
    format!(
        "HTTP/1.1 401 Unauthorized\r\nServer: Streamd\r\nX-Preconn: 1\r\nX-Hb: 5\r\nWWW-Authenticate: Digest realm=\"{REALM}\", nonce=\"{nonce}\", algorithm=\"MD5\"{enc_attr}, qop=\"auth\"{opaque_attr}{stale_attr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes()
}

struct StreamSessionCtx {
    conn_id: u64,
    kex_nonce: String,
    aes_key: [u8; 16],
    aes_iv: [u8; 16],
    part_boundary: &'static str,
    child_id: Option<String>,
    hub_talk_route_ok: bool,
    talk_state: Option<ActiveTalk>,
}

struct ActiveTalk {
    session_id: String,
    mode: String,
    frames: Vec<Vec<u8>>,
    total_bytes: usize,
}

fn serve_stream_session(
    conn_id: u64,
    reader: &mut BufReader<TcpStream>,
    req: &RawHttpRequest,
    query: &str,
    shared: &Shared,
) -> anyhow::Result<()> {
    let mut ctx = begin_stream_session(conn_id, reader.get_mut(), query, shared)?;
    let initial_len = req
        .header("content-length")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if initial_len > 0 {
        anyhow::ensure!(
            initial_len <= PART_BYTES_MAX,
            "initial stream body too large"
        );
        let mut init_body = vec![0_u8; initial_len];
        reader.read_exact(&mut init_body)?;
        if let Ok(json_req) = serde_json::from_slice::<Value>(&init_body) {
            handle_stream_json(reader.get_mut(), &json_req, &mut ctx, shared)?;
        }
    }

    let clean_eof = match read_stream_parts(reader, &mut ctx, shared) {
        Ok(clean) => clean,
        Err(err) => {
            finalize_talk(&mut ctx, shared, false);
            return Err(err);
        }
    };
    finalize_talk(&mut ctx, shared, clean_eof);
    Ok(())
}

fn begin_stream_session(
    conn_id: u64,
    socket: &mut TcpStream,
    query: &str,
    shared: &Shared,
) -> anyhow::Result<StreamSessionCtx> {
    let (kex_nonce, boundary_mode, media_digest, omit_kex_enc) = {
        let mut state = shared.state.lock().unwrap();
        state.session_counter = state.session_counter.saturating_add(1);
        (
            format!("kex-{:08}", state.session_counter),
            state.profile.boundary_mode,
            state.profile.media_digest,
            state.profile.kex_omit_encrypt_type,
        )
    };
    let (header_ct, part_boundary) = match boundary_mode {
        MultipartBoundaryMode::Advertised => (
            format!("multipart/mixed; boundary={ADVERTISED_BOUNDARY}"),
            ADVERTISED_BOUNDARY,
        ),
        MultipartBoundaryMode::LegacyUnadvertised => {
            ("multipart/mixed".to_owned(), LEGACY_BOUNDARY)
        }
    };
    let (enc_type, digest_pw) = match media_digest {
        MediaDigestAlg::Md5 => ("0", md5_hex_upper(shared.media_password.as_bytes())),
        MediaDigestAlg::Sha256 => ("3", sha256_hex_upper(shared.media_password.as_bytes())),
    };
    let kex_header = if omit_kex_enc {
        format!(
            "nonce=\"{kex_nonce}\", username=\"{}\"",
            shared.media_username
        )
    } else {
        format!(
            "nonce=\"{kex_nonce}\", username=\"{}\", encrypt_type=\"{enc_type}\"",
            shared.media_username
        )
    };
    let resp_head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {header_ct}\r\nKey-Exchange: {kex_header}\r\nConnection: close\r\n\r\n"
    );
    socket.write_all(resp_head.as_bytes())?;
    socket.flush()?;

    let mut child_id = None;
    let mut query_type = None;
    let mut query_mode = None;
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k == "deviceId" {
            child_id = Some(v.into_owned());
        } else if k == "type" {
            query_type = Some(v.into_owned());
        } else if k == "mode" {
            query_mode = Some(v.into_owned());
        }
    }
    let hub_talk_route_ok = child_id.is_none()
        || (query_type.as_deref() == Some("talk") && query_mode.as_deref() == Some("aec"));
    let (aes_key, aes_iv) = media_aes_key_iv(&shared.media_username, &digest_pw, &kex_nonce);
    Ok(StreamSessionCtx {
        conn_id,
        kex_nonce,
        aes_key,
        aes_iv,
        part_boundary,
        child_id,
        hub_talk_route_ok,
        talk_state: None,
    })
}

fn read_stream_parts(
    reader: &mut BufReader<TcpStream>,
    ctx: &mut StreamSessionCtx,
    shared: &Shared,
) -> anyhow::Result<bool> {
    while !shared.stopped.load(Ordering::Acquire) {
        let Some(part) = read_next_client_part(reader)? else {
            return Ok(true);
        };
        if part.content_type.starts_with("audio/mp2t") {
            record_talk_frame(part, ctx)?;
            continue;
        }
        let body = if part.encrypted {
            aes128_cbc_decrypt(&ctx.aes_key, &ctx.aes_iv, &part.body)?
        } else {
            part.body
        };
        let Ok(json_req) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if handle_stream_json(reader.get_mut(), &json_req, ctx, shared)? {
            return Ok(true);
        }
    }
    Ok(false)
}

struct ClientPart {
    content_type: String,
    encrypted: bool,
    session_id: Option<String>,
    body: Vec<u8>,
}

fn read_next_client_part(reader: &mut BufReader<TcpStream>) -> anyhow::Result<Option<ClientPart>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut first_line = Vec::new();
    loop {
        if !read_line_into(reader, &mut first_line, deadline)? {
            return Ok(None);
        }
        if first_line != b"\r\n" {
            break;
        }
        first_line.clear();
    }
    if first_line.starts_with(b"{") {
        let trimmed = String::from_utf8_lossy(&first_line).trim().to_owned();
        return Ok(Some(ClientPart {
            content_type: "application/json".to_owned(),
            encrypted: false,
            session_id: None,
            body: trimmed.into_bytes(),
        }));
    }
    let trimmed_line = first_line.trim_ascii_end();
    if matches!(
        trimmed_line,
        b"--client-stream-boundary----"
            | b"----client-stream-boundary----"
            | b"--data-boundary----"
    ) {
        return Ok(None);
    }

    let mut content_type = "application/octet-stream".to_owned();
    let mut content_length = 0_usize;
    let mut encrypted = false;
    let mut session_id = None;
    let mut hdr_line = Vec::new();
    loop {
        hdr_line.clear();
        if !read_line_into(reader, &mut hdr_line, deadline)? || hdr_line == b"\r\n" {
            break;
        }
        let text = std::str::from_utf8(&hdr_line)?.trim();
        if let Some((k, v)) = text.split_once(':') {
            let val = v.trim();
            if k.eq_ignore_ascii_case("content-type") {
                content_type = val.to_ascii_lowercase();
            } else if k.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>()?;
            } else if k.eq_ignore_ascii_case("x-if-encrypt") {
                encrypted = val == "1";
            } else if k.eq_ignore_ascii_case("x-session-id") {
                session_id = Some(val.to_owned());
            }
        }
    }
    anyhow::ensure!(content_length <= PART_BYTES_MAX, "client part too large");
    let mut body = vec![0_u8; content_length];
    reader.read_exact(&mut body)?;
    Ok(Some(ClientPart {
        content_type,
        encrypted,
        session_id,
        body,
    }))
}

fn read_line_into(
    reader: &mut BufReader<TcpStream>,
    buf: &mut Vec<u8>,
    deadline: Instant,
) -> anyhow::Result<bool> {
    let mut byte = [0_u8; 1];
    while buf.len() < 8192 {
        anyhow::ensure!(Instant::now() < deadline, "multipart line deadline expired");
        match reader.read(&mut byte) {
            Ok(0) => return Ok(!buf.is_empty()),
            Ok(_) => {
                buf.push(byte[0]);
                if byte[0] == b'\n' {
                    return Ok(true);
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Ok(false);
            }
            Err(err) => return Err(err.into()),
        }
    }
    anyhow::bail!("multipart header line exceeded 8 KiB")
}

fn record_talk_frame(part: ClientPart, ctx: &mut StreamSessionCtx) -> anyhow::Result<()> {
    let Some(talk) = ctx.talk_state.as_mut() else {
        anyhow::bail!("received audio/mp2t without active talk session");
    };
    if let Some(sid) = part.session_id.as_deref() {
        anyhow::ensure!(
            sid == talk.session_id,
            "X-Session-Id mismatch on audio/mp2t"
        );
    }
    if ctx.child_id.is_some() && (!ctx.hub_talk_route_ok || !part.encrypted) {
        // Real Tapo H200 hubs accept the talk session with error_code=0 but silently
        // discard audio frames unless opened with type=talk&mode=aec and AES-encrypted (#2013).
        return Ok(());
    }
    let bytes = if part.encrypted {
        aes128_cbc_decrypt(&ctx.aes_key, &ctx.aes_iv, &part.body)?
    } else {
        part.body
    };
    talk.total_bytes = talk.total_bytes.saturating_add(bytes.len());
    anyhow::ensure!(
        talk.total_bytes <= TALK_BYTES_MAX,
        "talk upload exceeded limit"
    );
    talk.frames.push(bytes);
    Ok(())
}

fn handle_stream_json(
    socket: &mut TcpStream,
    json_req: &Value,
    ctx: &mut StreamSessionCtx,
    shared: &Shared,
) -> anyhow::Result<bool> {
    let seq = json_req.get("seq").and_then(Value::as_u64).unwrap_or(0);
    let params = json_req.get("params").unwrap_or(&Value::Null);
    if params.get("preview").is_some() {
        return handle_preview(socket, seq, params, ctx, shared).map(|()| false);
    }
    if let Some(talk) = params.get("talk") {
        return handle_talk_setup(socket, seq, talk, ctx, shared);
    }
    if let Some(vod) = params.get("playback").or_else(|| params.get("sdvod")) {
        return handle_sdvod(socket, seq, vod, ctx, shared).map(|()| false);
    }
    if let Some(window) = params.get("window_size").and_then(Value::as_u64) {
        shared
            .state
            .lock()
            .unwrap()
            .download_window_acks
            .push(window);
        return Ok(false);
    }
    Ok(json_req.get("type").and_then(Value::as_str) == Some("stop"))
}

fn handle_preview(
    socket: &mut TcpStream,
    seq: u64,
    params: &Value,
    ctx: &StreamSessionCtx,
    shared: &Shared,
) -> anyhow::Result<()> {
    let wants_audio = params
        .get("preview")
        .and_then(|p| p.get("audio"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let requested_channels: Vec<u32> = params
        .pointer("/preview/channels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_u64)
                .filter_map(|v| u32::try_from(v).ok())
                .collect()
        })
        .unwrap_or_default();

    let (session_id, encrypt, ts_bytes) = {
        let mut state = shared.state.lock().unwrap();
        state.preview_channels.extend(requested_channels);
        if wants_audio && state.media_slots.talk_active {
            let err = json!({"type":"response","seq":seq,"params":{"error_code":-52412,"msg":"audio slot busy"}});
            return write_json_part(socket, ctx.part_boundary, &err);
        }
        if wants_audio {
            state.media_slots.preview_active = true;
            state.media_slots.preview_owner_conn = Some(ctx.conn_id);
        }
        state.session_counter = state.session_counter.saturating_add(1);
        let sid = state.session_counter.to_string();
        let (video, audio, encrypt) = resolve_media_codecs(&state, ctx.child_id.as_deref());
        (sid, encrypt, generate_mpeg_ts(video, audio))
    };

    let ack = json!({"type":"response","seq":seq,"params":{"session_id":session_id,"error_code":0,"kex_nonce":ctx.kex_nonce}});
    write_json_part(socket, ctx.part_boundary, &ack)?;
    let (payload, enc_flag) = if encrypt {
        (
            aes128_cbc_encrypt(&ctx.aes_key, &ctx.aes_iv, &ts_bytes)?,
            "1",
        )
    } else {
        (ts_bytes, "0")
    };
    write_media_part(
        socket,
        ctx.part_boundary,
        "video/mp2t",
        &session_id,
        1,
        enc_flag,
        &payload,
    )
}

fn resolve_media_codecs(
    state: &State,
    child_id: Option<&str>,
) -> (VideoCodecFixture, AudioCodecFixture, bool) {
    if let Some(cid) = child_id
        && let Some(child) = state.profile.children.iter().find(|c| c.device_id == cid)
    {
        return (
            child.video_codec,
            child.audio_codec,
            state.profile.encrypt_video,
        );
    }
    (
        state.profile.video_codec,
        state.profile.audio_codec,
        state.profile.encrypt_video,
    )
}

fn handle_talk_setup(
    socket: &mut TcpStream,
    seq: u64,
    talk: &Value,
    ctx: &mut StreamSessionCtx,
    shared: &Shared,
) -> anyhow::Result<bool> {
    let mode = talk
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if mode != "aec" {
        let err = json!({"type":"response","seq":seq,"params":{"error_code":-40210,"msg":"talk mode must be aec"}});
        write_json_part(socket, ctx.part_boundary, &err)?;
        return Ok(false);
    }

    let session_id = {
        let mut state = shared.state.lock().unwrap();
        if state.media_slots.talk_active || state.media_slots.preview_active {
            let err = json!({"type":"response","seq":seq,"params":{"error_code":-52412,"msg":"audio slot occupied"}});
            write_json_part(socket, ctx.part_boundary, &err)?;
            return Ok(false);
        }
        state.media_slots.talk_active = true;
        state.media_slots.talk_owner_conn = Some(ctx.conn_id);
        state.session_counter = state.session_counter.saturating_add(1);
        state.session_counter.to_string()
    };

    ctx.talk_state = Some(ActiveTalk {
        session_id: session_id.clone(),
        mode,
        frames: Vec::new(),
        total_bytes: 0,
    });
    let ack =
        json!({"type":"response","seq":seq,"params":{"session_id":session_id,"error_code":0}});
    write_json_part(socket, ctx.part_boundary, &ack)?;
    Ok(false)
}

fn handle_sdvod(
    socket: &mut TcpStream,
    seq: u64,
    vod: &Value,
    ctx: &StreamSessionCtx,
    shared: &Shared,
) -> anyhow::Result<()> {
    let supplied_uid = vod
        .get("client_id")
        .or_else(|| vod.get("user_id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let (session_id, ts_bytes) = {
        let mut state = shared.state.lock().unwrap();
        if state.media_slots.expired_user_id_remaining > 0 {
            state.media_slots.expired_user_id_remaining -= 1;
            state.session_counter = state.session_counter.saturating_add(1);
            let refreshed = format!("vod-uid-{:04}", state.session_counter);
            state.media_slots.active_vod_user_id = refreshed.clone();
            let err = json!({"type":"response","seq":seq,"params":{"error_code":-71103,"msg":"expired user_id","new_user_id":refreshed}});
            return write_json_part(socket, ctx.part_boundary, &err);
        }
        if !supplied_uid.is_empty() && supplied_uid != state.media_slots.active_vod_user_id {
            let err = json!({"type":"response","seq":seq,"params":{"error_code":-71103,"msg":"invalid user_id"}});
            return write_json_part(socket, ctx.part_boundary, &err);
        }
        state.session_counter = state.session_counter.saturating_add(1);
        let sid = state.session_counter.to_string();
        let (video, audio, _) = resolve_media_codecs(&state, ctx.child_id.as_deref());
        (sid, generate_mpeg_ts(video, audio))
    };

    let ack =
        json!({"type":"response","seq":seq,"params":{"session_id":session_id,"error_code":0}});
    write_json_part(socket, ctx.part_boundary, &ack)?;
    write_media_part(
        socket,
        ctx.part_boundary,
        "video/mp2t",
        &session_id,
        1,
        "0",
        &ts_bytes,
    )?;
    let finished = json!({
        "type": "notification",
        "params": { "event_type": "stream_status", "status": "finished" }
    });
    write_json_part(socket, ctx.part_boundary, &finished)
}

fn finalize_talk(ctx: &mut StreamSessionCtx, shared: &Shared, cleanly_closed: bool) {
    let Some(talk) = ctx.talk_state.take() else {
        return;
    };
    let mut state = shared.state.lock().unwrap();
    state.talk_uploads.push(TalkUpload {
        session_id: talk.session_id,
        mode: talk.mode,
        frames: talk.frames,
        cleanly_closed,
    });
    if state.media_slots.talk_owner_conn == Some(ctx.conn_id) {
        state.media_slots.talk_active = false;
        state.media_slots.talk_owner_conn = None;
    }
    shared.changed.notify_all();
}

fn write_json_part(socket: &mut TcpStream, boundary: &str, value: &Value) -> anyhow::Result<()> {
    let body = serde_json::to_vec(value)?;
    let header = format!(
        "{boundary}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes())?;
    socket.write_all(&body)?;
    socket.write_all(b"\r\n")?;
    socket.flush()?;
    Ok(())
}

fn write_media_part(
    socket: &mut TcpStream,
    boundary: &str,
    content_type: &str,
    session_id: &str,
    data_seq: u64,
    encrypt_flag: &str,
    body: &[u8],
) -> anyhow::Result<()> {
    let header = format!(
        "{boundary}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-If-Encrypt: {encrypt_flag}\r\nX-Session-Id: {session_id}\r\nX-Data-Sequence: {data_seq}\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes())?;
    socket.write_all(body)?;
    socket.write_all(b"\r\n")?;
    socket.flush()?;
    Ok(())
}
