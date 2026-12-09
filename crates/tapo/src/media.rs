//! Blocking TCP 8800 Tapo media, live preview, backchannel talkback, and sdvod transport.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use digest_auth::{AuthContext, HttpMethod};
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::credentials::{MediaCredentials, MediaSecret};
use crate::crypto::{
    HashAlgorithm, MediaSessionKeys, decrypt_media_payload, encrypt_media_payload,
    media_password_digest, parse_encrypt_type_param, parse_key_exchange_with_fallback,
};
use crate::error::{Error, ErrorKind};
use crate::legacy::{extract_suspension_secs, parse_bounded_json};
use crate::multipart::{
    DEFAULT_CLIENT_BOUNDARY, MultipartDecoder, MultipartPart, encode_multipart_part,
};
use crate::ts::{
    AudioCodec, DemuxedSample, HUB_CHILD_TALKBACK_FRAME_BYTES, HUB_CHILD_TALKBACK_PTS_STEP_90KHZ,
    TsDemuxer, TsMuxer,
};
use crate::{AUTH_ATTEMPTS_MAX, CONNECT_TIMEOUT, HEADER_BYTES_MAX, REQUEST_TIMEOUT};

const IO_POLL_SLICE: Duration = Duration::from_millis(100);
const CLOSE_NOTIFY_TIMEOUT: Duration = Duration::from_millis(150);
const READ_CHUNK_BYTES: usize = 16 * 1024;
const PENDING_PARTS_MAX: usize = 64;
const SESSION_QUEUES_MAX: usize = 32;
const COOKIE_BYTES_MAX: usize = 512;

/// Optional query parameters appended to `POST /stream` on port 8800.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MediaStreamParams {
    /// Hub child device identifier (`deviceId`).
    pub device_id: Option<String>,
    /// Stable per-session UUID (`playerId`, also sent as `X-Client-UUID`).
    pub player_id: Option<String>,
    /// Stream mode (`"video"` for child live view, `"talk"` for hub talkback, `"sdvod"` for VOD).
    pub stream_type: Option<String>,
    /// Optional talk mode appended as `mode` query parameter (for hub-child `"aec"` talkback).
    pub talk_mode: Option<String>,
    /// Start timestamp in seconds for `sdvod` playback.
    pub start_time: Option<i64>,
}

impl MediaStreamParams {
    /// Formats the relative request target `/stream` with validated query parameters.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if any parameter contains unsafe characters.
    pub fn to_request_target(&self) -> Result<String, Error> {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if let Some(id) = &self.device_id {
            validate_param(id)?;
            pairs.push(("deviceId", id.clone()));
        }
        if let Some(player) = &self.player_id {
            validate_param(player)?;
            pairs.push(("playerId", player.clone()));
        }
        if let Some(kind) = &self.stream_type {
            validate_param(kind)?;
            pairs.push(("type", kind.clone()));
        }
        if let Some(mode) = &self.talk_mode {
            validate_param(mode)?;
            pairs.push(("mode", mode.clone()));
        }
        if let Some(start) = self.start_time {
            pairs.push(("start_time", start.to_string()));
        }
        if pairs.is_empty() {
            return Ok("/stream".to_owned());
        }
        let mut url = url::Url::parse("http://localhost/stream")
            .map_err(|_| Error::new(ErrorKind::InvalidInput))?;
        {
            let mut query = url.query_pairs_mut();
            for (k, v) in pairs {
                query.append_pair(k, &v);
            }
        }
        Ok(url
            .query()
            .map_or_else(|| "/stream".to_owned(), |q| format!("/stream?{q}")))
    }
}

/// Configuration for opening a [`MediaClient`] connection on TCP 8800.
pub struct MediaClientConfig {
    /// Target TCP socket address (`ip:8800`).
    pub addr: SocketAddr,
    /// Validated Digest username and typed media secret.
    pub credentials: MediaCredentials,
    /// Optional query parameters for hub children or `sdvod`.
    pub params: MediaStreamParams,
    /// Optional flow-window size (for example `Some(500)` for `sdvod` downloads).
    pub window_size: Option<u32>,
    /// Cancellation callback polled during socket waits.
    pub cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Read/write timeout per operation.
    pub timeout: Duration,
}

impl MediaClientConfig {
    /// Creates a configuration with default 10-second timeout and no cancellation hook.
    #[must_use]
    pub fn new(addr: SocketAddr, credentials: MediaCredentials) -> Self {
        Self {
            addr,
            credentials,
            params: MediaStreamParams::default(),
            window_size: None,
            cancelled: Arc::new(|| false),
            timeout: REQUEST_TIMEOUT,
        }
    }
}

impl fmt::Debug for MediaClientConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MediaClientConfig")
            .field("addr", &self.addr)
            .field("params", &self.params)
            .field("window_size", &self.window_size)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// Authenticated TCP 8800 multipart session supporting live preview, talkback, and `sdvod`.
pub struct MediaClient {
    stream: Option<TcpStream>,
    keys: MediaSessionKeys,
    stream_encrypted: bool,
    decoder: MultipartDecoder,
    demuxer: TsDemuxer,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    timeout: Duration,
    window_size: Option<u32>,
    next_seq: u64,
    session_queues: BTreeMap<u64, Vec<MultipartPart>>,
    pending_samples: Vec<DemuxedSample>,
    last_acked_seq: u64,
}

impl MediaClient {
    /// Connects to TCP 8800, completes HTTP Digest `qop=auth` + `Key-Exchange`, and opens `/stream`.
    ///
    /// # Errors
    /// Returns authentication, key-exchange, timeout, cancellation, or transport errors.
    pub fn connect(config: MediaClientConfig, cnonce: &str) -> Result<Self, Error> {
        if cnonce.is_empty() || cnonce.len() > 128 || config.timeout.is_zero() {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        check_cancelled(&*config.cancelled)?;
        let target = config.params.to_request_target()?;
        let mut stream = TcpStream::connect_timeout(&config.addr, CONNECT_TIMEOUT)?;
        let _ = stream.set_read_timeout(Some(IO_POLL_SLICE));
        let _ = stream.set_write_timeout(Some(IO_POLL_SLICE));
        let deadline = Instant::now() + config.timeout;

        let negotiated =
            negotiate_digest_and_key_exchange(&mut stream, &config, &target, cnonce, deadline)?;
        let kx = parse_key_exchange_with_fallback(&negotiated.key_exchange, negotiated.algo)?;
        let digest_hex = media_password_digest(config.credentials.secret(), kx.algorithm)?;
        let keys = MediaSessionKeys::derive(&kx.username, &kx.nonce, &digest_hex)?;
        let mut decoder = MultipartDecoder::from_content_type(negotiated.content_type.as_deref())?;
        if !negotiated.trailing.is_empty() {
            decoder.push(&negotiated.trailing)?;
        }

        Ok(Self {
            stream: Some(stream),
            keys,
            stream_encrypted: negotiated.stream_encrypted,
            decoder,
            demuxer: TsDemuxer::new(),
            cancelled: config.cancelled,
            timeout: config.timeout,
            window_size: config.window_size,
            next_seq: 1,
            session_queues: BTreeMap::new(),
            pending_samples: Vec::new(),
            last_acked_seq: 0,
        })
    }

    /// Sends a JSON control request on the open multipart stream and awaits its `session_id`.
    ///
    /// # Errors
    /// Returns session, device, padding, cancellation, timeout, or transport errors.
    pub fn send_session_request(&mut self, mut body: Value, encrypt: bool) -> Result<u64, Error> {
        let seq = self.next_seq;
        self.next_seq = seq
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        if let Some(obj) = body.as_object_mut() {
            obj.insert("seq".to_owned(), json!(seq));
        }
        let raw_json = serde_json::to_vec(&body)?;
        let wire_bytes = if encrypt {
            encrypt_media_payload(&self.keys, &raw_json)?
        } else {
            raw_json
        };
        let mut headers = Vec::new();
        if encrypt {
            headers.push(("X-If-Encrypt", "1".to_owned()));
        }
        if let Some(win) = self.window_size {
            headers.push(("X-Data-Window-Size", win.to_string()));
        }
        let header_refs: Vec<(&str, &str)> =
            headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let part = encode_multipart_part(
            DEFAULT_CLIENT_BOUNDARY,
            "application/json",
            &header_refs,
            &wire_bytes,
        )?;
        self.write_raw(&part)?;

        let deadline = Instant::now() + self.timeout;
        loop {
            let part = self.read_raw_part(deadline)?;
            if part.content_type == "application/json" {
                let plain = self.decrypt_if_needed(&part)?;
                let json = parse_bounded_json(&plain)?;
                check_media_json_error(&json)?;
                let resp_seq = json
                    .get("seq")
                    .and_then(Value::as_u64)
                    .or(part.data_sequence);
                let session_id = json
                    .pointer("/params/session_id")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse::<u64>().ok()))
                    .or(part.session_id);
                if resp_seq == Some(seq)
                    && let Some(sid) = session_id
                {
                    self.session_queues.entry(sid).or_default();
                    return Ok(sid);
                }
            } else if let Some(sid) = part.session_id {
                self.enqueue_session_part(sid, part)?;
            }
        }
    }

    /// Starts a live preview request on `channel` (`"HD"` / `"VGA"`) and returns `session_id`.
    ///
    /// # Errors
    /// Returns protocol, session, or transport errors.
    pub fn start_preview(
        &mut self,
        channel: u32,
        resolution: &str,
        audio: &str,
        encrypt_request: bool,
    ) -> Result<u64, Error> {
        let req = json!({
            "type": "request",
            "params": {
                "method": "get",
                "preview": {
                    "audio": [audio],
                    "channels": [channel],
                    "resolutions": [resolution],
                }
            }
        });
        self.send_session_request(req, encrypt_request)
    }

    /// Starts a backchannel-only AEC talkback session without opening a preview stream.
    ///
    /// Consumes `self` so the connection cannot simultaneously be used for live preview.
    ///
    /// # Errors
    /// Returns [`ErrorKind::TalkbackBusy`] when the camera audio slot is occupied, or
    /// transport/auth errors.
    pub fn into_talkback(
        mut self,
        codec: AudioCodec,
        encrypt_audio: bool,
    ) -> Result<TalkbackSession, Error> {
        let session_id = self.request_talk_session()?;
        let mut muxer = TsMuxer::new(codec);
        let init_ts = muxer.header_packets();
        let mut session = TalkbackSession {
            client: self,
            session_id,
            muxer,
            encrypt_audio,
            hub_child: false,
            hub_buf: Vec::new(),
            hub_pts_90khz: 0,
            hub_pts_initialized: false,
            closed: false,
        };
        session.send_ts_chunk(&init_ts)?;
        Ok(session)
    }

    /// Starts an H200 hub-child backchannel session using 1504-byte (8 TS packet) groups.
    ///
    /// Unlike direct cameras, hub children omit standalone initialization headers and wrap
    /// every 960-byte (120 ms) PCMA payload with repeated PAT+PMT headers.
    ///
    /// # Errors
    /// Returns [`ErrorKind::TalkbackBusy`] when the child audio slot is occupied, or
    /// transport/auth errors.
    pub fn into_hub_child_talkback(
        mut self,
        codec: AudioCodec,
        encrypt_audio: bool,
    ) -> Result<TalkbackSession, Error> {
        let session_id = self.request_talk_session()?;
        Ok(TalkbackSession {
            client: self,
            session_id,
            muxer: TsMuxer::new_hub_child(codec),
            encrypt_audio,
            hub_child: true,
            hub_buf: Vec::with_capacity(HUB_CHILD_TALKBACK_FRAME_BYTES),
            hub_pts_90khz: 0,
            hub_pts_initialized: false,
            closed: false,
        })
    }

    fn request_talk_session(&mut self) -> Result<u64, Error> {
        let req = json!({
            "type": "request",
            "params": {
                "method": "get",
                "talk": { "mode": "aec" }
            }
        });
        self.send_session_request(req, false)
    }

    /// Reads and decrypts the next part belonging to `session_id`, sending window ACKs if enabled.
    ///
    /// # Errors
    /// Returns decryption, framing, timeout, cancellation, or transport errors.
    pub fn next_session_part(&mut self, session_id: u64) -> Result<Option<MultipartPart>, Error> {
        if let Some(queue) = self.session_queues.get_mut(&session_id)
            && !queue.is_empty()
        {
            return Ok(Some(queue.remove(0)));
        }
        let deadline = Instant::now() + self.timeout;
        loop {
            let part = match self.read_raw_part(deadline) {
                Ok(part) => part,
                Err(err)
                    if matches!(err.kind(), ErrorKind::Transport) && self.decoder.is_finished() =>
                {
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
            self.maybe_send_window_ack(session_id, &part)?;
            if part.content_type == "application/json" {
                let plain = self.decrypt_if_needed(&part)?;
                let json = parse_bounded_json(&plain)?;
                check_media_json_error(&json)?;
                if json.pointer("/params/event_type").and_then(Value::as_str)
                    == Some("stream_status")
                    && json.pointer("/params/status").and_then(Value::as_str) == Some("finished")
                {
                    return Ok(None);
                }
                if part.session_id == Some(session_id) {
                    let mut out = part;
                    out.body = plain;
                    out.encrypted = false;
                    return Ok(Some(out));
                }
                continue;
            }
            if part.session_id == Some(session_id) || part.session_id.is_none() {
                let plain = self.decrypt_if_needed(&part)?;
                let mut out = part;
                out.body = plain;
                out.encrypted = false;
                return Ok(Some(out));
            }
            if let Some(other_sid) = part.session_id {
                self.enqueue_session_part(other_sid, part)?;
            }
        }
    }

    /// Reads the next demuxed MPEG-TS sample for `session_id`, or `None` at clean stream end.
    ///
    /// # Errors
    /// Returns decryption, MPEG-TS resync, timeout, cancellation, or transport errors.
    pub fn next_demuxed_sample(&mut self, session_id: u64) -> Result<Option<DemuxedSample>, Error> {
        loop {
            if !self.pending_samples.is_empty() {
                return Ok(Some(self.pending_samples.remove(0)));
            }
            let Some(part) = self.next_session_part(session_id)? else {
                let trailing = self.demuxer.finish();
                if !trailing.is_empty() {
                    self.pending_samples = trailing;
                    return Ok(Some(self.pending_samples.remove(0)));
                }
                return Ok(None);
            };
            if part.content_type != "video/mp2t" || part.body.is_empty() {
                continue;
            }
            self.demuxer.push(&part.body)?;
            self.pending_samples = self.demuxer.drain_samples()?;
        }
    }

    /// Returns accumulated MPEG-TS codec and silence diagnostics.
    #[must_use]
    pub const fn ts_diagnostics(&self) -> &crate::ts::TsDiagnostics {
        self.demuxer.diagnostics()
    }

    /// Closes the underlying TCP socket immediately.
    pub fn close(mut self) {
        self.shutdown_socket();
    }

    fn shutdown_socket(&mut self) {
        self.session_queues.clear();
        if let Some(mut stream) = self.stream.take() {
            send_closing_boundary(&mut stream);
            let _ = stream.shutdown(Shutdown::Write);
            let _ = stream.set_read_timeout(Some(CLOSE_NOTIFY_TIMEOUT));
            let mut drain = [0_u8; 64];
            let _ = stream.read(&mut drain);
        }
    }

    fn decrypt_if_needed(&self, part: &MultipartPart) -> Result<Vec<u8>, Error> {
        if part.body.is_empty() {
            return Ok(Vec::new());
        }
        // Some Tapo firmwares set X-If-Encrypt: 1 on the HTTP 200 /stream response rather than
        // repeating it on each media part while still sending plaintext JSON control replies.
        let encrypted = part.encrypted
            || (self.stream_encrypted
                && (part.content_type != "application/json"
                    || !part.body.trim_ascii_start().starts_with(b"{")));
        if encrypted {
            decrypt_media_payload(&self.keys, &part.body)
        } else {
            Ok(part.body.clone())
        }
    }

    fn enqueue_session_part(&mut self, sid: u64, part: MultipartPart) -> Result<(), Error> {
        if !self.session_queues.contains_key(&sid)
            && self.session_queues.len() >= SESSION_QUEUES_MAX
        {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let queue = self.session_queues.entry(sid).or_default();
        if queue.len() >= PENDING_PARTS_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        queue.push(part);
        Ok(())
    }

    fn maybe_send_window_ack(
        &mut self,
        session_id: u64,
        part: &MultipartPart,
    ) -> Result<(), Error> {
        let Some(win) = self.window_size else {
            return Ok(());
        };
        let Some(seq) = part.data_sequence else {
            return Ok(());
        };
        let win_u64 = u64::from(win);
        if win_u64 == 0 || seq == 0 || seq % win_u64 != 0 || seq <= self.last_acked_seq {
            return Ok(());
        }
        self.last_acked_seq = seq;
        let payload = serde_json::to_vec(&json!({
            "type": "notification",
            "params": { "event_type": "stream_sequence" }
        }))?;
        let sid_str = session_id.to_string();
        let recv_str = seq.to_string();
        let frame = encode_multipart_part(
            DEFAULT_CLIENT_BOUNDARY,
            "application/json",
            &[("X-Session-Id", &sid_str), ("X-Data-Received", &recv_str)],
            &payload,
        )?;
        self.write_raw(&frame)
    }

    fn write_raw(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        let deadline = Instant::now() + self.timeout;
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| Error::new(ErrorKind::Cancelled))?;
        while !bytes.is_empty() {
            check_cancelled(&*self.cancelled)?;
            if Instant::now() >= deadline {
                return Err(Error::new(ErrorKind::Timeout));
            }
            match stream.write(bytes) {
                Ok(0) => return Err(Error::new(ErrorKind::Transport)),
                Ok(n) => bytes = &bytes[n..],
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => return Err(Error::from(err)),
            }
        }
        Ok(())
    }

    fn read_raw_part(&mut self, deadline: Instant) -> Result<MultipartPart, Error> {
        let mut buf = [0u8; READ_CHUNK_BYTES];
        loop {
            if let Some(part) = self.decoder.next_part()? {
                return Ok(part);
            }
            check_cancelled(&*self.cancelled)?;
            if Instant::now() >= deadline {
                return Err(Error::new(ErrorKind::Timeout));
            }
            let stream = self
                .stream
                .as_mut()
                .ok_or_else(|| Error::new(ErrorKind::Cancelled))?;
            match stream.read(&mut buf) {
                Ok(0) => return Err(Error::new(ErrorKind::Transport)),
                Ok(n) => self.decoder.push(&buf[..n])?,
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => return Err(Error::from(err)),
            }
        }
    }
}

impl Drop for MediaClient {
    fn drop(&mut self) {
        self.shutdown_socket();
    }
}

impl fmt::Debug for MediaClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MediaClient")
            .field("connected", &self.stream.is_some())
            .field("next_seq", &self.next_seq)
            .finish_non_exhaustive()
    }
}

/// Exclusive backchannel-only TCP 8800 talkback uploader that closes its socket on drop.
pub struct TalkbackSession {
    client: MediaClient,
    session_id: u64,
    muxer: TsMuxer,
    encrypt_audio: bool,
    hub_child: bool,
    hub_buf: Vec<u8>,
    hub_pts_90khz: u64,
    hub_pts_initialized: bool,
    closed: bool,
}

impl TalkbackSession {
    /// Returns the camera-assigned talk session ID.
    #[must_use]
    pub const fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Muxes and sends one audio frame (`audio/mp2t`) with `X-Session-Id` and encryption headers.
    ///
    /// # Errors
    /// Closes the socket immediately on error and returns [`ErrorKind::Cancelled`] if closed.
    pub fn send_audio_frame(
        &mut self,
        pts_90khz: Option<u64>,
        samples: &[u8],
    ) -> Result<(), Error> {
        if self.closed {
            return Err(Error::new(ErrorKind::Cancelled));
        }
        if samples.is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        if self.hub_child {
            return self.send_hub_child_samples(pts_90khz, samples);
        }
        let ts_bytes = self.muxer.mux_audio_frame(pts_90khz, samples)?;
        if let Err(err) = self.send_ts_chunk(&ts_bytes) {
            self.abort();
            return Err(err);
        }
        Ok(())
    }

    /// Cleanly closes the talkback session and releases the camera audio slot.
    pub fn close(mut self) {
        self.flush_hub_tail();
        self.abort();
    }

    fn send_hub_child_samples(
        &mut self,
        pts_90khz: Option<u64>,
        samples: &[u8],
    ) -> Result<(), Error> {
        if !self.hub_pts_initialized {
            self.hub_pts_initialized = true;
            if let Some(pts) = pts_90khz {
                self.hub_pts_90khz = pts;
            }
        }
        if self.hub_buf.len().saturating_add(samples.len()) > crate::MEDIA_PART_MAX / 2 {
            self.abort();
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        self.hub_buf.extend_from_slice(samples);
        while self.hub_buf.len() >= HUB_CHILD_TALKBACK_FRAME_BYTES {
            let chunk: Vec<u8> = self
                .hub_buf
                .drain(..HUB_CHILD_TALKBACK_FRAME_BYTES)
                .collect();
            let group = self.muxer.mux_hub_child_group(self.hub_pts_90khz, &chunk)?;
            if let Err(err) = self.send_ts_chunk(&group) {
                self.abort();
                return Err(err);
            }
            self.hub_pts_90khz = self
                .hub_pts_90khz
                .saturating_add(HUB_CHILD_TALKBACK_PTS_STEP_90KHZ);
        }
        Ok(())
    }

    fn flush_hub_tail(&mut self) {
        if !self.closed && self.hub_child && !self.hub_buf.is_empty() {
            self.hub_buf.resize(HUB_CHILD_TALKBACK_FRAME_BYTES, 0xD5);
            let tail = std::mem::take(&mut self.hub_buf);
            if let Ok(group) = self.muxer.mux_hub_child_group(self.hub_pts_90khz, &tail) {
                let _ = self.send_ts_chunk(&group);
            }
        }
    }

    fn send_ts_chunk(&mut self, ts_bytes: &[u8]) -> Result<(), Error> {
        let (enc_flag, payload) = if self.encrypt_audio {
            ("1", encrypt_media_payload(&self.client.keys, ts_bytes)?)
        } else {
            ("0", ts_bytes.to_vec())
        };
        let sid = self.session_id.to_string();
        let frame = encode_multipart_part(
            DEFAULT_CLIENT_BOUNDARY,
            "audio/mp2t",
            &[("X-If-Encrypt", enc_flag), ("X-Session-Id", &sid)],
            &payload,
        )?;
        self.client.write_raw(&frame)
    }

    fn abort(&mut self) {
        if !self.closed {
            self.closed = true;
            self.client.shutdown_socket();
        }
    }
}

impl Drop for TalkbackSession {
    fn drop(&mut self) {
        self.abort();
    }
}

impl fmt::Debug for TalkbackSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TalkbackSession")
            .field("session_id", &self.session_id)
            .field("encrypt_audio", &self.encrypt_audio)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

fn send_closing_boundary(stream: &mut TcpStream) {
    let _ = stream.set_write_timeout(Some(CLOSE_NOTIFY_TIMEOUT));
    let delimiter = format!("--{DEFAULT_CLIENT_BOUNDARY}--\r\n");
    let _ = stream.write_all(delimiter.as_bytes());
    let _ = stream.flush();
}

struct NegotiatedStreamHead {
    key_exchange: String,
    content_type: Option<String>,
    stream_encrypted: bool,
    trailing: Vec<u8>,
    algo: HashAlgorithm,
}

fn negotiate_digest_and_key_exchange(
    stream: &mut TcpStream,
    config: &MediaClientConfig,
    target: &str,
    cnonce: &str,
    deadline: Instant,
) -> Result<NegotiatedStreamHead, Error> {
    let mut auth_header: Option<Zeroizing<String>> = None;
    let mut cookie: Option<String> = None;
    let mut negotiated_algo = HashAlgorithm::Md5;
    let mut sha256_fallback_tried = false;
    for attempt in 0..AUTH_ATTEMPTS_MAX {
        write_stream_post(
            stream,
            config,
            target,
            auth_header.as_ref(),
            cookie.as_deref(),
            deadline,
        )?;
        let (head, trailing) = match read_http_response_head(stream, &*config.cancelled, deadline) {
            Ok(pair) => pair,
            Err(err) if matches!(err.kind(), ErrorKind::Transport) && attempt > 0 => {
                *stream = reconnect_media_stream(config)?;
                write_stream_post(
                    stream,
                    config,
                    target,
                    auth_header.as_ref(),
                    cookie.as_deref(),
                    deadline,
                )?;
                read_http_response_head(stream, &*config.cancelled, deadline)?
            }
            Err(err) => return Err(err),
        };
        if head.status == 200 {
            let key_exchange = head
                .key_exchange
                .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
            return Ok(NegotiatedStreamHead {
                key_exchange,
                content_type: head.content_type,
                stream_encrypted: head.stream_encrypted,
                trailing,
                algo: negotiated_algo,
            });
        }
        if head.status != 401 {
            return Err(Error::with_http_status(
                ErrorKind::InvalidMediaSecret,
                head.status,
            ));
        }
        if let Some(new_cookie) = head.set_cookie {
            cookie = Some(new_cookie);
        }
        let challenge_raw = head
            .www_auth
            .ok_or_else(|| Error::new(ErrorKind::InvalidMediaSecret))?;
        let explicit_algo = parse_encrypt_type_param(&challenge_raw);
        let default_algo = match config.credentials.secret() {
            MediaSecret::Sha256Hex(_) => HashAlgorithm::Sha256,
            MediaSecret::Raw(_) | MediaSecret::Md5Hex(_) => HashAlgorithm::Md5,
        };
        negotiated_algo = explicit_algo.unwrap_or(default_algo);
        let (header, chosen_algo, used_fallback) = build_digest_response(
            &challenge_raw,
            config,
            target,
            cnonce,
            negotiated_algo,
            explicit_algo.is_some(),
            sha256_fallback_tried,
            auth_header.is_some(),
            attempt,
        )?;
        negotiated_algo = chosen_algo;
        sha256_fallback_tried |= used_fallback;
        auth_header = Some(header);
        if head.connection_close {
            *stream = reconnect_media_stream(config)?;
        } else {
            drain_response_body(
                stream,
                head.content_length,
                trailing.len(),
                &*config.cancelled,
                deadline,
            )?;
        }
    }
    Err(Error::new(ErrorKind::InvalidMediaSecret))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Digest response construction takes protocol state directly"
)]
fn build_digest_response(
    challenge_raw: &str,
    config: &MediaClientConfig,
    target: &str,
    cnonce: &str,
    algo: HashAlgorithm,
    explicit_encrypt_type: bool,
    sha256_fallback_tried: bool,
    had_auth: bool,
    attempt: usize,
) -> Result<(Zeroizing<String>, HashAlgorithm, bool), Error> {
    let params = challenge_raw
        .strip_prefix("Digest ")
        .or_else(|| challenge_raw.strip_prefix("digest "))
        .ok_or_else(|| Error::new(ErrorKind::InvalidMediaSecret))?;
    let mut parsed = digest_auth::parse(params)?;
    let can_try_sha256_fallback = had_auth
        && !parsed.stale
        && !explicit_encrypt_type
        && !sha256_fallback_tried
        && attempt + 1 < AUTH_ATTEMPTS_MAX
        && matches!(config.credentials.secret(), MediaSecret::Raw(_));
    if had_auth && ((!parsed.stale && !can_try_sha256_fallback) || attempt + 1 == AUTH_ATTEMPTS_MAX)
    {
        return Err(Error::with_http_status(ErrorKind::InvalidMediaSecret, 401));
    }
    let chosen_algo = if can_try_sha256_fallback {
        HashAlgorithm::Sha256
    } else {
        algo
    };
    let digest_pw = media_password_digest(config.credentials.secret(), chosen_algo)?;
    let mut ctx = AuthContext::new_with_method(
        config.credentials.username(),
        digest_pw.as_str(),
        target,
        None::<&[u8]>,
        HttpMethod::POST,
    );
    ctx.set_custom_cnonce(cnonce);
    Ok((
        Zeroizing::new(parsed.respond(&ctx)?.to_string()),
        chosen_algo,
        can_try_sha256_fallback,
    ))
}

fn drain_response_body(
    stream: &mut TcpStream,
    content_length: Option<usize>,
    already_read: usize,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    deadline: Instant,
) -> Result<(), Error> {
    let Some(total) = content_length else {
        return Ok(());
    };
    if total > HEADER_BYTES_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let mut remaining = total.saturating_sub(already_read);
    let mut scratch = [0u8; 512];
    while remaining > 0 {
        check_cancelled(cancelled)?;
        if Instant::now() >= deadline {
            return Err(Error::new(ErrorKind::Timeout));
        }
        let want = remaining.min(scratch.len());
        match stream.read(&mut scratch[..want]) {
            Ok(0) => return Err(Error::new(ErrorKind::Transport)),
            Ok(n) => remaining = remaining.saturating_sub(n),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(Error::from(err)),
        }
    }
    Ok(())
}

fn reconnect_media_stream(config: &MediaClientConfig) -> Result<TcpStream, Error> {
    let stream = TcpStream::connect_timeout(&config.addr, CONNECT_TIMEOUT)?;
    let _ = stream.set_read_timeout(Some(IO_POLL_SLICE));
    let _ = stream.set_write_timeout(Some(IO_POLL_SLICE));
    Ok(stream)
}

fn write_stream_post(
    stream: &mut TcpStream,
    config: &MediaClientConfig,
    target: &str,
    auth: Option<&Zeroizing<String>>,
    cookie: Option<&str>,
    deadline: Instant,
) -> Result<(), Error> {
    let mut req = Zeroizing::new(format!(
        "POST {target} HTTP/1.1\r\nHost: {}\r\nContent-Type: multipart/mixed; boundary={DEFAULT_CLIENT_BOUNDARY}\r\nConnection: keep-alive\r\nContent-Length: -1\r\n",
        config.addr
    ));
    if let Some(player_id) = &config.params.player_id {
        req.push_str(&format!("X-Client-UUID: {player_id}\r\n"));
    }
    if let Some(cookie_val) = cookie {
        req.push_str(&format!("Cookie: {cookie_val}\r\n"));
    }
    if let Some(auth_val) = auth {
        req.push_str(&format!("Authorization: {}\r\n", auth_val.as_str()));
    }
    req.push_str("\r\n");

    let mut slice = req.as_bytes();
    while !slice.is_empty() {
        check_cancelled(&*config.cancelled)?;
        if Instant::now() >= deadline {
            return Err(Error::new(ErrorKind::Timeout));
        }
        match stream.write(slice) {
            Ok(0) => return Err(Error::new(ErrorKind::Transport)),
            Ok(n) => slice = &slice[n..],
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(Error::from(err)),
        }
    }
    Ok(())
}

struct HttpResponseHead {
    status: u16,
    www_auth: Option<String>,
    key_exchange: Option<String>,
    content_type: Option<String>,
    content_length: Option<usize>,
    set_cookie: Option<String>,
    connection_close: bool,
    stream_encrypted: bool,
}

fn read_http_response_head(
    stream: &mut TcpStream,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
    deadline: Instant,
) -> Result<(HttpResponseHead, Vec<u8>), Error> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let split = end + 4;
            let head = parse_http_head(&buf[..split])?;
            return Ok((head, buf[split..].to_vec()));
        }
        if buf.len() > HEADER_BYTES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        check_cancelled(cancelled)?;
        if Instant::now() >= deadline {
            return Err(Error::new(ErrorKind::Timeout));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Error::new(ErrorKind::Transport)),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(Error::from(err)),
        }
    }
}

fn parse_http_head(bytes: &[u8]) -> Result<HttpResponseHead, Error> {
    let mut slots = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut slots);
    let httparse::Status::Complete(_) = resp
        .parse(bytes)
        .map_err(|_| Error::new(ErrorKind::MalformedResponse))?
    else {
        return Err(Error::new(ErrorKind::MalformedResponse));
    };
    let status = resp
        .code
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let mut www_auth = None;
    let mut key_exchange = None;
    let mut content_type = None;
    let mut content_length = None;
    let mut set_cookie = None;
    let mut connection_close = resp.version == Some(0);
    let mut stream_encrypted = false;
    for header in resp.headers {
        let val = std::str::from_utf8(header.value)
            .map(str::trim)
            .map_err(|_| Error::new(ErrorKind::MalformedResponse))?;
        if header.name.eq_ignore_ascii_case("www-authenticate") {
            www_auth = Some(val.to_owned());
        } else if header.name.eq_ignore_ascii_case("key-exchange") {
            key_exchange = Some(val.to_owned());
        } else if header.name.eq_ignore_ascii_case("content-type") {
            content_type = Some(val.to_owned());
        } else if header.name.eq_ignore_ascii_case("content-length") {
            content_length = val.parse::<usize>().ok();
        } else if header.name.eq_ignore_ascii_case("set-cookie") {
            set_cookie = extract_cookie_pair(val);
        } else if header.name.eq_ignore_ascii_case("connection") {
            connection_close = val.eq_ignore_ascii_case("close");
        } else if header.name.eq_ignore_ascii_case("x-if-encrypt") {
            stream_encrypted = val == "1" || val.eq_ignore_ascii_case("true");
        }
    }
    Ok(HttpResponseHead {
        status,
        www_auth,
        key_exchange,
        content_type,
        content_length,
        set_cookie,
        connection_close,
        stream_encrypted,
    })
}

fn extract_cookie_pair(header_val: &str) -> Option<String> {
    let pair = header_val.split(';').next()?.trim();
    if pair.is_empty()
        || pair.len() > COOKIE_BYTES_MAX
        || !pair.contains('=')
        || pair.bytes().any(|b| b.is_ascii_control())
    {
        return None;
    }
    Some(pair.to_owned())
}

fn check_media_json_error(json: &Value) -> Result<(), Error> {
    if let Some(secs) = extract_suspension_secs(json) {
        return Err(Error::new(ErrorKind::Suspended {
            retry_after_secs: secs,
        }));
    }
    let code = json
        .get("error_code")
        .or_else(|| json.pointer("/params/error_code"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if code != 0 {
        return Err(Error::from_vendor_code(code, None));
    }
    Ok(())
}

fn validate_param(val: &str) -> Result<(), Error> {
    if val.is_empty()
        || val.len() > 256
        || val
            .bytes()
            .any(|b| b.is_ascii_control() || matches!(b, b'?' | b'&' | b'#'))
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(())
}

fn check_cancelled(cancelled: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), Error> {
    if cancelled() {
        return Err(Error::new(ErrorKind::Cancelled));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_queues_are_capped_at_session_queues_max() {
        let mut client = MediaClient {
            stream: None,
            keys: MediaSessionKeys::derive("admin", "nonce1", "0123456789ABCDEF0123456789ABCDEF")
                .unwrap(),
            stream_encrypted: false,
            decoder: MultipartDecoder::with_boundary("--device-stream-boundary--").unwrap(),
            demuxer: TsDemuxer::new(),
            cancelled: Arc::new(|| false),
            timeout: Duration::from_secs(1),
            window_size: None,
            next_seq: 1,
            session_queues: BTreeMap::new(),
            pending_samples: Vec::new(),
            last_acked_seq: 0,
        };
        let part = MultipartPart {
            content_type: "video/mp2t".to_owned(),
            encrypted: false,
            session_id: Some(1),
            data_sequence: None,
            body: Vec::new(),
        };
        for sid in 1..=u64::try_from(SESSION_QUEUES_MAX).unwrap() {
            client.enqueue_session_part(sid, part.clone()).unwrap();
        }
        client.enqueue_session_part(1, part.clone()).unwrap();
        let err = client
            .enqueue_session_part(u64::try_from(SESSION_QUEUES_MAX + 1).unwrap(), part)
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::LimitExceeded);
    }
}
