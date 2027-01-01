//! Optional outbound remote relay signaling (`keeppeek.signal.v1`).
//!
//! Runs at most one background OS thread (`keeppeek-relay`) with no Tokio runtime.
//! Direct HTTP signaling (`POST /create` / `POST /delete`) remains independent.

pub mod client;
pub mod protocol;
pub mod security;
pub mod ws;

pub use client::{
    MAX_TURN_CREDENTIAL_TTL_SECS, PairingClaimResponse, RemoteRelayHandle,
    RemoteRelayRuntimeConfig, RemoteRelayService, RemoteRelayStatusSnapshot,
    RemoteRelayTunnelState, TurnProbeLeg, TurnProbeLegStatus, TurnProbeReport, claim_pairing_code,
    refresh_nvr_tokens, run_turn_probe,
};
pub use protocol::{
    CLOSE_DRAIN, CLOSE_HEARTBEAT_TIMEOUT, CLOSE_PROTOCOL_ERROR, CLOSE_RATE_LIMITED, CLOSE_REVOKED,
    CLOSE_SUBSCRIPTION_INACTIVE, CLOSE_SUPERSEDED, CLOSE_TOKEN_EXPIRED, E2eAuth,
    EncryptedPreviewBundle, IceServerConfig, MAX_CANDIDATE_BYTES, MAX_CANDIDATES_PER_DIRECTION,
    MAX_FRAME_BYTES, MAX_SDP_BYTES, PROTOCOL_VERSION, SIGNAL_SUBPROTOCOL, SignalMessage,
};
pub use security::{
    CredentialRateLimiter, E2E_MAX_CLOCK_SKEW_SECS, NVR_REFRESH_DOMAIN, PAIR_CLAIM_DOMAIN,
    RELAY_ANSWER_DOMAIN, RELAY_OFFER_DOMAIN, RELAY_PREVIEW_AAD_DOMAIN, RELAY_PREVIEW_BUNDLE_DOMAIN,
    RELAY_PREVIEW_HKDF_INFO, RELAY_PREVIEW_KEY_DOMAIN, encrypt_relay_previews,
    load_or_generate_ed25519_keypair, normalize_pairing_code, sign_answer, sign_nvr_refresh,
    sign_pair_claim, validate_turn_uri_ssrf, verify_offer_e2e_auth, verify_preview_x25519_key,
};

/// Maximum concurrent relayed WebRTC sessions permitted on one recorder.
pub const MAX_RELAY_SESSIONS: usize = 32;

/// Selects the recorder ID for pairing, reusing `cloud_notifications.nvr_id` before generating one.
#[must_use]
pub fn resolve_pairing_nvr_id(relay_nvr_id: Option<&str>, cloud_nvr_id: Option<&str>) -> String {
    relay_nvr_id
        .or(cloud_nvr_id)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(|| uuid::Uuid::new_v4().to_string(), ToOwned::to_owned)
}

/// Selects the recorder ID for pairing from a loaded configuration.
#[must_use]
pub fn resolve_pairing_nvr_id_for_config(cfg: &crate::config::Config) -> String {
    resolve_pairing_nvr_id(
        cfg.remote_relay.nvr_id.as_deref(),
        cfg.cloud_notifications.nvr_id.as_deref(),
    )
}

/// Registers a paired mobile Ed25519 public key in the access catalog of `config_path`.
pub fn register_paired_mobile_key_in_config(
    config_path: &std::path::Path,
    paired_nvr_id: &str,
    app_pubkey_ed25519_b64: &str,
) -> anyhow::Result<String> {
    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX);
    let manager = crate::access::AccessManager::open_with_config_update(
        config_path,
        crate::access::AccessKey::unset(),
        std::sync::Arc::new(std::sync::Mutex::new(())),
    )?;
    manager.register_paired_mobile_ed25519_key(paired_nvr_id, app_pubkey_ed25519_b64, now_ms)
}
