//! Outbound `wss://` relay tunnel thread (`keeppeek-relay`) and HTTPS pairing/refresh helpers.

use super::MAX_RELAY_SESSIONS;
use super::protocol::{
    CLOSE_REVOKED, CLOSE_SUBSCRIPTION_INACTIVE, CLOSE_TOKEN_EXPIRED, E2eAuth, IceServerConfig,
    PROTOCOL_VERSION, SDP_ENCODING_GZIP_BASE64, SignalMessage, decode_sdp, encode_sdp_gzip_base64,
};
use super::security::{
    encrypt_relay_previews, normalize_pairing_code, sign_answer, sign_nvr_refresh, sign_pair_claim,
};
use super::ws::{WsClient, WsEvent};
use crate::config::remote_relay::{
    DEFAULT_KEEPALIVE_SECS, Settings, effective_service_origin, is_test_loopback_origin_active,
    parse_test_loopback_origin, validate_service_origin,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::SigningKey as Ed25519KeyPair;
use keeppeek_ice_client::{
    StunDiscoveryClient, StunDiscoveryState, TcpFrame, TcpFramer, TurnClient, TurnConfig,
    TurnInputResult, TurnState, TurnTransport,
};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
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

fn relay_https_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn validate_relay_request_origin(origin: &str) -> anyhow::Result<String> {
    if is_test_loopback_origin_active()
        && let Some(loopback) = parse_test_loopback_origin(origin)
    {
        return Ok(loopback);
    }
    validate_service_origin(origin)
}

/// Claims a short-lived single-use pairing code over HTTPS using an Ed25519 signature.
pub fn claim_pairing_code(
    service_origin: &str,
    code: &str,
    nvr_id: &str,
    nvr_pubkey_ed25519: &str,
    keypair: &Ed25519KeyPair,
) -> anyhow::Result<PairingClaimResponse> {
    let origin = validate_relay_request_origin(service_origin)?;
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
    let mut resp = relay_https_agent()
        .post(&endpoint)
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
    let origin = validate_relay_request_origin(service_origin)?;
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
    let mut resp = relay_https_agent()
        .post(&endpoint)
        .header("content-type", "application/json")
        .send(&payload)?;
    let text = resp.body_mut().read_to_string()?;
    let parsed: NvrRefreshResponse = serde_json::from_str(&text)?;
    Ok(parsed)
}

/// Optional verified ephemeral preview key and serialized preview JSON returned with an answer.
pub type RelayPreviewPayload = Option<([u8; 32], Vec<u8>)>;

/// Callbacks supplied by the recorder runtime to admit and drive relayed WebRTC sessions.
pub trait RelaySessionHandler: Send + Sync + 'static {
    #[allow(clippy::too_many_arguments)]
    fn on_incoming_offer(
        &self,
        session_id: String,
        sdp_offer: String,
        ice_servers: Vec<IceServerConfig>,
        e2e_auth: E2eAuth,
        preview_x25519_pub: Option<String>,
        preview_key_sig: Option<String>,
        candidate_tx: std::sync::mpsc::Sender<SignalMessage>,
    ) -> anyhow::Result<(String, RelayPreviewPayload)>;
    fn on_remote_candidate(
        &self,
        session_id: &str,
        candidate: &str,
        sdp_mid: Option<&str>,
        sdp_m_line_index: Option<u16>,
    );
    fn on_remote_ice_end(&self, session_id: &str);
    fn on_session_close(&self, session_id: &str, reason: Option<&str>);
    fn active_session_count(&self) -> u32;
}

/// Runtime configuration snapshot loaded on startup and live reload.
#[derive(Clone)]
pub struct RemoteRelayRuntimeConfig {
    pub settings: Settings,
    pub signaling_token: Option<Zeroizing<String>>,
    pub keypair: Option<Arc<Ed25519KeyPair>>,
    pub public_key_ed25519: String,
}

impl std::fmt::Debug for RemoteRelayRuntimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRelayRuntimeConfig")
            .field("settings", &self.settings)
            .field(
                "signaling_token_configured",
                &self.signaling_token.is_some(),
            )
            .field("keypair_configured", &self.keypair.is_some())
            .field(
                "public_key_ed25519_configured",
                &!self.public_key_ed25519.is_empty(),
            )
            .finish()
    }
}

/// Shared handle used by control commands to inspect status and signal reload/unpair.
#[derive(Clone)]
pub struct RemoteRelayHandle {
    status: Arc<Mutex<RemoteRelayStatusSnapshot>>,
    reload: Arc<AtomicBool>,
    notify: Arc<(Mutex<u64>, Condvar)>,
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
        wake_notify(&self.notify);
    }

    /// Immediately reflects saved settings in status and wakes the tunnel thread.
    pub fn notify_config_changed(&self, settings: &Settings, public_key_ed25519: Option<String>) {
        let mut guard = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.paired = settings.is_paired();
        guard.nvr_id = settings.nvr_id.clone().unwrap_or_default();
        guard.state = initial_tunnel_state(settings);
        guard.last_error.clear();
        guard.reconnect_attempts = 0;
        if let Some(pubkey) = public_key_ed25519 {
            guard.public_key_ed25519 = pubkey;
        }
        drop(guard);
        self.request_reload();
    }
}

/// Running single-thread outbound relay service (`keeppeek-relay`).
pub struct RemoteRelayService {
    handle: RemoteRelayHandle,
    shutdown: Arc<AtomicBool>,
    notify: Arc<(Mutex<u64>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl RemoteRelayService {
    /// Spawns the `keeppeek-relay` OS thread.
    pub fn start(
        initial: RemoteRelayRuntimeConfig,
        reload_config: Box<dyn Fn() -> anyhow::Result<RemoteRelayRuntimeConfig> + Send>,
        handler: Arc<dyn RelaySessionHandler>,
        shutdown: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let status = Arc::new(Mutex::new(RemoteRelayStatusSnapshot {
            state: initial_tunnel_state(&initial.settings),
            paired: initial.settings.is_paired(),
            nvr_id: initial.settings.nvr_id.clone().unwrap_or_default(),
            active_sessions: 0,
            max_sessions: MAX_RELAY_SESSIONS as u32,
            last_connected_at_ms: None,
            last_error_at_ms: None,
            last_error: String::new(),
            reconnect_attempts: 0,
            public_key_ed25519: initial.public_key_ed25519.clone(),
        }));
        let reload = Arc::new(AtomicBool::new(false));
        let notify = Arc::new((Mutex::new(0u64), Condvar::new()));
        let handle = RemoteRelayHandle {
            status: Arc::clone(&status),
            reload: Arc::clone(&reload),
            notify: Arc::clone(&notify),
        };
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_notify = Arc::clone(&notify);
        let thread = std::thread::Builder::new()
            .name("keeppeek-relay".to_owned())
            .spawn(move || {
                run_relay_loop(
                    initial,
                    reload_config,
                    handler,
                    status,
                    reload,
                    thread_notify,
                    thread_shutdown,
                );
            })?;
        Ok(Self {
            handle,
            shutdown,
            notify,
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
        wake_notify(&self.notify);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

const fn initial_tunnel_state(settings: &Settings) -> RemoteRelayTunnelState {
    if !settings.enabled {
        RemoteRelayTunnelState::Disabled
    } else if !settings.is_paired() {
        RemoteRelayTunnelState::Unpaired
    } else {
        RemoteRelayTunnelState::Connecting
    }
}

fn wake_notify(notify: &(Mutex<u64>, Condvar)) {
    let (lock, cvar) = notify;
    let mut generation = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *generation = generation.wrapping_add(1);
    cvar.notify_all();
}

fn wait_until_woken(
    notify: &(Mutex<u64>, Condvar),
    shutdown: &AtomicBool,
    reload: &AtomicBool,
    timeout: Option<Duration>,
) {
    let deadline = timeout.map(|dur| Instant::now() + dur);
    let (lock, cvar) = notify;
    let mut generation = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !shutdown.load(Ordering::Acquire) && !reload.load(Ordering::Acquire) {
        let observed = *generation;
        let result = if let Some(limit) = deadline {
            let remaining = limit.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            cvar.wait_timeout(generation, remaining)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|e| e.into_inner().0)
        } else {
            cvar.wait(generation)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        generation = result;
        if *generation != observed {
            continue;
        }
    }
}

fn apply_reloaded_config(
    next: RemoteRelayRuntimeConfig,
    runtime: &mut RemoteRelayRuntimeConfig,
    status: &Arc<Mutex<RemoteRelayStatusSnapshot>>,
) -> (u32, u64, u64) {
    let keepalive_secs = next.settings.clamped_keepalive_secs();
    let dead_link_secs = u64::from(keepalive_secs)
        .saturating_mul(2)
        .saturating_add(15)
        .clamp(80, 90);
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.paired = next.settings.is_paired();
    guard.nvr_id = next.settings.nvr_id.clone().unwrap_or_default();
    guard.public_key_ed25519 = next.public_key_ed25519.clone();
    guard.state = initial_tunnel_state(&next.settings);
    guard.last_error.clear();
    guard.reconnect_attempts = 0;
    drop(guard);
    *runtime = next;
    (keepalive_secs, dead_link_secs, BACKOFF_INITIAL_MS)
}

fn run_relay_loop(
    mut runtime: RemoteRelayRuntimeConfig,
    reload_config: Box<dyn Fn() -> anyhow::Result<RemoteRelayRuntimeConfig> + Send>,
    handler: Arc<dyn RelaySessionHandler>,
    status: Arc<Mutex<RemoteRelayStatusSnapshot>>,
    reload: Arc<AtomicBool>,
    notify: Arc<(Mutex<u64>, Condvar)>,
    shutdown: Arc<AtomicBool>,
) {
    let mut keepalive_secs = runtime.settings.clamped_keepalive_secs();
    let mut dead_link_secs = u64::from(keepalive_secs)
        .saturating_mul(2)
        .saturating_add(15)
        .clamp(80, 90);
    let mut backoff_ms = BACKOFF_INITIAL_MS;

    while !shutdown.load(Ordering::Acquire) {
        if reload.swap(false, Ordering::AcqRel) {
            match reload_config() {
                Ok(next) => {
                    (keepalive_secs, dead_link_secs, backoff_ms) =
                        apply_reloaded_config(next, &mut runtime, &status);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "remote relay config reload failed");
                    record_error(&status, &format!("config reload failed: {err}"));
                    wait_until_woken(
                        &notify,
                        &shutdown,
                        &reload,
                        Some(Duration::from_millis(backoff_ms)),
                    );
                    backoff_ms = (backoff_ms.saturating_mul(2)).min(BACKOFF_MAX_MS);
                    continue;
                }
            }
        }
        if !runtime.settings.enabled {
            clear_state_without_error(&status, RemoteRelayTunnelState::Disabled);
            wait_until_woken(&notify, &shutdown, &reload, None);
            continue;
        }
        if !runtime.settings.is_paired() {
            clear_state_without_error(&status, RemoteRelayTunnelState::Unpaired);
            wait_until_woken(&notify, &shutdown, &reload, None);
            continue;
        }
        let origin = effective_service_origin();
        let is_loopback_http = origin.starts_with("http://");
        let Some(nvr_id) = runtime.settings.nvr_id.as_deref() else {
            clear_state_without_error(&status, RemoteRelayTunnelState::Unpaired);
            wait_until_woken(&notify, &shutdown, &reload, None);
            continue;
        };
        let Some(bearer) = runtime.signaling_token.as_ref() else {
            update_status(
                &status,
                RemoteRelayTunnelState::Unpaired,
                Some("missing relay token"),
            );
            wait_until_woken(&notify, &shutdown, &reload, None);
            continue;
        };
        let ws_origin = if is_loopback_http {
            origin.replacen("http://", "ws://", 1)
        } else {
            origin.replacen("https://", "wss://", 1)
        };
        let ws_url_str = format!("{}/api/v1/signal/nvr", ws_origin.trim_end_matches('/'));
        let Ok(ws_url) = Url::parse(&ws_url_str) else {
            update_status(
                &status,
                RemoteRelayTunnelState::Error,
                Some("invalid signaling URL"),
            );
            wait_until_woken(&notify, &shutdown, &reload, None);
            continue;
        };
        update_status(&status, RemoteRelayTunnelState::Connecting, None);
        let connect_result = if is_loopback_http {
            WsClient::connect_plain_loopback(&ws_url, bearer.as_str())
        } else {
            WsClient::connect_wss(&ws_url, bearer.as_str())
        };
        let close_code = match connect_result {
            Ok(mut ws) => {
                backoff_ms = BACKOFF_INITIAL_MS;
                mark_connected(&status);
                tracing::info!(nvr_id, "remote relay signaling tunnel connected");
                let code = drive_connected_tunnel(
                    &mut ws,
                    nvr_id,
                    keepalive_secs,
                    Duration::from_secs(dead_link_secs),
                    runtime.keypair.as_deref(),
                    handler.as_ref(),
                    &status,
                    &reload,
                    &shutdown,
                );
                tracing::warn!(nvr_id, close_code = ?code, "remote relay signaling tunnel closed");
                code
            }
            Err(err) => {
                tracing::warn!(nvr_id, error = %err, "remote relay signaling connect failed");
                record_error(&status, &err.to_string());
                None
            }
        };

        if shutdown.load(Ordering::Acquire) || reload.load(Ordering::Acquire) {
            continue;
        }
        match close_code {
            Some(CLOSE_TOKEN_EXPIRED) => {
                if let Some(kp) = runtime.keypair.as_deref()
                    && let Ok(refreshed) = refresh_nvr_tokens(&origin, nvr_id, kp)
                {
                    runtime.signaling_token = Some(Zeroizing::new(refreshed.signal_token));
                    continue;
                }
            }
            Some(CLOSE_SUBSCRIPTION_INACTIVE) => {
                update_status(
                    &status,
                    RemoteRelayTunnelState::StoppedSubscriptionInactive,
                    Some("subscription inactive"),
                );
                wait_until_woken(&notify, &shutdown, &reload, Some(SLOW_PROBE_INTERVAL));
                continue;
            }
            Some(CLOSE_REVOKED) => {
                update_status(
                    &status,
                    RemoteRelayTunnelState::Revoked,
                    Some("recorder revoked"),
                );
                wait_until_woken(&notify, &shutdown, &reload, None);
                continue;
            }
            _ => {}
        }
        update_status(&status, RemoteRelayTunnelState::BackingOff, None);
        increment_reconnect_attempts(&status);
        let jitter: u64 = rand::rng().random_range(0..=backoff_ms / 4);
        wait_until_woken(
            &notify,
            &shutdown,
            &reload,
            Some(Duration::from_millis(backoff_ms.saturating_add(jitter))),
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
            sdp_encoding,
            ice_servers,
            e2e_auth,
            preview_x25519_pub,
            preview_key_sig,
            ..
        } => {
            let Some(kp) = keypair else {
                send_session_error(ws, &session_id, "unavailable", "recorder key missing");
                return;
            };
            let plain_offer = match decode_sdp(&sdp_offer, sdp_encoding.as_deref()) {
                Ok(sdp) => sdp,
                Err(err) => {
                    send_session_error(ws, &session_id, "invalid_sdp", &err.to_string());
                    return;
                }
            };
            match handler.on_incoming_offer(
                session_id.clone(),
                plain_offer,
                ice_servers,
                e2e_auth,
                preview_x25519_pub,
                preview_key_sig,
                out_tx.clone(),
            ) {
                Ok((plain_answer, preview_payload)) => {
                    // Sign the plain UTF-8 SDP before gzip+base64 wire encoding.
                    let nvr_sig = sign_answer(kp, nvr_id, &session_id, &plain_answer);
                    let encrypted_previews =
                        preview_payload.and_then(|(app_x25519_pub, previews_json)| {
                            encrypt_relay_previews(
                                kp,
                                nvr_id,
                                &session_id,
                                &app_x25519_pub,
                                &previews_json,
                            )
                            .ok()
                        });
                    let encoded_answer = match encode_sdp_gzip_base64(&plain_answer) {
                        Ok(encoded) => encoded,
                        Err(err) => {
                            send_session_error(ws, &session_id, "answer_encode", &err.to_string());
                            return;
                        }
                    };
                    let resp = SignalMessage::SdpAnswer {
                        v: PROTOCOL_VERSION,
                        session_id,
                        sdp_answer: encoded_answer,
                        sdp_encoding: Some(SDP_ENCODING_GZIP_BASE64.to_owned()),
                        nvr_sig,
                        encrypted_previews,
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
        SignalMessage::SessionClose {
            session_id, reason, ..
        } => handler.on_session_close(&session_id, reason.as_deref()),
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

fn clear_state_without_error(
    status: &Arc<Mutex<RemoteRelayStatusSnapshot>>,
    state: RemoteRelayTunnelState,
) {
    let mut guard = status
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.state = state;
    guard.last_error.clear();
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

/// Maximum allowed lifetime (10 minutes) for ephemeral TURN credentials.
pub const MAX_TURN_CREDENTIAL_TTL_SECS: i64 = 600;
const TURN_PROBE_LEG_TIMEOUT: Duration = Duration::from_secs(3);
const TURN_PROBE_PING_PAYLOAD: &[u8] = b"KP-TURN-DEBUG-PING";

/// Outcome for one leg of [`run_turn_probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnProbeLegStatus {
    Pass,
    Fail,
    Skipped,
}

/// Single diagnostic step result inside [`TurnProbeReport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnProbeLeg {
    pub leg: String,
    pub status: TurnProbeLegStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    pub detail: String,
}

/// Structured 5-leg report produced by [`run_turn_probe`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnProbeReport {
    pub ok: bool,
    pub service_origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_ttl_secs: Option<i64>,
    pub quota_limited: bool,
    pub legs: Vec<TurnProbeLeg>,
}

#[derive(Clone, Debug, Deserialize)]
struct IceCredentialsPayload {
    ice_servers: Vec<IceServerConfig>,
    expires_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedIceUri {
    host: String,
    port: u16,
    is_tcp: bool,
}

fn parse_ice_uri(raw: &str, expected_scheme: &str) -> Option<ParsedIceUri> {
    let trimmed = raw.trim();
    let prefix = format!("{expected_scheme}:");
    let rest = trimmed.strip_prefix(&prefix)?;
    let (host_port, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
        let (addr, remainder) = after_open.split_once(']')?;
        let port = remainder
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(3478);
        (addr.to_owned(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        let port = p.parse::<u16>().ok()?;
        (h.to_owned(), port)
    } else {
        (host_port.to_owned(), 3478)
    };
    if host.is_empty() {
        return None;
    }
    let is_tcp = query
        .split('&')
        .any(|kv| kv.eq_ignore_ascii_case("transport=tcp"));
    Some(ParsedIceUri { host, port, is_tcp })
}

fn resolve_first_addr(host: &str, port: u16) -> anyhow::Result<SocketAddr> {
    (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| anyhow::anyhow!("no addresses resolved for {host}:{port}"))
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn drain_udp_turn(sock: &UdpSocket, client: &mut TurnClient) {
    while let Some(out) = client.poll_output() {
        let _ = sock.send_to(&out.data, out.destination);
    }
}

fn drain_tcp_turn(stream: &mut TcpStream, client: &mut TurnClient) -> std::io::Result<()> {
    while let Some(out) = client.poll_output() {
        stream.write_all(&out.data)?;
    }
    stream.flush()
}

fn probe_stun_udp(
    addr: SocketAddr,
    timeout: Duration,
) -> (TurnProbeLegStatus, Option<u64>, String) {
    let started = Instant::now();
    let bind_addr = if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let sock = match UdpSocket::bind(bind_addr) {
        Ok(s) => s,
        Err(error) => {
            return (
                TurnProbeLegStatus::Fail,
                None,
                format!("UDP bind failed: {error}"),
            );
        }
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut client = StunDiscoveryClient::new(addr, *b"kp-stun-test");
    client.start(Instant::now());
    let deadline = Instant::now() + timeout;
    let mut buf = [0_u8; 2048];
    loop {
        while let Some(out) = client.poll_output() {
            let _ = sock.send_to(&out.data, out.destination);
        }
        match client.state() {
            StunDiscoveryState::Resolved(mapped) => {
                return (
                    TurnProbeLegStatus::Pass,
                    Some(elapsed_ms(started)),
                    format!("Server-reflexive address {mapped}"),
                );
            }
            StunDiscoveryState::Failed => {
                return (
                    TurnProbeLegStatus::Fail,
                    Some(elapsed_ms(started)),
                    "STUN binding failed".to_owned(),
                );
            }
            StunDiscoveryState::Idle | StunDiscoveryState::Pending => {}
        }
        if Instant::now() >= deadline {
            return (
                TurnProbeLegStatus::Fail,
                Some(elapsed_ms(started)),
                format!("STUN binding timed out against {addr}"),
            );
        }
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            client.handle_packet(&buf[..n]);
        }
        client.handle_timeout(Instant::now());
    }
}

fn probe_turn_udp(
    addr: SocketAddr,
    username: &str,
    password: &str,
    timeout: Duration,
) -> (TurnProbeLegStatus, Option<u64>, String) {
    let started = Instant::now();
    let bind_addr = if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let sock = match UdpSocket::bind(bind_addr) {
        Ok(s) => s,
        Err(error) => {
            return (
                TurnProbeLegStatus::Fail,
                None,
                format!("UDP bind failed: {error}"),
            );
        }
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
    let mut client = TurnClient::new(
        TurnConfig {
            server_addr: addr,
            transport: TurnTransport::Udp,
            username: username.to_owned(),
            password: password.to_owned(),
            allow_sha256: false,
        },
        [0x4B, 0x50, 0x11, 0x01],
    );
    client.start(Instant::now());
    let deadline = Instant::now() + timeout;
    let mut buf = [0_u8; 2048];
    let mut allocated: Option<(SocketAddr, u64)> = None;
    loop {
        drain_udp_turn(&sock, &mut client);
        if Instant::now() >= deadline {
            return allocated.map_or_else(
                || {
                    (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("TURN UDP allocation timed out against {addr}"),
                    )
                },
                |(relay, rtt)| {
                    (
                        TurnProbeLegStatus::Pass,
                        Some(rtt),
                        format!("Allocated {relay} (Refresh(0) teardown sent)"),
                    )
                },
            );
        }
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            match client.handle_packet(Instant::now(), &buf[..n]) {
                TurnInputResult::Allocated { relay_addr, .. } => {
                    allocated = Some((relay_addr, elapsed_ms(started)));
                    client.close(Instant::now());
                    drain_udp_turn(&sock, &mut client);
                }
                TurnInputResult::Closed => {
                    return allocated.map_or_else(
                        || {
                            (
                                TurnProbeLegStatus::Fail,
                                Some(elapsed_ms(started)),
                                "TURN UDP closed before allocation".to_owned(),
                            )
                        },
                        |(relay, rtt)| {
                            (
                                TurnProbeLegStatus::Pass,
                                Some(rtt),
                                format!("Allocated {relay} and closed via Refresh(0)"),
                            )
                        },
                    );
                }
                TurnInputResult::Failed(error) => {
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        error.to_string(),
                    );
                }
                _ => {}
            }
        }
        client.handle_timeout(Instant::now());
    }
}

fn probe_turn_tcp(
    addr: SocketAddr,
    username: &str,
    password: &str,
    timeout: Duration,
) -> (TurnProbeLegStatus, Option<u64>, String) {
    let started = Instant::now();
    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(error) => {
            return (
                TurnProbeLegStatus::Fail,
                Some(elapsed_ms(started)),
                format!("TCP connect failed: {error}"),
            );
        }
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut client = TurnClient::new(
        TurnConfig {
            server_addr: addr,
            transport: TurnTransport::Tcp,
            username: username.to_owned(),
            password: password.to_owned(),
            allow_sha256: false,
        },
        [0x4B, 0x50, 0x12, 0x01],
    );
    let mut framer = TcpFramer::new();
    client.start(Instant::now());
    let deadline = Instant::now() + timeout;
    let mut buf = [0_u8; 4096];
    let mut allocated: Option<(SocketAddr, u64)> = None;
    loop {
        if let Err(error) = drain_tcp_turn(&mut stream, &mut client) {
            return (
                TurnProbeLegStatus::Fail,
                Some(elapsed_ms(started)),
                format!("TCP write failed: {error}"),
            );
        }
        if Instant::now() >= deadline {
            return allocated.map_or_else(
                || {
                    (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("TURN TCP allocation timed out against {addr}"),
                    )
                },
                |(relay, rtt)| {
                    (
                        TurnProbeLegStatus::Pass,
                        Some(rtt),
                        format!("TCP_NODELAY allocated {relay} (Refresh(0) teardown sent)"),
                    )
                },
            );
        }
        match stream.read(&mut buf) {
            Ok(0) => {
                return allocated.map_or_else(
                    || {
                        (
                            TurnProbeLegStatus::Fail,
                            Some(elapsed_ms(started)),
                            "TURN TCP peer closed before allocation".to_owned(),
                        )
                    },
                    |(relay, rtt)| {
                        (
                            TurnProbeLegStatus::Pass,
                            Some(rtt),
                            format!("TCP_NODELAY allocated {relay}"),
                        )
                    },
                );
            }
            Ok(n) => {
                if let Err(error) = framer.push(&buf[..n]) {
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        error.to_string(),
                    );
                }
                loop {
                    match framer.next_frame() {
                        Ok(Some(TcpFrame::Stun(bytes))) => {
                            match client.handle_packet(Instant::now(), &bytes) {
                                TurnInputResult::Allocated { relay_addr, .. } => {
                                    allocated = Some((relay_addr, elapsed_ms(started)));
                                    client.close(Instant::now());
                                    let _ = drain_tcp_turn(&mut stream, &mut client);
                                }
                                TurnInputResult::Closed => {
                                    if let Some((relay, rtt)) = allocated {
                                        return (
                                            TurnProbeLegStatus::Pass,
                                            Some(rtt),
                                            format!(
                                                "TCP_NODELAY allocated {relay} and closed via Refresh(0)"
                                            ),
                                        );
                                    }
                                }
                                TurnInputResult::Failed(error) => {
                                    return (
                                        TurnProbeLegStatus::Fail,
                                        Some(elapsed_ms(started)),
                                        error.to_string(),
                                    );
                                }
                                _ => {}
                            }
                        }
                        Ok(Some(TcpFrame::ChannelData { .. })) => {}
                        Ok(None) => break,
                        Err(error) => {
                            return (
                                TurnProbeLegStatus::Fail,
                                Some(elapsed_ms(started)),
                                error.to_string(),
                            );
                        }
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => {
                return (
                    TurnProbeLegStatus::Fail,
                    Some(elapsed_ms(started)),
                    format!("TCP read failed: {error}"),
                );
            }
        }
        client.handle_timeout(Instant::now());
    }
}

fn teardown_udp_pair(
    sock_a: &UdpSocket,
    a: &mut TurnClient,
    sock_b: &UdpSocket,
    b: &mut TurnClient,
) {
    let now = Instant::now();
    a.close(now);
    b.close(now);
    drain_udp_turn(sock_a, a);
    drain_udp_turn(sock_b, b);
    let wait_until = Instant::now() + Duration::from_millis(300);
    let mut buf = [0_u8; 2048];
    while Instant::now() < wait_until
        && (a.state() == TurnState::Closing || b.state() == TurnState::Closing)
    {
        if let Ok((n, _)) = sock_a.recv_from(&mut buf) {
            let _ = a.handle_packet(Instant::now(), &buf[..n]);
        }
        if let Ok((n, _)) = sock_b.recv_from(&mut buf) {
            let _ = b.handle_packet(Instant::now(), &buf[..n]);
        }
    }
}

fn probe_turn_hairpin(
    addr: SocketAddr,
    username: &str,
    password: &str,
    timeout: Duration,
) -> (TurnProbeLegStatus, Option<u64>, String) {
    let started = Instant::now();
    let bind_addr = if addr.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let (Ok(sock_a), Ok(sock_b)) = (UdpSocket::bind(bind_addr), UdpSocket::bind(bind_addr)) else {
        return (
            TurnProbeLegStatus::Fail,
            None,
            "UDP bind failed for hairpin probe".to_owned(),
        );
    };
    let _ = sock_a.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = sock_b.set_read_timeout(Some(Duration::from_millis(80)));
    let mut a = TurnClient::new(
        TurnConfig {
            server_addr: addr,
            transport: TurnTransport::Udp,
            username: username.to_owned(),
            password: password.to_owned(),
            allow_sha256: false,
        },
        [0x4B, 0x50, 0x13, 0x01],
    );
    let mut b = TurnClient::new(
        TurnConfig {
            server_addr: addr,
            transport: TurnTransport::Udp,
            username: username.to_owned(),
            password: password.to_owned(),
            allow_sha256: false,
        },
        [0x4B, 0x50, 0x13, 0x02],
    );
    let now = Instant::now();
    a.start(now);
    b.start(now);
    let deadline = now + timeout;
    let mut buf = [0_u8; 2048];
    let mut peers_ensured = false;
    let mut ping_sent_at: Option<Instant> = None;

    loop {
        drain_udp_turn(&sock_a, &mut a);
        drain_udp_turn(&sock_b, &mut b);
        if let (Some(relay_a), Some(relay_b)) = (a.relay_addr(), b.relay_addr()) {
            let now = Instant::now();
            if !peers_ensured {
                peers_ensured = true;
                if let Err(error) = a.ensure_peer(now, relay_b) {
                    teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("A ensure_peer failed: {error}"),
                    );
                }
                if let Err(error) = b.ensure_peer(now, relay_a) {
                    teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("B ensure_peer failed: {error}"),
                    );
                }
            }
            if ping_sent_at.is_none()
                && a.bound_channel(relay_b).is_some()
                && b.bound_channel(relay_a).is_some()
            {
                if let Err(error) = a.send_to_peer(now, relay_b, TURN_PROBE_PING_PAYLOAD) {
                    teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("hairpin send failed: {error}"),
                    );
                }
                drain_udp_turn(&sock_a, &mut a);
                ping_sent_at = Some(now);
            }
        }
        if Instant::now() >= deadline {
            teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
            return (
                TurnProbeLegStatus::Fail,
                Some(elapsed_ms(started)),
                "TURN hairpin echo timed out".to_owned(),
            );
        }
        if let Ok((n, _)) = sock_a.recv_from(&mut buf)
            && let TurnInputResult::Failed(error) = a.handle_packet(Instant::now(), &buf[..n])
        {
            teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
            return (
                TurnProbeLegStatus::Fail,
                Some(elapsed_ms(started)),
                format!("allocation A failed: {error}"),
            );
        }
        if let Ok((n, _)) = sock_b.recv_from(&mut buf) {
            match b.handle_packet(Instant::now(), &buf[..n]) {
                TurnInputResult::Data { payload, .. } if payload == TURN_PROBE_PING_PAYLOAD => {
                    let rtt = ping_sent_at.map_or_else(|| elapsed_ms(started), elapsed_ms);
                    teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
                    return (
                        TurnProbeLegStatus::Pass,
                        Some(rtt),
                        "Hairpin ChannelData echo succeeded and closed via Refresh(0)".to_owned(),
                    );
                }
                TurnInputResult::Failed(error) => {
                    teardown_udp_pair(&sock_a, &mut a, &sock_b, &mut b);
                    return (
                        TurnProbeLegStatus::Fail,
                        Some(elapsed_ms(started)),
                        format!("allocation B failed: {error}"),
                    );
                }
                _ => {}
            }
        }
        let now = Instant::now();
        a.handle_timeout(now);
        b.handle_timeout(now);
    }
}

fn evaluate_turn_probe(
    service_origin: &str,
    creds: &IceCredentialsPayload,
    now_unix: i64,
    timeout: Duration,
) -> TurnProbeReport {
    let mut legs = Vec::with_capacity(5);
    let ttl = creds.expires_at.saturating_sub(now_unix);
    let ttl_ok = ttl > 0 && ttl <= MAX_TURN_CREDENTIAL_TTL_SECS;

    let mut stun_uri: Option<ParsedIceUri> = None;
    let mut turn_udp_uri: Option<ParsedIceUri> = None;
    let mut turn_tcp_uri: Option<ParsedIceUri> = None;
    let mut turn_auth: Option<(&str, &str)> = None;

    for server in &creds.ice_servers {
        if let (Some(u), Some(p)) = (server.username.as_deref(), server.credential.as_deref())
            && !u.is_empty()
            && !p.is_empty()
            && turn_auth.is_none()
        {
            turn_auth = Some((u, p));
        }
        for uri in &server.urls {
            if stun_uri.is_none()
                && let Some(parsed) = parse_ice_uri(uri, "stun")
            {
                stun_uri = Some(parsed);
            }
            if let Some(parsed) = parse_ice_uri(uri, "turn") {
                if parsed.is_tcp && turn_tcp_uri.is_none() {
                    turn_tcp_uri = Some(parsed);
                } else if !parsed.is_tcp && turn_udp_uri.is_none() {
                    turn_udp_uri = Some(parsed);
                }
            }
        }
    }

    let has_turn = (turn_udp_uri.is_some() || turn_tcp_uri.is_some()) && turn_auth.is_some();
    let quota_limited = !has_turn && stun_uri.is_some();
    let turn_server = turn_udp_uri
        .as_ref()
        .or(turn_tcp_uri.as_ref())
        .or(stun_uri.as_ref())
        .map(|u| format!("{}:{}", u.host, u.port));

    let cred_leg = if !ttl_ok {
        TurnProbeLeg {
            leg: "ice_credentials".to_owned(),
            status: TurnProbeLegStatus::Fail,
            rtt_ms: None,
            detail: format!(
                "Invalid TURN credential TTL {ttl}s (expected 1..={MAX_TURN_CREDENTIAL_TTL_SECS}s)"
            ),
        }
    } else if quota_limited {
        TurnProbeLeg {
            leg: "ice_credentials".to_owned(),
            status: TurnProbeLegStatus::Pass,
            rtt_ms: None,
            detail: "Monthly TURN egress cap reached — STUN-only P2P active".to_owned(),
        }
    } else if !has_turn {
        TurnProbeLeg {
            leg: "ice_credentials".to_owned(),
            status: TurnProbeLegStatus::Fail,
            rtt_ms: None,
            detail: "Relay returned no STUN/TURN servers".to_owned(),
        }
    } else {
        TurnProbeLeg {
            leg: "ice_credentials".to_owned(),
            status: TurnProbeLegStatus::Pass,
            rtt_ms: None,
            detail: format!(
                "Issued valid TURN credentials (TTL {ttl}s <= {MAX_TURN_CREDENTIAL_TTL_SECS}s)"
            ),
        }
    };
    legs.push(cred_leg);

    if let Some(stun) = stun_uri
        .as_ref()
        .or(turn_udp_uri.as_ref())
        .or(turn_tcp_uri.as_ref())
    {
        match resolve_first_addr(&stun.host, stun.port) {
            Ok(addr) => {
                let (status, rtt_ms, detail) = probe_stun_udp(addr, timeout);
                legs.push(TurnProbeLeg {
                    leg: "stun_udp".to_owned(),
                    status,
                    rtt_ms,
                    detail,
                });
            }
            Err(error) => legs.push(TurnProbeLeg {
                leg: "stun_udp".to_owned(),
                status: TurnProbeLegStatus::Fail,
                rtt_ms: None,
                detail: error.to_string(),
            }),
        }
    } else {
        legs.push(TurnProbeLeg {
            leg: "stun_udp".to_owned(),
            status: TurnProbeLegStatus::Skipped,
            rtt_ms: None,
            detail: "No STUN server URI returned".to_owned(),
        });
    }

    if quota_limited || !has_turn || !ttl_ok {
        let reason = if quota_limited {
            "skipped: monthly TURN egress cap reached"
        } else if !ttl_ok {
            "skipped: invalid credential TTL"
        } else {
            "skipped: no TURN credentials returned"
        };
        for leg in ["turn_udp", "turn_tcp", "turn_hairpin_echo"] {
            legs.push(TurnProbeLeg {
                leg: leg.to_owned(),
                status: TurnProbeLegStatus::Skipped,
                rtt_ms: None,
                detail: reason.to_owned(),
            });
        }
    } else if let Some((username, password)) = turn_auth {
        let udp_target = turn_udp_uri.as_ref().or(turn_tcp_uri.as_ref());
        let tcp_target = turn_tcp_uri.as_ref().or(turn_udp_uri.as_ref());
        for (leg, target, is_tcp) in [
            ("turn_udp", udp_target, false),
            ("turn_tcp", tcp_target, true),
        ] {
            match target.map(|u| resolve_first_addr(&u.host, u.port)) {
                Some(Ok(addr)) => {
                    let (status, rtt_ms, detail) = if is_tcp {
                        probe_turn_tcp(addr, username, password, timeout)
                    } else {
                        probe_turn_udp(addr, username, password, timeout)
                    };
                    legs.push(TurnProbeLeg {
                        leg: leg.to_owned(),
                        status,
                        rtt_ms,
                        detail,
                    });
                }
                Some(Err(error)) => legs.push(TurnProbeLeg {
                    leg: leg.to_owned(),
                    status: TurnProbeLegStatus::Fail,
                    rtt_ms: None,
                    detail: error.to_string(),
                }),
                None => legs.push(TurnProbeLeg {
                    leg: leg.to_owned(),
                    status: TurnProbeLegStatus::Skipped,
                    rtt_ms: None,
                    detail: "No TURN URI returned".to_owned(),
                }),
            }
        }
        match udp_target.map(|u| resolve_first_addr(&u.host, u.port)) {
            Some(Ok(addr)) => {
                let (status, rtt_ms, detail) =
                    probe_turn_hairpin(addr, username, password, timeout);
                legs.push(TurnProbeLeg {
                    leg: "turn_hairpin_echo".to_owned(),
                    status,
                    rtt_ms,
                    detail,
                });
            }
            Some(Err(error)) => legs.push(TurnProbeLeg {
                leg: "turn_hairpin_echo".to_owned(),
                status: TurnProbeLegStatus::Fail,
                rtt_ms: None,
                detail: error.to_string(),
            }),
            None => legs.push(TurnProbeLeg {
                leg: "turn_hairpin_echo".to_owned(),
                status: TurnProbeLegStatus::Skipped,
                rtt_ms: None,
                detail: "No TURN UDP URI for hairpin echo".to_owned(),
            }),
        }
    }

    let ok = legs.iter().all(|l| l.status != TurnProbeLegStatus::Fail);
    TurnProbeReport {
        ok,
        service_origin: service_origin.to_owned(),
        turn_server,
        token_ttl_secs: Some(ttl),
        quota_limited,
        legs,
    }
}

/// Runs a 5-leg STUN/TURN diagnostic probe using `POST /api/v1/signal/ice-credentials`.
pub fn run_turn_probe(service_origin: &str, bearer_jwt: &str) -> anyhow::Result<TurnProbeReport> {
    let origin = validate_service_origin(service_origin)?;
    let endpoint = format!("{origin}/api/v1/signal/ice-credentials");
    let mut resp = relay_https_agent()
        .post(&endpoint)
        .header("accept", "application/json")
        .header("authorization", &format!("Bearer {}", bearer_jwt.trim()))
        .send_empty()?;
    let text = resp.body_mut().read_to_string()?;
    let creds: IceCredentialsPayload = serde_json::from_str(&text)?;
    Ok(evaluate_turn_probe(
        &origin,
        &creds,
        unix_secs(),
        TURN_PROBE_LEG_TIMEOUT,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_probe_validates_ttl_and_quota_mode() {
        let over_ttl = IceCredentialsPayload {
            ice_servers: vec![IceServerConfig {
                urls: vec!["turn:127.0.0.1:1?transport=udp".to_owned()],
                username: Some("u".to_owned()),
                credential: Some("p".to_owned()),
            }],
            expires_at: 1_000 + 601,
        };
        let bad = evaluate_turn_probe(
            "https://keeppeek.app",
            &over_ttl,
            1_000,
            Duration::from_millis(200),
        );
        assert!(!bad.ok);
        assert_eq!(bad.legs[0].status, TurnProbeLegStatus::Fail);

        let quota = IceCredentialsPayload {
            ice_servers: vec![IceServerConfig {
                urls: vec!["stun:127.0.0.1:1".to_owned()],
                username: None,
                credential: None,
            }],
            expires_at: 1_000 + 600,
        };
        let report = evaluate_turn_probe(
            "https://keeppeek.app",
            &quota,
            1_000,
            Duration::from_millis(200),
        );
        assert!(report.quota_limited);
        assert_eq!(report.legs[0].status, TurnProbeLegStatus::Pass);
        assert_eq!(report.legs[2].status, TurnProbeLegStatus::Skipped);
    }

    #[test]
    fn relay_https_agent_enables_native_tls_provider() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);
        let url = format!("https://127.0.0.1:{port}/api/v1/relay/pairing/claim");
        let err = relay_https_agent()
            .post(&url)
            .send_empty()
            .expect_err("closed localhost port must fail");
        assert!(
            matches!(err, ureq::Error::Io(_)),
            "expected TCP connection error with NativeTls enabled, got {err:?}"
        );
    }

    struct NoopHandler;

    impl RelaySessionHandler for NoopHandler {
        fn on_incoming_offer(
            &self,
            _session_id: String,
            _sdp_offer: String,
            _ice_servers: Vec<IceServerConfig>,
            _e2e_auth: E2eAuth,
            _preview_x25519_pub: Option<String>,
            _preview_key_sig: Option<String>,
            _candidate_tx: std::sync::mpsc::Sender<SignalMessage>,
        ) -> anyhow::Result<(String, RelayPreviewPayload)> {
            anyhow::bail!("unused")
        }

        fn on_remote_candidate(
            &self,
            _session_id: &str,
            _candidate: &str,
            _sdp_mid: Option<&str>,
            _sdp_m_line_index: Option<u16>,
        ) {
        }

        fn on_remote_ice_end(&self, _session_id: &str) {}

        fn on_session_close(&self, _session_id: &str, _reason: Option<&str>) {}

        fn active_session_count(&self) -> u32 {
            0
        }
    }

    #[test]
    fn handle_signal_message_decodes_gzip_offer_signs_plain_answer_and_forwards_close_reason() {
        use ed25519_dalek::{Signature, Verifier as _};
        use sha2::{Digest as _, Sha256};
        use std::net::TcpListener;

        struct RecordingHandler {
            seen_offer: Mutex<Option<String>>,
            seen_close_reason: Mutex<Option<Option<String>>>,
        }

        impl RelaySessionHandler for RecordingHandler {
            fn on_incoming_offer(
                &self,
                _session_id: String,
                sdp_offer: String,
                _ice_servers: Vec<IceServerConfig>,
                _e2e_auth: E2eAuth,
                _preview_x25519_pub: Option<String>,
                _preview_key_sig: Option<String>,
                _candidate_tx: std::sync::mpsc::Sender<SignalMessage>,
            ) -> anyhow::Result<(String, RelayPreviewPayload)> {
                *self.seen_offer.lock().unwrap() = Some(sdp_offer);
                Ok(("v=0\r\na=answer\r\n".to_owned(), None))
            }
            fn on_remote_candidate(
                &self,
                _session_id: &str,
                _candidate: &str,
                _sdp_mid: Option<&str>,
                _sdp_m_line_index: Option<u16>,
            ) {
            }
            fn on_remote_ice_end(&self, _session_id: &str) {}
            fn on_session_close(&self, _session_id: &str, reason: Option<&str>) {
                *self.seen_close_reason.lock().unwrap() = Some(reason.map(str::to_owned));
            }
            fn active_session_count(&self) -> u32 {
                0
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                sock.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            let text = String::from_utf8(req).unwrap();
            let key = text
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim())
                })
                .unwrap();
            let accept = super::super::ws::compute_accept_key(key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).unwrap();
            sock.flush().unwrap();
            // Read one masked client text frame.
            let mut hdr = [0u8; 2];
            sock.read_exact(&mut hdr).unwrap();
            let len = match hdr[1] & 0x7F {
                126 => {
                    let mut ext = [0u8; 2];
                    sock.read_exact(&mut ext).unwrap();
                    usize::from(u16::from_be_bytes(ext))
                }
                n => usize::from(n),
            };
            let mut mask = [0u8; 4];
            sock.read_exact(&mut mask).unwrap();
            let mut payload = vec![0u8; len];
            sock.read_exact(&mut payload).unwrap();
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i & 3];
            }
            tx.send(String::from_utf8(payload).unwrap()).unwrap();
        });

        let url = Url::parse(&format!("ws://{addr}/api/v1/signal/nvr")).unwrap();
        let mut ws = WsClient::connect_plain_for_test(&url, "tok").unwrap();
        let (kp, _, _) = super::super::security::load_or_generate_ed25519_keypair(None).unwrap();
        let handler = RecordingHandler {
            seen_offer: Mutex::new(None),
            seen_close_reason: Mutex::new(None),
        };
        let (out_tx, _) = std::sync::mpsc::channel();
        let plain_offer = "v=0\r\na=offer\r\n".repeat(40);
        let offer_msg = SignalMessage::SessionIncoming {
            v: PROTOCOL_VERSION,
            session_id: "sess-gz".to_owned(),
            sdp_offer: encode_sdp_gzip_base64(&plain_offer).unwrap(),
            sdp_encoding: Some(SDP_ENCODING_GZIP_BASE64.to_owned()),
            ice_servers: Vec::new(),
            expires_at: 1_765_678_900,
            e2e_auth: E2eAuth {
                key_id: "k1".to_owned(),
                ts: 1_765_678_900,
                sig: "c2ln".to_owned(),
            },
            preview_x25519_pub: None,
            preview_key_sig: None,
        };
        handle_signal_message(&mut ws, "nvr-1", Some(&kp), &handler, &out_tx, offer_msg);
        assert_eq!(
            handler.seen_offer.lock().unwrap().as_deref(),
            Some(plain_offer.as_str())
        );

        let wire_answer = rx.recv().unwrap();
        let SignalMessage::SdpAnswer {
            sdp_answer,
            sdp_encoding,
            nvr_sig,
            ..
        } = SignalMessage::decode_json(&wire_answer).unwrap()
        else {
            panic!("expected SdpAnswer");
        };
        assert_eq!(sdp_encoding.as_deref(), Some(SDP_ENCODING_GZIP_BASE64));
        let plain_answer = decode_sdp(&sdp_answer, sdp_encoding.as_deref()).unwrap();
        assert_eq!(plain_answer, "v=0\r\na=answer\r\n");

        let sig_bytes: [u8; 64] = BASE64.decode(nvr_sig).unwrap().try_into().unwrap();
        let mut signed = Vec::new();
        signed.extend_from_slice(super::super::security::RELAY_ANSWER_DOMAIN);
        signed.extend_from_slice(b"nvr-1");
        signed.extend_from_slice(b"sess-gz");
        signed.extend_from_slice(&Sha256::digest(plain_answer.as_bytes()));
        kp.verifying_key()
            .verify(&signed, &Signature::from_bytes(&sig_bytes))
            .unwrap();

        handle_signal_message(
            &mut ws,
            "nvr-1",
            Some(&kp),
            &handler,
            &out_tx,
            SignalMessage::SessionClose {
                v: PROTOCOL_VERSION,
                session_id: "sess-gz".to_owned(),
                reason: Some("connected".to_owned()),
            },
        );
        assert_eq!(
            *handler.seen_close_reason.lock().unwrap(),
            Some(Some("connected".to_owned()))
        );
        server.join().unwrap();
    }

    #[test]
    fn remote_relay_service_starts_unpaired_and_reloads_live_on_notify() {
        use std::sync::atomic::AtomicUsize;

        let initial = RemoteRelayRuntimeConfig {
            settings: Settings::default(),
            signaling_token: None,
            keypair: None,
            public_key_ed25519: String::new(),
        };
        let reloads = Arc::new(AtomicUsize::new(0));
        let reloads_for_cb = Arc::clone(&reloads);
        let reload_fn = Box::new(move || {
            reloads_for_cb.fetch_add(1, Ordering::AcqRel);
            Ok(RemoteRelayRuntimeConfig {
                settings: Settings {
                    enabled: true,
                    nvr_id: Some("nvr-live-1".to_owned()),
                    relay_token: Some("{secret:REMOTE_RELAY_TOKEN}".to_owned()),
                    nvr_ed25519_key: Some("{secret:REMOTE_RELAY_NVR_ED25519_KEY}".to_owned()),
                    ..Settings::default()
                },
                signaling_token: None,
                keypair: None,
                public_key_ed25519: "pub-live".to_owned(),
            })
        });
        let shutdown = Arc::new(AtomicBool::new(false));
        let service =
            RemoteRelayService::start(initial, reload_fn, Arc::new(NoopHandler), shutdown).unwrap();
        let handle = service.handle();

        assert_eq!(
            handle.status_snapshot().state,
            RemoteRelayTunnelState::Disabled
        );
        assert!(!handle.status_snapshot().paired);

        let updated_settings = Settings {
            enabled: true,
            nvr_id: Some("nvr-live-1".to_owned()),
            relay_token: Some("{secret:REMOTE_RELAY_TOKEN}".to_owned()),
            nvr_ed25519_key: Some("{secret:REMOTE_RELAY_NVR_ED25519_KEY}".to_owned()),
            ..Settings::default()
        };
        handle.notify_config_changed(&updated_settings, Some("pub-live".to_owned()));
        let immediate = handle.status_snapshot();
        assert!(immediate.paired);
        assert_eq!(immediate.nvr_id, "nvr-live-1");
        assert_eq!(immediate.public_key_ed25519, "pub-live");

        let deadline = Instant::now() + Duration::from_secs(2);
        while reloads.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reloads.load(Ordering::Acquire) >= 1);

        let drop_start = Instant::now();
        drop(service);
        assert!(drop_start.elapsed() < Duration::from_secs(1));
    }
}
