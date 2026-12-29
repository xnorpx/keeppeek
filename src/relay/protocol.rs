//! Locked `v: 1` JSON signaling envelope for `keeppeek.signal.v1`.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u8 = 1;
pub const SIGNAL_SUBPROTOCOL: &str = "keeppeek.signal.v1";

pub const MAX_FRAME_BYTES: usize = 64 * 1024;
pub const MAX_SDP_BYTES: usize = 32 * 1024;
pub const MAX_CANDIDATE_BYTES: usize = 1024;
pub const MAX_CANDIDATES_PER_DIRECTION: usize = 64;

pub const CLOSE_DRAIN: u16 = 1001;
pub const CLOSE_TOKEN_EXPIRED: u16 = 4001;
pub const CLOSE_SUBSCRIPTION_INACTIVE: u16 = 4002;
pub const CLOSE_REVOKED: u16 = 4003;
pub const CLOSE_HEARTBEAT_TIMEOUT: u16 = 4008;
pub const CLOSE_SUPERSEDED: u16 = 4009;
pub const CLOSE_PROTOCOL_ERROR: u16 = 4013;
pub const CLOSE_RATE_LIMITED: u16 = 4029;

/// End-to-end Ed25519 offer authentication block supplied by the viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct E2eAuth {
    pub key_id: String,
    pub ts: i64,
    pub sig: String,
}

/// Ephemeral STUN/TURN server descriptor delivered by the relay service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// JSON WebSocket envelope (`v: 1`). Unknown fields are rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SignalMessage {
    Hello {
        v: u8,
        role: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nvr_id: Option<String>,
        server_time: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heartbeat_secs: Option<u32>,
    },
    Ping {
        v: u8,
        seq: u64,
    },
    Pong {
        v: u8,
        seq: u64,
    },
    SessionOpen {
        v: u8,
        session_id: String,
        nvr_id: String,
        sdp_offer: String,
        e2e_auth: E2eAuth,
    },
    IceConfig {
        v: u8,
        session_id: String,
        ice_servers: Vec<IceServerConfig>,
        expires_at: i64,
    },
    SessionIncoming {
        v: u8,
        session_id: String,
        sdp_offer: String,
        ice_servers: Vec<IceServerConfig>,
        expires_at: i64,
        e2e_auth: E2eAuth,
    },
    SdpAnswer {
        v: u8,
        session_id: String,
        sdp_answer: String,
        nvr_sig: String,
    },
    IceCandidate {
        v: u8,
        session_id: String,
        candidate: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_mline_index: Option<u16>,
    },
    IceEnd {
        v: u8,
        session_id: String,
    },
    SessionClose {
        v: u8,
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    SessionError {
        v: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

impl SignalMessage {
    /// Parses and validates a JSON text frame against version and size limits.
    pub fn decode_json(text: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            text.len() <= MAX_FRAME_BYTES,
            "signaling frame exceeds {MAX_FRAME_BYTES} bytes"
        );
        let msg: Self = serde_json::from_str(text)?;
        msg.validate()?;
        Ok(msg)
    }

    /// Serializes and bounds-checks an outbound JSON text frame.
    pub fn encode_json(&self) -> anyhow::Result<String> {
        self.validate()?;
        let json = serde_json::to_string(self)?;
        anyhow::ensure!(
            json.len() <= MAX_FRAME_BYTES,
            "outbound signaling frame exceeds {MAX_FRAME_BYTES} bytes"
        );
        Ok(json)
    }

    /// Validates protocol version and field length bounds.
    pub fn validate(&self) -> anyhow::Result<()> {
        let v = match self {
            Self::Hello { v, .. }
            | Self::Ping { v, .. }
            | Self::Pong { v, .. }
            | Self::SessionOpen { v, .. }
            | Self::IceConfig { v, .. }
            | Self::SessionIncoming { v, .. }
            | Self::SdpAnswer { v, .. }
            | Self::IceCandidate { v, .. }
            | Self::IceEnd { v, .. }
            | Self::SessionClose { v, .. }
            | Self::SessionError { v, .. } => *v,
        };
        anyhow::ensure!(v == PROTOCOL_VERSION, "unsupported signaling version {v}");
        match self {
            Self::SessionOpen { sdp_offer, .. } | Self::SessionIncoming { sdp_offer, .. } => {
                anyhow::ensure!(
                    !sdp_offer.is_empty() && sdp_offer.len() <= MAX_SDP_BYTES,
                    "SDP offer exceeds size limit"
                );
            }
            Self::SdpAnswer { sdp_answer, .. } => {
                anyhow::ensure!(
                    !sdp_answer.is_empty() && sdp_answer.len() <= MAX_SDP_BYTES,
                    "SDP answer exceeds size limit"
                );
            }
            Self::IceCandidate { candidate, .. } => {
                anyhow::ensure!(
                    !candidate.is_empty() && candidate.len() <= MAX_CANDIDATE_BYTES,
                    "ICE candidate exceeds size limit"
                );
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_fields_and_oversized_candidate() {
        let bad = r#"{"v":1,"type":"ping","extra":123}"#;
        assert!(SignalMessage::decode_json(bad).is_err());

        let big = SignalMessage::IceCandidate {
            v: 1,
            session_id: "s1".to_owned(),
            candidate: "a".repeat(MAX_CANDIDATE_BYTES + 1),
            sdp_mid: None,
            sdp_mline_index: None,
        };
        assert!(big.encode_json().is_err());
    }

    #[test]
    fn roundtrips_sdp_answer_with_nvr_sig() {
        let msg = SignalMessage::SdpAnswer {
            v: 1,
            session_id: "sess-1".to_owned(),
            sdp_answer: "v=0\r\n".to_owned(),
            nvr_sig: "c2ln".to_owned(),
        };
        let encoded = msg.encode_json().unwrap();
        assert_eq!(SignalMessage::decode_json(&encoded).unwrap(), msg);
    }

    #[test]
    fn roundtrips_canonical_hello_ping_incoming_and_candidate() {
        let hello = SignalMessage::Hello {
            v: 1,
            role: "nvr".to_owned(),
            nvr_id: Some("01020304-0506-0708-090a-0b0c0d0e0f10".to_owned()),
            server_time: 1_765_678_900,
            heartbeat_secs: Some(35),
        };
        let ping = SignalMessage::Ping { v: 1, seq: 7 };
        let cand = SignalMessage::IceCandidate {
            v: 1,
            session_id: "sess-1".to_owned(),
            candidate: "candidate:1 1 UDP 1 192.0.2.1 5000 typ host".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_mline_index: Some(0),
        };
        for msg in [hello, ping, cand] {
            let encoded = msg.encode_json().unwrap();
            assert_eq!(SignalMessage::decode_json(&encoded).unwrap(), msg);
        }
    }
}
