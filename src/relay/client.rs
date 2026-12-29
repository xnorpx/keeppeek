//! Outbound `wss://` relay tunnel thread (`keeppeek-relay`) and HTTPS pairing/refresh helpers.

use super::MAX_RELAY_SESSIONS;
use super::protocol::{
    CLOSE_REVOKED, CLOSE_SUBSCRIPTION_INACTIVE, CLOSE_TOKEN_EXPIRED, E2eAuth, IceServerConfig,
    PROTOCOL_VERSION, SignalMessage,
};
use super::security::{normalize_pairing_code, sign_answer, sign_nvr_refresh, sign_pair_claim};
use super::ws::{WsClient, WsEvent};
use crate::config::remote_relay::{DEFAULT_KEEPALIVE_SECS, Settings, validate_service_origin};
use aws_lc_rs::signature::Ed25519KeyPair;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;
use zeroize::Zeroizing;

const BACKOFF_INITIAL_MS: u64 = 1_000;
const BACKOFF_MAX_MS: u64 = 60_000;
const SLOW_PROBE_INTERVAL: Duration = Duration::from_secs(300);

/// High-level state of the outbound relay tunnel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteRelayTunnelState {
    Disabled,
    Unpaired,
    Connecting,
    Connected,
    BackingOff,
    StoppedSubscriptionInactive,
    Revoked,
    Error,
}

/// Non-secret runtime snapshot exposed to WebRTC control and UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRelayStatusSnapshot {
    pub state: RemoteRelayTunnelState,
    pub paired: bool,
    pub nvr_id: String,
    pub active_sessions: u32,
    pub max_sessions: u32,
    pub last_connected_at_ms: Option<i64>,
    pub last_error_at_ms: Option<i64>,
    pub last_error: String,
    pub reconnect_attempts: u32,
    pub public_key_ed25519: String,
}

/// Response returned by `POST /api/v1/relay/pairing/claim`.
#[derive(Clone, Deserialize)]
pub struct PairingClaimResponse {
    pub nvr_id: String,
    pub signaling_url: String,
    pub signal_token: String,
    pub events_token: String,
    #[serde(default)]
    pub rotate_after: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub app_pubkey_ed25519: Option<String>,
}

impl std::fmt::Debug for PairingClaimResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingClaimResponse")
            .field("nvr_id", &self.nvr_id)
            .field("signaling_url", &self.signaling_url)
            .field("signal_token", &"[redacted]")
            .field("events_token", &"[redacted]")
            .field("rotate_after", &self.rotate_after)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Response returned by `POST /api/v1/relay/nvr/refresh`.
#[derive(Clone, Deserialize)]
pub struct NvrRefreshResponse {
    pub signal_token: String,
    pub events_token: String,
    #[serde(default)]
    pub rotate_after: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

impl std::fmt::Debug for NvrRefreshResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NvrRefreshResponse")
            .field("signal_token", &"[redacted]")
            .field("events_token", &"[redacted]")
            .field("rotate_after", &self.rotate_after)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Serialize)]
struct PairingClaimRequest<'a> {
    code: &'a str,
    nvr_id: &'a str,
    nvr_pubkey_ed25519: &'a str,
    ts: i64,
    signature: String,
}

#[derive(Serialize)]
struct NvrRefreshRequest<'a> {
    nvr_id: &'a str,
    ts: i64,
    nonce: String,
    signature: String,
}

/// Claims a short-lived single-use pairing code over HTTPS using an Ed25519 signature.
pub fn claim_pairing_code(
    service_origin: &str,
    code: &str,
    nvr_id: &str,
    nvr_pubkey_ed25519: &str,
    keypair: &Ed25519KeyPair,
) -> anyhow::Result<PairingClaimResponse> {
    let origin = validate_service_origin(service_origin)?;
    let normalized_code = normalize_pairing_code(code)?;
    let ts = unix_secs();
    let signature = sign_pair_claim(keypair, &normalized_code, nvr_id, ts);
    let body = PairingClaimRequest {
        code: &normalized_code,
        nvr_id,
        nvr_pubkey_ed25519,
        ts,
        signature,
    };
    let endpoint = format!("{origin}/api/v1/relay/pairing/claim");
    let payload = serde_json::to_vec(&body)?;
    let mut resp = ureq::post(&endpoint)
        .header("content-type", "application/json")
        .send(&payload)?;
    let text = resp.body_mut().read_to_string()?;
    let parsed: PairingClaimResponse = serde_json::from_str(&text)?;
    Ok(parsed)
}

/// Renews relay tokens over HTTPS with an Ed25519 signature and 16-byte nonce.
pub fn refresh_nvr_tokens(
    service_origin: &str,
    nvr_id: &str,
    keypair: &Ed25519KeyPair,
) -> anyhow::Result<NvrRefreshResponse> {
    let origin = validate_service_origin(service_origin)?;
    let ts = unix_secs();
    let mut nonce = [0u8; 16];
    rand::rng().fill(&mut nonce);
    let nonce_b64 = BASE64.encode(nonce);
    let signature = sign_nvr_refresh(keypair, nvr_id, ts, &nonce);
    let body = NvrRefreshRequest {
        nvr_id,
        ts,
        nonce: nonce_b64,
        signature,
    };
    let endpoint = format!("{origin}/api/v1/relay/nvr/refresh");
    let payload = serde_json::to_vec(&body)?;
    let mut resp = ureq::post(&endpoint)
        .header("content-type", "application/json")
        .send(&payload)?;
    let text = resp.body_mut().read_to_string()?;
    let parsed: NvrRefreshResponse = serde_json::from_str(&text)?;
    Ok(parsed)
}

/// Callbacks supplied by the recorder runtime to admit and drive relayed WebRTC sessions.
pub trait RelaySessionHandler: Send + Sync + 'static {
    fn on_incoming_offer(
        &self,
        session_id: String,
        sdp_offer: String,
        ice_servers: Vec<IceServerConfig>,
        e2e_auth: E2eAuth,
        candidate_tx: std::sync::mpsc::Sender<SignalMessage>,
    ) -> anyhow::Result<String>;
    fn on_remote_candidate(
        &self,
        session_id: &str,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_m_line_index: Option<u16>,
    );
    fn on_remote_ice_end(&self, session_id: &str);
    fn on_session_close(&self, session_id: &str);
    fn active_session_count(&self) -> u32;
}

/// Shared handle used by control commands to inspect status and signal reload/unpair.
#[derive(Clone)]
pub struct RemoteRelayHandle {
    status: Arc<Mutex<RemoteRelayStatusSnapshot>>,
    reload: Arc<AtomicBool>,
}

impl RemoteRelayHandle {
    /// Returns the latest status snapshot without blocking the tunnel thread.
    #[must_use]
    pub fn status_snapshot(&self) -> RemoteRelayStatusSnapshot {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Requests the tunnel thread to reload config/secrets and reconnect.
    pub fn request_reload(&self) {
        self.reload.store(true, Ordering::Release);
    }
}

/// Running single-thread outbound relay service (`keeppeek-relay`).
pub struct RemoteRelayService {
    handle: RemoteRelayHandle,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RemoteRelayService {
    /// Spawns the `keeppeek-relay` OS thread.
    pub fn start(
        settings: Settings,
        signaling_token: Option<Zeroizing<String>>,
        keypair: Option<Arc<Ed25519KeyPair>>,
        public_key_ed25519: String,
        handler: Arc<dyn RelaySessionHandler>,
        shutdown: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let initial_state = if !settings.enabled {
            RemoteRelayTunnelState::Disabled
        } else if !settings.is_paired() {
            RemoteRelayTunnelState::Unpaired
        } else {
            RemoteRelayTunnelState::Connecting
        };
        let status = Arc::new(Mutex::new(RemoteRelayStatusSnapshot {
            state: initial_state,
            paired: settings.is_paired(),
            nvr_id: settings.nvr_id.clone().unwrap_or_default(),
            active_sessions: 0,
            max_sessions: MAX_RELAY_SESSIONS as u32,
            last_connected_at_ms: None,
            last_error_at_ms: None,
            last_error: String::new(),
            reconnect_attempts: 0,
            public_key_ed25519,
        }));
        let reload = Arc::new(AtomicBool::new(false));
        let handle = RemoteRelayHandle {
            status: Arc::clone(&status),
            reload: Arc::clone(&reload),
        };
        let thread_shutdown = Arc::clone(&shutdown);
        let thread = std::thread::Builder::new()
            .name("keeppeek-relay".to_owned())
            .spawn(move || {
                run_relay_loop(
                    settings,
                    signaling_token,
                    keypair,
                    handler,
                    status,
                    reload,
                    thread_shutdown,
                );
            })?;
        Ok(Self {
            handle,
            shutdown,
            thread: Some(thread),
        })
    }

    /// Returns a cloneable status/reload handle.
    #[must_use]
    pub fn handle(&self) -> RemoteRelayHandle {
        self.handle.clone()
    }
}

impl Drop for RemoteRelayService {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_relay_loop(
    settings: Settings,
    mut token: Option<Zeroizing<String>>,
    keypair: Option<Arc<Ed25519KeyPair>>,
    handler: Arc<dyn RelaySessionHandler>,
    status: Arc<Mutex<RemoteRelayStatusSnapshot>>,
    reload: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    let keepalive_secs = settings.clamped_keepalive_secs();
    let dead_link_secs = u64::from(keepalive_secs)
        .saturating_mul(2)
        .saturating_add(15)
        .clamp(80, 90);
    let mut backoff_ms = BACKOFF_INITIAL_MS;

    while !shutdown.load(Ordering::Acquire) {
        if !settings.enabled || !settings.is_paired() {
            std::thread::sleep(Duration::from_millis(500));
            if reload.swap(false, Ordering::AcqRel) {
                break;
            }
            continue;
        }
        let Some(origin) = settings.service_origin.as_deref() else {
            break;
        };
        let Some(nvr_id) = settings.nvr_id.as_deref() else {
            break;
        };
        let Some(bearer) = token.as_ref() else {
            update_status(
                &status,
                RemoteRelayTunnelState::Unpaired,
                Some("missing relay token"),
            );
            break;
        };
        let ws_url_str = format!(
            "{}/api/v1/signal/nvr",
            origin
                .replacen("https://", "wss://", 1)
                .trim_end_matches('/')
        );
        let Ok(ws_url) = Url::parse(&ws_url_str) else {
            update_status(
                &status,
                RemoteRelayTunnelState::Error,
                Some("invalid signaling URL"),
            );
            break;
        };
        update_status(&status, RemoteRelayTunnelState::Connecting, None);
        let close_code = match WsClient::connect_wss(&ws_url, bearer.as_str()) {
            Ok(mut ws) => {
                backoff_ms = BACKOFF_INITIAL_MS;
                mark_connected(&status);
                drive_connected_tunnel(
                    &mut ws,
                    nvr_id,
                    keepalive_secs,
                    Duration::from_secs(dead_link_secs),
                    keypair.as_deref(),
                    handler.as_ref(),
                    &status,
                    &reload,
                    &shutdown,
                )
            }
            Err(err) => {
                record_error(&status, &err.to_string());
                None
            }
        };

        if shutdown.load(Ordering::Acquire) {
            break;
        }
        match close_code {
            Some(CLOSE_TOKEN_EXPIRED) => {
                if let Some(kp) = keypair.as_deref()
                    && let Ok(refreshed) = refresh_nvr_tokens(origin, nvr_id, kp)
                {
                    token = Some(Zeroizing::new(refreshed.signal_token));
                    continue;
                }
            }
            Some(CLOSE_SUBSCRIPTION_INACTIVE) => {
                update_status(
                    &status,
                    RemoteRelayTunnelState::StoppedSubscriptionInactive,
                    Some("subscription inactive"),
                );
                sleep_interruptible(SLOW_PROBE_INTERVAL, &shutdown, &reload);
                continue;
            }
            Some(CLOSE_REVOKED) => {
                update_status(
                    &status,
                    RemoteRelayTunnelState::Revoked,
                    Some("recorder revoked"),
                );
                break;
            }
            _ => {}
        }
        update_status(&status, RemoteRelayTunnelState::BackingOff, None);
        increment_reconnect_attempts(&status);
        let jitter: u64 = rand::rng().random_range(0..=backoff_ms / 4);
        sleep_interruptible(
            Duration::from_millis(backoff_ms.saturating_add(jitter)),
            &shutdown,
            &reload,
        );
        backoff_ms = (backoff_ms.saturating_mul(2)).min(BACKOFF_MAX_MS);
    }
}

#[allow(clippy::too_many_arguments)]
fn drive_connected_tunnel(
    ws: &mut WsClient,
    nvr_id: &str,
    keepalive_secs: u32,
    dead_link_timeout: Duration,
    keypair: Option<&Ed25519KeyPair>,
    handler: &dyn RelaySessionHandler,
    status: &Arc<Mutex<RemoteRelayStatusSnapshot>>,
    reload: &AtomicBool,
    shutdown: &AtomicBool,
) -> Option<u16> {
    let hello = SignalMessage::Hello {
        v: PROTOCOL_VERSION,
        role: "nvr".to_owned(),
        nvr_id: Some(nvr_id.to_owned()),
        server_time: unix_secs(),
        heartbeat_secs: Some(keepalive_secs.clamp(30, 45).max(DEFAULT_KEEPALIVE_SECS - 5)),
    };
    if let Ok(json) = hello.encode_json() {
        let _ = ws.send_text(&json);
    }
    let (out_tx, out_rx) = std::sync::mpsc::channel::<SignalMessage>();
    let ping_interval = Duration::from_secs(u64::from(keepalive_secs));
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut ping_seq = 0u64;

    while !shutdown.load(Ordering::Acquire) && !reload.load(Ordering::Acquire) {
        while let Ok(msg) = out_rx.try_recv() {
            if let Ok(json) = msg.encode_json()
                && ws.send_text(&json).is_err()
            {
                return None;
            }
        }
        let now = Instant::now();
        if now.saturating_duration_since(last_rx) >= dead_link_timeout {
            record_error(status, "relay heartbeat timeout");
            return None;
        }
        if now.saturating_duration_since(last_ping) >= ping_interval {
            last_ping = now;
            let _ = ws.send_ping(b"kp");
            ping_seq = ping_seq.saturating_add(1);
            let app_ping = SignalMessage::Ping {
                v: PROTOCOL_VERSION,
                seq: ping_seq,
            };
            if let Ok(json) = app_ping.encode_json() {
                let _ = ws.send_text(&json);
            }
        }
        if let Ok(mut guard) = status.lock() {
            guard.active_sessions = handler.active_session_count();
        }
        match ws.read_event() {
            Ok(Some(WsEvent::Text(text))) => {
                last_rx = Instant::now();
                if let Ok(msg) = SignalMessage::decode_json(&text) {
                    handle_signal_message(ws, nvr_id, keypair, handler, &out_tx, msg);
                }
            }
            Ok(Some(WsEvent::Ping(payload))) => {
                last_rx = Instant::now();
                let _ = ws.send_pong(&payload);
            }
            Ok(Some(WsEvent::Pong(_))) => {
                last_rx = Instant::now();
            }
            Ok(Some(WsEvent::Close { code, .. })) => return Some(code),
            Ok(None) => {}
            Err(err) => {
                record_error(status, &err.to_string());
                return None;
            }
        }
    }
    None
}

fn handle_signal_message(
    ws: &mut WsClient,
    nvr_id: &str,
    keypair: Option<&Ed25519KeyPair>,
    handler: &dyn RelaySessionHandler,
    out_tx: &std::sync::mpsc::Sender<SignalMessage>,
    msg: SignalMessage,
) {
    match msg {
        SignalMessage::Ping { seq, .. } => {
            let pong = SignalMessage::Pong {
                v: PROTOCOL_VERSION,
                seq,
            };
            if let Ok(json) = pong.encode_json() {
                let _ = ws.send_text(&json);
            }
        }
        SignalMessage::SessionIncoming {
            session_id,
            sdp_offer,
            ice_servers,
            e2e_auth,
            ..
        } => {
            let Some(kp) = keypair else {
                send_session_error(ws, &session_id, "unavailable", "recorder key missing");
                return;
            };
            match handler.on_incoming_offer(
                session_id.clone(),
                sdp_offer,
                ice_servers,
                e2e_auth,
                out_tx.clone(),
            ) {
                Ok(sdp_answer) => {
                    let nvr_sig = sign_answer(kp, nvr_id, &session_id, &sdp_answer);
                    let resp = SignalMessage::SdpAnswer {
                        v: PROTOCOL_VERSION,
                        session_id,
                        sdp_answer,
                        nvr_sig,
                    };
                    if let Ok(json) = resp.encode_json() {
                        let _ = ws.send_text(&json);
                    }
                }
                Err(err) => send_session_error(ws, &session_id, "rejected", &err.to_string()),
            }
        }
        SignalMessage::IceCandidate {
            session_id,
            candidate,
            sdp_mid,
            sdp_mline_index,
            ..
        } => handler.on_remote_candidate(
            &session_id,
            &candidate,
            sdp_mid.as_deref(),
            sdp_mline_index,
        ),
        SignalMessage::IceEnd { session_id, .. } => handler.on_remote_ice_end(&session_id),
        SignalMessage::SessionClose { session_id, .. } => handler.on_session_close(&session_id),
        _ => {}
    }
}

fn send_session_error(ws: &mut WsClient, session_id: &str, code: &str, message: &str) {
    let err = SignalMessage::SessionError {
        v: PROTOCOL_VERSION,
        session_id: Some(session_id.to_owned()),
        code: code.to_owned(),
        message: Some(message.to_owned()),
    };
    if let Ok(json) = err.encode_json() {
        let _ = ws.send_text(&json);
    }
}

fn sleep_interruptible(total: Duration, shutdown: &AtomicBool, reload: &AtomicBool) {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if shutdown.load(Ordering::Acquire) || reload.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn update_status(
    status: &Arc<Mutex<RemoteRelayStatusSnapshot>>,
    state: RemoteRelayTunnelState,
    error: Option<&str>,
) {
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.state = state;
    if let Some(msg) = error {
        guard.last_error = msg.to_owned();
        guard.last_error_at_ms = Some(unix_ms());
    }
}

fn mark_connected(status: &Arc<Mutex<RemoteRelayStatusSnapshot>>) {
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.state = RemoteRelayTunnelState::Connected;
    guard.last_connected_at_ms = Some(unix_ms());
    guard.last_error.clear();
}

fn record_error(status: &Arc<Mutex<RemoteRelayStatusSnapshot>>, message: &str) {
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.state = RemoteRelayTunnelState::Error;
    guard.last_error = message.to_owned();
    guard.last_error_at_ms = Some(unix_ms());
}

fn increment_reconnect_attempts(status: &Arc<Mutex<RemoteRelayStatusSnapshot>>) {
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.reconnect_attempts = guard.reconnect_attempts.saturating_add(1);
}

fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
