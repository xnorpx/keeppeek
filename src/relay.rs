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
    CLOSE_SUBSCRIPTION_INACTIVE, CLOSE_SUPERSEDED, CLOSE_TOKEN_EXPIRED, E2eAuth, IceServerConfig,
    MAX_CANDIDATE_BYTES, MAX_CANDIDATES_PER_DIRECTION, MAX_FRAME_BYTES, MAX_SDP_BYTES,
    PROTOCOL_VERSION, SIGNAL_SUBPROTOCOL, SignalMessage,
};
pub use security::{
    CredentialRateLimiter, E2E_MAX_CLOCK_SKEW_SECS, NVR_REFRESH_DOMAIN, PAIR_CLAIM_DOMAIN,
    RELAY_ANSWER_DOMAIN, RELAY_OFFER_DOMAIN, load_or_generate_ed25519_keypair,
    normalize_pairing_code, sign_answer, sign_nvr_refresh, sign_pair_claim, validate_turn_uri_ssrf,
    verify_offer_e2e_auth,
};

/// Maximum concurrent relayed WebRTC sessions permitted on one recorder.
pub const MAX_RELAY_SESSIONS: usize = 32;
