use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use crate::crypto::KlapCipher;
use crate::profile::{BatchAnomaly, DeviceProfile};

/// Maximum captured requests retained by [`crate::FakeTapo`].
pub const REQUESTS_MAX: usize = 256;
/// Maximum concurrent worker connections per listener.
pub const CONNECTIONS_MAX: usize = 16;
/// Maximum combined bytes across queued scripted replies.
pub const SCRIPT_BYTES_MAX: usize = 16 * 1024 * 1024;
/// Maximum uploaded talkback audio bytes accepted per talk session.
pub const TALK_BYTES_MAX: usize = 2_400_000;

pub const SCRIPTS_MAX: usize = 128;
pub const ENDPOINT_OVERRIDES_MAX: usize = 64;
pub const MUTATIONS_MAX: usize = 256;
pub const NONCES_MAX: usize = 256;
pub const NONCE_HISTORY_MAX: usize = 16;

/// A scripted HTTP/wire response with optional delays, fragmentation, or hold-open.
#[derive(Clone, Debug)]
pub struct Reply {
    pub(crate) fragments: Vec<(Duration, Vec<u8>)>,
    pub(crate) hold: bool,
}

impl Reply {
    /// Sends exact wire bytes, including malformed HTTP for negative tests.
    pub fn raw(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            fragments: vec![(Duration::ZERO, bytes.into())],
            hold: false,
        }
    }

    /// Sends a bounded HTTP response and closes its connection.
    pub fn http(status: u16, media_type: &str, body: impl AsRef<[u8]>) -> Self {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            _ => "Test",
        };
        let body = body.as_ref();
        let mut bytes = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        Self::raw(bytes)
    }

    /// Appends another fragment after an interruptible delay.
    pub fn then(mut self, delay: Duration, bytes: impl Into<Vec<u8>>) -> Self {
        self.fragments.push((delay, bytes.into()));
        self
    }

    /// Keeps the connection open after the last fragment until the fixture drops.
    pub const fn hold_open(mut self) -> Self {
        self.hold = true;
        self
    }

    /// Splits all fragments into writes of at most `chunk_bytes`.
    ///
    /// # Errors
    /// Returns an error when `chunk_bytes` is outside `1..=65536`.
    pub fn fragmented(mut self, chunk_bytes: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=65_536).contains(&chunk_bytes),
            "invalid fake-tapo fragment size"
        );
        let mut fragments = Vec::new();
        for (delay, bytes) in self.fragments {
            for (index, chunk) in bytes.chunks(chunk_bytes).enumerate() {
                fragments.push((
                    if index == 0 { delay } else { Duration::ZERO },
                    chunk.to_vec(),
                ));
            }
        }
        self.fragments = fragments;
        Ok(self)
    }

    pub(crate) fn byte_len(&self) -> usize {
        self.fragments.iter().map(|(_, bytes)| bytes.len()).sum()
    }
}

/// One captured HTTP request with secret-safe diagnostic formatting.
#[derive(Clone)]
pub struct CapturedRequest {
    pub(crate) server: &'static str,
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: Vec<u8>,
    pub(crate) authenticated: bool,
}

impl CapturedRequest {
    /// Returns which fake endpoint received the request (`"legacy"`, `"klap"`, or `"media"`).
    pub const fn server(&self) -> &'static str {
        self.server
    }

    /// Returns the HTTP method.
    pub fn method(&self) -> &str {
        &self.method
    }

    /// Returns the exact request target.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Returns a header value using a case-insensitive lookup.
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
            .field("server", &self.server)
            .field("method", &self.method)
            .field("target", &self.target)
            .field("authenticated", &self.authenticated)
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Recorded control mutation for assertions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedMutation {
    /// Target child `device_id` when wrapped in `controlChild`, or `None` for the root device.
    pub child_id: Option<String>,
    /// Tapo method name (`"motor.move"`, `"motor.stop"`, `"cruiseStop"`, `"goto_preset"`, etc.).
    pub method: String,
    /// Raw JSON parameters passed to the method.
    pub params: serde_json::Value,
}

/// Recorded talkback `audio/mp2t` upload session on TCP 8800.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TalkUpload {
    /// Negotiated `X-Session-Id` value.
    pub session_id: String,
    /// Talk mode requested by the client (e.g. `"aec"`).
    pub mode: String,
    /// Individual `audio/mp2t` upload frames received from the client.
    pub frames: Vec<Vec<u8>>,
    /// Whether the client cleanly closed the upload socket/session.
    pub cleanly_closed: bool,
}

/// TLS certificate metadata exposed for fingerprint pinning tests.
#[derive(Clone, Debug)]
pub struct TlsCertInfo {
    /// DER-encoded leaf certificate bytes.
    pub cert_der: Vec<u8>,
    /// PEM-encoded leaf certificate string.
    pub cert_pem: String,
    /// Uppercase SHA-256 hex fingerprint of the leaf certificate DER.
    pub sha256_hex: String,
}

pub struct LegacySession {
    pub stok: String,
    pub cnonce: String,
    pub hashed_password: String,
    pub lsk: [u8; 16],
    pub ivb: [u8; 16],
    pub next_seq: u64,
    pub secure: bool,
}

pub struct KlapSession {
    pub local_seed: Vec<u8>,
    pub remote_seed: Vec<u8>,
    pub auth_hash: Vec<u8>,
    pub version: u8,
    pub verified: bool,
    pub cipher: Option<KlapCipher>,
    pub last_seq: Option<i32>,
}

pub struct MediaSlotState {
    pub preview_active: bool,
    pub preview_owner_conn: Option<u64>,
    pub talk_active: bool,
    pub talk_owner_conn: Option<u64>,
    pub active_vod_user_id: String,
    pub expired_user_id_remaining: u32,
}

pub struct DeviceMutableState {
    pub motion_enabled: bool,
    pub digital_sensitivity: String,
    pub privacy_enabled: bool,
    pub spotlight_enabled: bool,
    pub spotlight_intensity: u8,
    pub night_vision_mode: String,
    pub alarm_enabled: bool,
    pub speaker_volume: u8,
    pub mic_volume: u8,
    pub sleeping: bool,
}

pub struct Shared {
    pub stopped: AtomicBool,
    pub changed: Condvar,
    pub username: String,
    pub password: String,
    pub klap_username: String,
    pub klap_password: String,
    pub media_username: String,
    pub media_password: String,
    pub state: Mutex<State>,
}

impl Shared {
    pub fn wait(&self, duration: Duration) -> bool {
        let (guard, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), duration, |_| {
                !self.stopped.load(std::sync::atomic::Ordering::Acquire)
            })
            .unwrap();
        drop(guard);
        self.stopped.load(std::sync::atomic::Ordering::Acquire)
    }
}

pub struct State {
    pub continuous: bool,
    pub profile: DeviceProfile,
    pub device: DeviceMutableState,
    pub scripts: VecDeque<Reply>,
    pub endpoint_replies: BTreeMap<String, Reply>,
    pub requests: Vec<CapturedRequest>,
    pub mutations: Vec<RecordedMutation>,
    pub talk_uploads: Vec<TalkUpload>,
    pub sockets: BTreeMap<u64, TcpStream>,
    pub next_socket: u64,
    pub pending_nonces: BTreeMap<String, String>,
    pub legacy_session: Option<LegacySession>,
    pub legacy_in_flight: bool,
    pub lockout_retry_after: Option<u32>,
    pub poison_next_legacy: bool,
    pub batch_anomaly: BatchAnomaly,
    pub klap_sessions: BTreeMap<String, KlapSession>,
    pub media_nonce_counter: u64,
    pub previous_media_nonces: VecDeque<String>,
    pub stale_media_nonces_remaining: u32,
    pub digest_counts: BTreeMap<(String, String), u32>,
    pub media_slots: MediaSlotState,
    pub download_window_acks: Vec<u64>,
    pub preview_channels: Vec<u32>,
    pub session_counter: u64,
}

impl State {
    pub fn push_request(&mut self, request: CapturedRequest) -> anyhow::Result<()> {
        if self.continuous {
            if self.requests.len() >= REQUESTS_MAX {
                self.requests.remove(0);
            }
        } else {
            anyhow::ensure!(
                self.requests.len() < REQUESTS_MAX,
                "fake-tapo request history exhausted"
            );
        }
        self.requests.push(request);
        Ok(())
    }

    pub fn push_mutation(&mut self, mutation: RecordedMutation) -> anyhow::Result<()> {
        if self.continuous {
            if self.mutations.len() >= MUTATIONS_MAX {
                self.mutations.remove(0);
            }
        } else {
            anyhow::ensure!(
                self.mutations.len() < MUTATIONS_MAX,
                "fake-tapo mutation history exhausted"
            );
        }
        self.mutations.push(mutation);
        Ok(())
    }

    pub fn close_all_sockets(&self) {
        for socket in self.sockets.values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}
