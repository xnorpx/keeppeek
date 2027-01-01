//! Locked `v: 1` JSON signaling envelope for `keeppeek.signal.v1`.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use std::io::{Read as _, Write as _};

pub const PROTOCOL_VERSION: u8 = 1;
pub const SIGNAL_SUBPROTOCOL: &str = "keeppeek.signal.v1";

pub const MAX_FRAME_BYTES: usize = 1_024 * 1024;
pub const MAX_SDP_BYTES: usize = 32 * 1024;
pub const MAX_DECOMPRESSED_SDP_BYTES: usize = 256 * 1024;
pub const SDP_ENCODING_GZIP_BASE64: &str = "gzip+base64";
pub const MAX_PREVIEW_PUBKEY_BYTES: usize = 64;
pub const MAX_PREVIEW_SIG_BYTES: usize = 128;
pub const MAX_PREVIEW_NONCE_BYTES: usize = 32;
pub const MAX_ENCRYPTED_PREVIEWS_BYTES: usize = 768 * 1024;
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

/// Forward-secret E2EE initial camera preview bundle attached to `SdpAnswer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EncryptedPreviewBundle {
    pub nvr_x25519_pub: String,
    pub nonce: String,
    pub ciphertext: String,
    pub sig: String,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_encoding: Option<String>,
        e2e_auth: E2eAuth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_x25519_pub: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_key_sig: Option<String>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_encoding: Option<String>,
        ice_servers: Vec<IceServerConfig>,
        expires_at: i64,
        e2e_auth: E2eAuth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_x25519_pub: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_key_sig: Option<String>,
    },
    SdpAnswer {
        v: u8,
        session_id: String,
        sdp_answer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sdp_encoding: Option<String>,
        nvr_sig: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        encrypted_previews: Option<EncryptedPreviewBundle>,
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
            Self::SessionOpen {
                sdp_offer,
                sdp_encoding,
                preview_x25519_pub,
                preview_key_sig,
                ..
            }
            | Self::SessionIncoming {
                sdp_offer,
                sdp_encoding,
                preview_x25519_pub,
                preview_key_sig,
                ..
            } => {
                anyhow::ensure!(
                    !sdp_offer.is_empty() && sdp_offer.len() <= MAX_SDP_BYTES,
                    "SDP offer exceeds size limit"
                );
                validate_sdp_encoding(sdp_encoding.as_deref())?;
                validate_preview_key(preview_x25519_pub.as_deref(), preview_key_sig.as_deref())?;
            }
            Self::SdpAnswer {
                sdp_answer,
                sdp_encoding,
                encrypted_previews,
                ..
            } => {
                anyhow::ensure!(
                    !sdp_answer.is_empty() && sdp_answer.len() <= MAX_SDP_BYTES,
                    "SDP answer exceeds size limit"
                );
                validate_sdp_encoding(sdp_encoding.as_deref())?;
                if let Some(bundle) = encrypted_previews {
                    validate_encrypted_preview_bundle(bundle)?;
                }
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

fn validate_sdp_encoding(encoding: Option<&str>) -> anyhow::Result<()> {
    match encoding {
        None | Some(SDP_ENCODING_GZIP_BASE64) => Ok(()),
        Some(other) => anyhow::bail!("unsupported sdp_encoding {other}"),
    }
}

fn validate_preview_key(
    preview_x25519_pub: Option<&str>,
    preview_key_sig: Option<&str>,
) -> anyhow::Result<()> {
    match (preview_x25519_pub, preview_key_sig) {
        (None, None) => Ok(()),
        (Some(pub_key), Some(sig)) => {
            anyhow::ensure!(
                !pub_key.is_empty() && pub_key.len() <= MAX_PREVIEW_PUBKEY_BYTES,
                "preview X25519 key exceeds size limit"
            );
            anyhow::ensure!(
                !sig.is_empty() && sig.len() <= MAX_PREVIEW_SIG_BYTES,
                "preview key signature exceeds size limit"
            );
            Ok(())
        }
        _ => anyhow::bail!("preview_x25519_pub and preview_key_sig must both be present"),
    }
}

fn validate_encrypted_preview_bundle(bundle: &EncryptedPreviewBundle) -> anyhow::Result<()> {
    anyhow::ensure!(
        !bundle.nvr_x25519_pub.is_empty()
            && bundle.nvr_x25519_pub.len() <= MAX_PREVIEW_PUBKEY_BYTES,
        "preview NVR X25519 key exceeds size limit"
    );
    anyhow::ensure!(
        !bundle.nonce.is_empty() && bundle.nonce.len() <= MAX_PREVIEW_NONCE_BYTES,
        "preview nonce exceeds size limit"
    );
    anyhow::ensure!(
        !bundle.ciphertext.is_empty() && bundle.ciphertext.len() <= MAX_ENCRYPTED_PREVIEWS_BYTES,
        "encrypted previews exceed size limit"
    );
    anyhow::ensure!(
        !bundle.sig.is_empty() && bundle.sig.len() <= MAX_PREVIEW_SIG_BYTES,
        "preview bundle signature exceeds size limit"
    );
    Ok(())
}

/// Compresses plain UTF-8 SDP with gzip and encodes the bytes with standard Base64.
pub fn encode_sdp_gzip_base64(plain_sdp: &str) -> anyhow::Result<String> {
    anyhow::ensure!(!plain_sdp.is_empty(), "SDP payload is empty");
    anyhow::ensure!(
        plain_sdp.len() <= MAX_DECOMPRESSED_SDP_BYTES,
        "SDP payload exceeds {MAX_DECOMPRESSED_SDP_BYTES} bytes"
    );
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(plain_sdp.as_bytes())?;
    let gz = encoder.finish()?;
    let encoded = BASE64.encode(gz);
    anyhow::ensure!(
        encoded.len() <= MAX_SDP_BYTES,
        "compressed SDP payload exceeds {MAX_SDP_BYTES} bytes"
    );
    Ok(encoded)
}

/// Decodes a wire SDP payload using `sdp_encoding` with a strict decompression cap.
pub fn decode_sdp(wire_sdp: &str, sdp_encoding: Option<&str>) -> anyhow::Result<String> {
    validate_sdp_encoding(sdp_encoding)?;
    match sdp_encoding {
        None => {
            anyhow::ensure!(
                !wire_sdp.is_empty() && wire_sdp.len() <= MAX_SDP_BYTES,
                "SDP payload exceeds size limit"
            );
            Ok(wire_sdp.to_owned())
        }
        Some(SDP_ENCODING_GZIP_BASE64) => {
            anyhow::ensure!(
                !wire_sdp.is_empty() && wire_sdp.len() <= MAX_SDP_BYTES,
                "compressed SDP payload exceeds size limit"
            );
            let gz_bytes = BASE64.decode(wire_sdp.trim())?;
            let decoder = GzDecoder::new(&gz_bytes[..]);
            let mut out = Vec::new();
            decoder
                .take((MAX_DECOMPRESSED_SDP_BYTES + 1) as u64)
                .read_to_end(&mut out)?;
            anyhow::ensure!(
                out.len() <= MAX_DECOMPRESSED_SDP_BYTES,
                "decompressed SDP exceeds {MAX_DECOMPRESSED_SDP_BYTES} bytes"
            );
            anyhow::ensure!(!out.is_empty(), "decompressed SDP is empty");
            Ok(String::from_utf8(out)?)
        }
        Some(_) => anyhow::bail!("unsupported sdp_encoding"),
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
            sdp_encoding: None,
            nvr_sig: "c2ln".to_owned(),
            encrypted_previews: None,
        };
        let encoded = msg.encode_json().unwrap();
        assert!(!encoded.contains("sdp_encoding"));
        assert!(!encoded.contains("encrypted_previews"));
        assert_eq!(SignalMessage::decode_json(&encoded).unwrap(), msg);
    }

    #[test]
    fn sdp_gzip_base64_roundtrips_and_rejects_bomb_and_unknown_encoding() {
        let mut sdp = String::from("v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n");
        for idx in 0..20 {
            sdp.push_str(&format!(
                "m=video 9 UDP/TLS/RTP/SAVPF 96 97\r\n\
                 a=mid:{idx}\r\na=recvonly\r\n\
                 a=rtpmap:96 H264/90000\r\na=rtpmap:97 H265/90000\r\n"
            ));
        }
        let encoded = encode_sdp_gzip_base64(&sdp).unwrap();
        assert!(encoded.len() < MAX_SDP_BYTES);
        assert_eq!(
            decode_sdp(&encoded, Some(SDP_ENCODING_GZIP_BASE64)).unwrap(),
            sdp
        );
        assert_eq!(decode_sdp("v=0\r\n", None).unwrap(), "v=0\r\n");
        assert!(decode_sdp("v=0\r\n", Some("br+base64")).is_err());

        let bomb_plain = "a".repeat(MAX_DECOMPRESSED_SDP_BYTES + 1);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(bomb_plain.as_bytes()).unwrap();
        let bomb_b64 = BASE64.encode(encoder.finish().unwrap());
        assert!(decode_sdp(&bomb_b64, Some(SDP_ENCODING_GZIP_BASE64)).is_err());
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
