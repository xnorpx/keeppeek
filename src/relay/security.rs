//! E2E Ed25519 authentication, TURN URI SSRF guard, and per-credential rate limiting.

use super::protocol::{E2eAuth, EncryptedPreviewBundle, MAX_ENCRYPTED_PREVIEWS_BYTES};
use aes_gcm::{
    Aes256Gcm, KeyInit as _,
    aead::{AeadInOut as _, Nonce},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD as BASE64_URL},
};
use ed25519_dalek::{
    Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey,
    pkcs8::{DecodePrivateKey as _, EncodePrivateKey as _},
};
use flate2::{Compression, write::GzEncoder};
use hkdf::Hkdf;
use rand::RngExt as _;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::Zeroizing;

pub const PAIR_CLAIM_DOMAIN: &[u8] = b"keeppeek.pair.claim.v1\0";
pub const NVR_REFRESH_DOMAIN: &[u8] = b"keeppeek.nvr.refresh.v1\0";
pub const RELAY_OFFER_DOMAIN: &[u8] = b"keeppeek.relay-offer.v1\0";
pub const RELAY_ANSWER_DOMAIN: &[u8] = b"keeppeek.relay-answer.v1\0";
pub const RELAY_PREVIEW_KEY_DOMAIN: &[u8] = b"keeppeek.relay-preview-key.v1\0";
pub const RELAY_PREVIEW_AAD_DOMAIN: &[u8] = b"keeppeek.relay-preview.v1\0";
pub const RELAY_PREVIEW_HKDF_INFO: &[u8] = b"keeppeek.relay-preview.v1";
pub const RELAY_PREVIEW_BUNDLE_DOMAIN: &[u8] = b"keeppeek.relay-preview-bundle.v1\0";

pub const E2E_MAX_CLOCK_SKEW_SECS: i64 = 60;
const MAX_RATE_BUCKETS: usize = 128;

/// Loads an Ed25519 PKCS#8 keypair from Base64, or generates a fresh one.
pub fn load_or_generate_ed25519_keypair(
    existing_b64: Option<&str>,
) -> anyhow::Result<(SigningKey, Zeroizing<String>, String)> {
    if let Some(raw) = existing_b64 {
        let pkcs8 = Zeroizing::new(BASE64.decode(raw.trim())?);
        let kp = SigningKey::from_pkcs8_der(&pkcs8)
            .map_err(|_| anyhow::anyhow!("invalid stored Ed25519 PKCS#8 key"))?;
        let pub_b64 = BASE64.encode(kp.verifying_key().to_bytes());
        return Ok((kp, Zeroizing::new(raw.trim().to_owned()), pub_b64));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    rand::rng().fill(&mut *seed);
    let kp = SigningKey::from_bytes(&seed);
    let doc = kp
        .to_pkcs8_der()
        .map_err(|_| anyhow::anyhow!("failed to encode Ed25519 PKCS#8 key"))?;
    let priv_b64 = Zeroizing::new(BASE64.encode(doc.as_bytes()));
    let pub_b64 = BASE64.encode(kp.verifying_key().to_bytes());
    Ok((kp, priv_b64, pub_b64))
}

/// Normalizes an 8-character Crockford Base32 pairing code before signing or sending.
pub fn normalize_pairing_code(raw: &str) -> anyhow::Result<String> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut out = String::with_capacity(8);
    for ch in raw.chars() {
        if ch == '-' || ch == ' ' {
            continue;
        }
        let mapped = match ch.to_ascii_uppercase() {
            'I' | 'L' => '1',
            'O' => '0',
            c if c.is_ascii() && ALPHABET.contains(&(c as u8)) => c,
            _ => anyhow::bail!("pairing code contains invalid character"),
        };
        anyhow::ensure!(out.len() < 8, "pairing code must be 8 characters");
        out.push(mapped);
    }
    anyhow::ensure!(out.len() == 8, "pairing code must be 8 characters");
    Ok(out)
}

/// Decodes a Base64 value encoded with either standard or unpadded URL-safe Base64.
pub fn decode_base64_flexible(raw: &str) -> anyhow::Result<Vec<u8>> {
    let trimmed = raw.trim();
    BASE64
        .decode(trimmed)
        .or_else(|_| BASE64_URL.decode(trimmed))
        .map_err(|_| anyhow::anyhow!("invalid base64 encoding"))
}

/// Signs `"keeppeek.pair.claim.v1\0" || normalized_code || "\0" || nvr_id || "\0" || ts`.
#[must_use]
pub fn sign_pair_claim(keypair: &SigningKey, code: &str, nvr_id: &str, ts: i64) -> String {
    let ts_text = ts.to_string();
    let mut msg = Vec::with_capacity(
        PAIR_CLAIM_DOMAIN.len() + code.len() + 1 + nvr_id.len() + 1 + ts_text.len(),
    );
    msg.extend_from_slice(PAIR_CLAIM_DOMAIN);
    msg.extend_from_slice(code.as_bytes());
    msg.push(0);
    msg.extend_from_slice(nvr_id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(ts_text.as_bytes());
    BASE64.encode(keypair.sign(&msg).to_bytes())
}

/// Signs `"keeppeek.nvr.refresh.v1\0" || nvr_id || "\0" || ts || "\0" || nonce_16b`.
#[must_use]
pub fn sign_nvr_refresh(
    keypair: &SigningKey,
    nvr_id: &str,
    ts: i64,
    nonce_16b: &[u8; 16],
) -> String {
    let ts_text = ts.to_string();
    let mut msg = Vec::with_capacity(
        NVR_REFRESH_DOMAIN.len() + nvr_id.len() + 1 + ts_text.len() + 1 + nonce_16b.len(),
    );
    msg.extend_from_slice(NVR_REFRESH_DOMAIN);
    msg.extend_from_slice(nvr_id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(ts_text.as_bytes());
    msg.push(0);
    msg.extend_from_slice(nonce_16b);
    BASE64.encode(keypair.sign(&msg).to_bytes())
}

/// Signs `"keeppeek.relay-answer.v1\0" || nvr_id || session_id || sha256(sdp_answer)`.
#[must_use]
pub fn sign_answer(
    keypair: &SigningKey,
    nvr_id: &str,
    session_id: &str,
    sdp_answer: &str,
) -> String {
    let mut msg =
        Vec::with_capacity(RELAY_ANSWER_DOMAIN.len() + nvr_id.len() + session_id.len() + 32);
    msg.extend_from_slice(RELAY_ANSWER_DOMAIN);
    msg.extend_from_slice(nvr_id.as_bytes());
    msg.extend_from_slice(session_id.as_bytes());
    msg.extend_from_slice(&Sha256::digest(sdp_answer.as_bytes()));
    BASE64.encode(keypair.sign(&msg).to_bytes())
}

/// Verifies `e2e_auth` against a registered paired mobile Ed25519 public key.
pub fn verify_offer_e2e_auth(
    pubkey_bytes: &[u8],
    nvr_id: &str,
    session_id: &str,
    sdp_offer: &str,
    auth: &E2eAuth,
    now_secs: i64,
) -> anyhow::Result<()> {
    let skew = now_secs.abs_diff(auth.ts);
    anyhow::ensure!(
        skew <= E2E_MAX_CLOCK_SKEW_SECS as u64,
        "e2e_auth timestamp outside ±{E2E_MAX_CLOCK_SKEW_SECS}s skew window"
    );
    let sig_bytes = decode_base64_flexible(&auth.sig)?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("e2e_auth Ed25519 signature must be 64 bytes"))?;
    let sig = Signature::from_bytes(&sig_arr);
    let pub_arr: [u8; 32] = pubkey_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("Ed25519 public key must be 32 bytes"))?;
    let key = VerifyingKey::from_bytes(&pub_arr)
        .map_err(|_| anyhow::anyhow!("invalid Ed25519 public key"))?;
    let mut msg =
        Vec::with_capacity(RELAY_OFFER_DOMAIN.len() + nvr_id.len() + session_id.len() + 64);
    msg.extend_from_slice(RELAY_OFFER_DOMAIN);
    msg.extend_from_slice(nvr_id.as_bytes());
    msg.extend_from_slice(session_id.as_bytes());
    msg.extend_from_slice(auth.ts.to_string().as_bytes());
    msg.extend_from_slice(&Sha256::digest(sdp_offer.as_bytes()));
    key.verify(&msg, &sig)
        .map_err(|_| anyhow::anyhow!("e2e_auth Ed25519 signature verification failed"))
}

/// Verifies an app's Ed25519 signature binding its ephemeral X25519 preview public key.
pub fn verify_preview_x25519_key(
    app_ed25519_pubkey: &[u8],
    nvr_id: &str,
    session_id: &str,
    app_x25519_pub_b64: &str,
    key_sig_b64: &str,
) -> anyhow::Result<[u8; 32]> {
    let x25519_bytes = decode_base64_flexible(app_x25519_pub_b64)?;
    let app_x25519_pub: [u8; 32] = x25519_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("preview X25519 public key must be 32 bytes"))?;
    let sig_bytes = decode_base64_flexible(key_sig_b64)?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("preview key Ed25519 signature must be 64 bytes"))?;
    let pub_arr: [u8; 32] = app_ed25519_pubkey
        .try_into()
        .map_err(|_| anyhow::anyhow!("Ed25519 public key must be 32 bytes"))?;
    let key = VerifyingKey::from_bytes(&pub_arr)
        .map_err(|_| anyhow::anyhow!("invalid Ed25519 public key"))?;
    let mut msg = Vec::with_capacity(
        RELAY_PREVIEW_KEY_DOMAIN.len() + nvr_id.len() + 1 + session_id.len() + 1 + 32,
    );
    msg.extend_from_slice(RELAY_PREVIEW_KEY_DOMAIN);
    msg.extend_from_slice(nvr_id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(session_id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(&app_x25519_pub);
    key.verify(&msg, &Signature::from_bytes(&sig_arr))
        .map_err(|_| anyhow::anyhow!("preview X25519 key signature verification failed"))?;
    Ok(app_x25519_pub)
}

/// Gzips, encrypts (ephemeral X25519 + HKDF-SHA256 + AES-256-GCM), and signs relay previews.
pub fn encrypt_relay_previews(
    nvr_keypair: &SigningKey,
    nvr_id: &str,
    session_id: &str,
    app_x25519_pub: &[u8; 32],
    plaintext_json: &[u8],
) -> anyhow::Result<EncryptedPreviewBundle> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(plaintext_json)?;
    let mut in_out = encoder.finish()?;

    let mut eph_bytes = Zeroizing::new([0u8; 32]);
    let mut nonce_bytes = [0u8; 12];
    rand::rng().fill(&mut *eph_bytes);
    rand::rng().fill(&mut nonce_bytes);

    let eph_secret = X25519StaticSecret::from(*eph_bytes);
    let nvr_x25519_pub = X25519PublicKey::from(&eph_secret).to_bytes();
    let shared = eph_secret.diffie_hellman(&X25519PublicKey::from(*app_x25519_pub));
    anyhow::ensure!(
        !shared.as_bytes().iter().all(|&b| b == 0),
        "degenerate X25519 shared secret"
    );

    let hk = Hkdf::<Sha256>::new(Some(session_id.as_bytes()), shared.as_bytes());
    let mut key_bytes = Zeroizing::new([0u8; 32]);
    hk.expand(RELAY_PREVIEW_HKDF_INFO, key_bytes.as_mut_slice())
        .map_err(|_| anyhow::anyhow!("HKDF expand failed"))?;

    let mut aad = Vec::with_capacity(
        RELAY_PREVIEW_AAD_DOMAIN.len() + nvr_id.len() + 1 + session_id.len() + 1 + 64,
    );
    aad.extend_from_slice(RELAY_PREVIEW_AAD_DOMAIN);
    aad.extend_from_slice(nvr_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(session_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(app_x25519_pub);
    aad.extend_from_slice(&nvr_x25519_pub);

    let cipher = Aes256Gcm::new((&*key_bytes).into());
    let nonce: Nonce<Aes256Gcm> = nonce_bytes.into();
    cipher
        .encrypt_in_place(&nonce, &aad, &mut in_out)
        .map_err(|_| anyhow::anyhow!("AES-256-GCM seal failed"))?;

    let ciphertext_b64 = BASE64.encode(&in_out);
    anyhow::ensure!(
        ciphertext_b64.len() <= MAX_ENCRYPTED_PREVIEWS_BYTES,
        "encrypted previews exceed {MAX_ENCRYPTED_PREVIEWS_BYTES} bytes"
    );

    let mut sig_msg = Vec::with_capacity(
        RELAY_PREVIEW_BUNDLE_DOMAIN.len() + nvr_id.len() + 1 + session_id.len() + 1 + 32 + 32,
    );
    sig_msg.extend_from_slice(RELAY_PREVIEW_BUNDLE_DOMAIN);
    sig_msg.extend_from_slice(nvr_id.as_bytes());
    sig_msg.push(0);
    sig_msg.extend_from_slice(session_id.as_bytes());
    sig_msg.push(0);
    sig_msg.extend_from_slice(&nvr_x25519_pub);
    sig_msg.extend_from_slice(&Sha256::digest(&in_out));
    let sig_b64 = BASE64.encode(nvr_keypair.sign(&sig_msg).to_bytes());

    Ok(EncryptedPreviewBundle {
        nvr_x25519_pub: BASE64.encode(nvr_x25519_pub),
        nonce: BASE64.encode(nonce_bytes),
        ciphertext: ciphertext_b64,
        sig: sig_b64,
    })
}

/// Parses a `stun:`, `turn:`, or `turns:` URI and rejects private/loopback/link-local targets
/// unless `allow_private_for_tests` is true.
pub fn validate_turn_uri_ssrf(
    uri: &str,
    allow_private_for_tests: bool,
) -> anyhow::Result<SocketAddr> {
    let trimmed = uri.trim();
    let lower = trimmed.to_ascii_lowercase();
    let (scheme_len, default_port) = if lower.starts_with("turns:") {
        (6, 5349u16)
    } else if lower.starts_with("turn:") || lower.starts_with("stun:") {
        (5, 3478u16)
    } else {
        anyhow::bail!("unsupported ICE URI scheme");
    };
    let rest = &trimmed[scheme_len..];
    let host_port = rest.split('?').next().unwrap_or(rest).trim();
    let addr = if let Ok(ip) = host_port.parse::<IpAddr>() {
        SocketAddr::new(ip, default_port)
    } else if let Ok(sock) = host_port.parse::<SocketAddr>() {
        sock
    } else if let Some((host, port_str)) = host_port.rsplit_once(':') {
        let port = port_str.parse::<u16>().unwrap_or(default_port);
        let host = host.trim_matches(|c| c == '[' || c == ']');
        (host, port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| anyhow::anyhow!("ICE server host did not resolve"))?
    } else {
        let host = host_port.trim_matches(|c| c == '[' || c == ']');
        (host, default_port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| anyhow::anyhow!("ICE server host did not resolve"))?
    };
    if !allow_private_for_tests && is_disallowed_relay_ip(addr.ip()) {
        anyhow::bail!("ICE server IP {} is blocked by SSRF guard", addr.ip());
    }
    Ok(addr)
}

#[must_use]
pub fn is_disallowed_relay_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_private()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_relay_ip(IpAddr::V4(mapped));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unicast_link_local()
                || v6.is_unique_local()
        }
    }
}

/// Bounded per-credential rate-limit bucket (fixed window).
pub struct CredentialRateLimiter {
    max_per_window: u32,
    window: Duration,
    buckets: HashMap<String, (Instant, u32)>,
}

impl CredentialRateLimiter {
    /// Creates a limiter permitting at most `max_per_window` calls per `window` per key.
    #[must_use]
    pub fn new(max_per_window: u32, window: Duration) -> Self {
        Self {
            max_per_window,
            window,
            buckets: HashMap::new(),
        }
    }

    /// Returns `true` if the request is allowed for `key_id`.
    pub fn allow(&mut self, key_id: &str, now: Instant) -> bool {
        if let Some((start, count)) = self.buckets.get_mut(key_id) {
            if now.saturating_duration_since(*start) >= self.window {
                *start = now;
                *count = 1;
                return true;
            }
            if *count >= self.max_per_window {
                return false;
            }
            *count += 1;
            return true;
        }
        if self.buckets.len() >= MAX_RATE_BUCKETS {
            self.buckets
                .retain(|_, (start, _)| now.saturating_duration_since(*start) < self.window);
            if self.buckets.len() >= MAX_RATE_BUCKETS {
                return false;
            }
        }
        self.buckets.insert(key_id.to_owned(), (now, 1));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2e_auth_accepts_valid_and_rejects_skew_or_tamper() {
        let (kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let pub_bytes = kp.verifying_key().to_bytes();
        let ts = 1_765_000_000i64;
        let offer = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\n";

        let mut msg = Vec::new();
        msg.extend_from_slice(RELAY_OFFER_DOMAIN);
        msg.extend_from_slice(b"nvr-1");
        msg.extend_from_slice(b"sess-1");
        msg.extend_from_slice(ts.to_string().as_bytes());
        msg.extend_from_slice(&Sha256::digest(offer.as_bytes()));
        let sig = BASE64.encode(kp.sign(&msg).to_bytes());
        let auth = E2eAuth {
            key_id: "mob-1".to_owned(),
            ts,
            sig,
        };

        assert!(
            verify_offer_e2e_auth(&pub_bytes, "nvr-1", "sess-1", offer, &auth, ts + 30).is_ok()
        );
        assert!(
            verify_offer_e2e_auth(&pub_bytes, "nvr-1", "sess-1", offer, &auth, ts + 61).is_err()
        );
        assert!(
            verify_offer_e2e_auth(&pub_bytes, "nvr-1", "sess-1", "tampered", &auth, ts).is_err()
        );

        let sig_url = BASE64_URL.encode(kp.sign(&msg).to_bytes());
        let auth_url = E2eAuth {
            key_id: "mob-1".to_owned(),
            ts,
            sig: sig_url,
        };
        assert!(verify_offer_e2e_auth(&pub_bytes, "nvr-1", "sess-1", offer, &auth_url, ts).is_ok());
    }

    #[test]
    fn pair_claim_and_refresh_transcripts_use_null_delimiters() {
        let (kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let pubkey = kp.verifying_key();
        let code = normalize_pairing_code("k7p4-oix2").unwrap();
        assert_eq!(code, "K7P401X2");
        let claim_sig: [u8; 64] = BASE64
            .decode(sign_pair_claim(&kp, &code, "nvr-1", 42))
            .unwrap()
            .try_into()
            .unwrap();
        let mut expected_claim = Vec::new();
        expected_claim.extend_from_slice(PAIR_CLAIM_DOMAIN);
        expected_claim.extend_from_slice(b"K7P401X2\x00nvr-1\x0042");
        assert!(
            pubkey
                .verify(&expected_claim, &Signature::from_bytes(&claim_sig))
                .is_ok()
        );

        let nonce = [7u8; 16];
        let refresh_sig: [u8; 64] = BASE64
            .decode(sign_nvr_refresh(&kp, "nvr-1", 99, &nonce))
            .unwrap()
            .try_into()
            .unwrap();
        let mut expected_refresh = Vec::new();
        expected_refresh.extend_from_slice(NVR_REFRESH_DOMAIN);
        expected_refresh.extend_from_slice(b"nvr-1\x0099\x00");
        expected_refresh.extend_from_slice(&nonce);
        assert!(
            pubkey
                .verify(&expected_refresh, &Signature::from_bytes(&refresh_sig))
                .is_ok()
        );
    }

    #[test]
    fn ssrf_guard_blocks_private_loopback_and_link_local() {
        assert!(validate_turn_uri_ssrf("turn:127.0.0.1:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:169.254.169.254:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:10.0.0.1:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:192.168.1.5:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:[::1]:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:[::ffff:127.0.0.1]:3478", false).is_err());
        assert!(validate_turn_uri_ssrf("turn:203.0.113.10:3478", false).is_ok());
        assert!(validate_turn_uri_ssrf("turn:127.0.0.1:3478", true).is_ok());
    }

    #[test]
    fn preview_x25519_key_verify_and_encrypt_roundtrip() {
        use aes_gcm::aead::AeadInOut as _;
        use flate2::read::GzDecoder;
        use std::io::Read as _;

        let (app_kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let (nvr_kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let app_eph = X25519StaticSecret::from([0x11u8; 32]);
        let app_pub = X25519PublicKey::from(&app_eph).to_bytes();

        let mut key_msg = Vec::new();
        key_msg.extend_from_slice(RELAY_PREVIEW_KEY_DOMAIN);
        key_msg.extend_from_slice(b"nvr-1\x00sess-1\x00");
        key_msg.extend_from_slice(&app_pub);
        let key_sig = BASE64_URL.encode(app_kp.sign(&key_msg).to_bytes());
        let app_pub_b64 = BASE64_URL.encode(app_pub);

        let verified = verify_preview_x25519_key(
            &app_kp.verifying_key().to_bytes(),
            "nvr-1",
            "sess-1",
            &app_pub_b64,
            &key_sig,
        )
        .unwrap();
        assert_eq!(verified, app_pub);
        assert!(
            verify_preview_x25519_key(
                &app_kp.verifying_key().to_bytes(),
                "nvr-2",
                "sess-1",
                &app_pub_b64,
                &key_sig,
            )
            .is_err()
        );

        let plain = br#"[{"source_id":"cam-1","codec":"jpeg","data_base64":"AAAA"}]"#;
        let bundle = encrypt_relay_previews(&nvr_kp, "nvr-1", "sess-1", &verified, plain).unwrap();
        let nvr_pub: [u8; 32] = BASE64
            .decode(&bundle.nvr_x25519_pub)
            .unwrap()
            .try_into()
            .unwrap();
        let nonce_arr: [u8; 12] = BASE64.decode(&bundle.nonce).unwrap().try_into().unwrap();
        let mut ct = BASE64.decode(&bundle.ciphertext).unwrap();

        let shared = app_eph.diffie_hellman(&X25519PublicKey::from(nvr_pub));
        let hk = Hkdf::<Sha256>::new(Some(b"sess-1"), shared.as_bytes());
        let mut key = [0u8; 32];
        hk.expand(RELAY_PREVIEW_HKDF_INFO, &mut key).unwrap();
        let mut aad = Vec::new();
        aad.extend_from_slice(RELAY_PREVIEW_AAD_DOMAIN);
        aad.extend_from_slice(b"nvr-1\x00sess-1\x00");
        aad.extend_from_slice(&app_pub);
        aad.extend_from_slice(&nvr_pub);
        let cipher = Aes256Gcm::new((&key).into());
        cipher
            .decrypt_in_place(&nonce_arr.into(), &aad, &mut ct)
            .unwrap();
        let mut out = Vec::new();
        GzDecoder::new(&ct[..]).read_to_end(&mut out).unwrap();
        assert_eq!(out, plain);
    }
}
