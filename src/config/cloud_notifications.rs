//! Configuration for optional bounded Keeppeek Service mobile push signaling.
//!
//! Settings live under `[cloud_notifications]` in `config.toml` and default to off.
//! Production builds always send signals to `KEEPPEEK_PUSH_RELAY_ORIGIN`.
//! Keep signing keys and bearer relay tokens as `{secret:KEY}` references in configuration.

use std::fmt;

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Hardcoded canonical HTTPS origin for Keeppeek Push Relay in production builds.
pub const KEEPPEEK_PUSH_RELAY_ORIGIN: &str = "https://keeppeek.app";

/// Expected JWT audience claim for NVR event tokens.
pub const KEEPPEEK_PUSH_RELAY_AUDIENCE: &str = "keeppeek-nvr-relay-v1";

/// Expected JWT scope claim for NVR event tokens.
pub const KEEPPEEK_PUSH_RELAY_SCOPE: &str = "nvr_events";

/// Secret key name stored in `secrets.toml` for the bearer Relay JWT.
pub const KEEPPEEK_PUSH_RELAY_SECRET_KEY: &str = "KEEPPEEK_PUSH_RELAY_TOKEN";

/// Secret reference persisted in `config.toml` for the bearer Relay JWT.
pub const KEEPPEEK_PUSH_RELAY_SECRET_REF: &str = "{secret:KEEPPEEK_PUSH_RELAY_TOKEN}";

/// Secret key name stored in `secrets.toml` for the NVR static X25519 private key.
pub const KEEPPEEK_PUSH_E2EE_SECRET_KEY: &str = "KEEPPEEK_PUSH_E2EE_PRIVATE_KEY";

/// Secret reference persisted in `config.toml` for the NVR static X25519 private key.
pub const KEEPPEEK_PUSH_E2EE_SECRET_REF: &str = "{secret:KEEPPEEK_PUSH_E2EE_PRIVATE_KEY}";

/// Maximum paired E2EE recipient devices persisted per NVR.
pub const MAX_E2EE_RECIPIENTS: usize = 8;

/// Clients should rotate the Relay JWT once fewer than 7 days remain.
pub const RELAY_TOKEN_ROTATE_LEAD_SECS: i64 = 7 * 24 * 60 * 60;

/// Maximum serialized length for the canonical HTTPS service origin.
pub const MAX_SERVICE_ORIGIN_BYTES: usize = 512;

/// Maximum length for a referenced secret key name.
const MAX_SECRET_KEY_BYTES: usize = 128;

/// Length of an opaque service-assigned NVR identifier in bytes.
pub const NVR_ID_BYTES: usize = 16;

/// Length of a raw Ed25519 private seed in bytes.
pub const ED25519_SEED_BYTES: usize = 32;

/// Maximum byte length of a resolved bearer relay token.
pub const MAX_RELAY_TOKEN_BYTES: usize = 2_048;

const _: () = {
    assert!(RELAY_TOKEN_ROTATE_LEAD_SECS > 0);
    assert!(MAX_RELAY_TOKEN_BYTES >= 128);
};

/// One paired device X25519 public key entry stored under `[cloud_notifications]`.
#[derive(Clone, PartialEq, Eq, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct E2eeRecipientConfig {
    pub key_id: String,
    pub public_key: String,
}

/// Configuration persisted under `[cloud_notifications]` in `config.toml`.
#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub image_previews_enabled: bool,
    #[serde(default)]
    pub encrypted_details_enabled: bool,
    #[serde(default)]
    pub encrypted_snapshots_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvr_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token_expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2ee_private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub e2ee_recipients: Vec<E2eeRecipientConfig>,
}

/// Authentication mechanism configured for an active cloud notification pairing.
#[derive(Clone, PartialEq, Eq)]
pub enum PairingAuth {
    /// Legacy 109-byte binary Ed25519-signed signal mode.
    Ed25519 {
        signing_key_version: u32,
        signing_key_reference: String,
    },
    /// Bearer-authenticated JSON push relay mode (v1 wake signal or optional v2 E2EE envelope).
    BearerToken {
        token_reference: String,
        expires_at: Option<i64>,
    },
}

impl fmt::Debug for PairingAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ed25519 {
                signing_key_version,
                ..
            } => formatter
                .debug_struct("Ed25519")
                .field("signing_key_version", signing_key_version)
                .field("signing_key_reference", &"[redacted]")
                .finish(),
            Self::BearerToken { expires_at, .. } => formatter
                .debug_struct("BearerToken")
                .field("token_reference", &"[redacted]")
                .field("expires_at", expires_at)
                .finish(),
        }
    }
}

/// Validated pairing fields extracted from `Settings` without exposing raw secret bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingReference {
    pub service_origin: String,
    pub nvr_id: [u8; NVR_ID_BYTES],
    pub nvr_id_canonical: String,
    pub auth: PairingAuth,
}

impl fmt::Debug for PairingReference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = match &self.auth {
            PairingAuth::Ed25519 { .. } => "ed25519",
            PairingAuth::BearerToken { .. } => "bearer_token",
        };
        formatter
            .debug_struct("PairingReference")
            .field("auth_mode", &mode)
            .field("paired", &true)
            .finish()
    }
}

/// Validated claims extracted locally from a compact ES256 Relay JWT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedRelayJwt {
    pub nvr_id: [u8; NVR_ID_BYTES],
    pub nvr_id_canonical: String,
    pub exp: i64,
}

#[derive(Deserialize)]
struct RelayJwtHeader {
    alg: String,
}

#[derive(Deserialize)]
struct RelayJwtClaims {
    iss: String,
    aud: String,
    scope: String,
    nvr_id: String,
    exp: i64,
}

/// Resolved bearer token kept in memory only while sending a relay signal.
#[derive(Clone)]
pub struct RelayBearerToken(Zeroizing<String>);

impl RelayBearerToken {
    /// Validates a resolved bearer relay token (non-empty, bounded, visible US-ASCII only).
    pub fn parse(raw: &str) -> anyhow::Result<Self> {
        let trimmed = raw.trim_ascii();
        anyhow::ensure!(
            !trimmed.is_empty()
                && trimmed.len() <= MAX_RELAY_TOKEN_BYTES
                && trimmed.bytes().all(|byte| byte.is_ascii_graphic()),
            "cloud notification relay_token is empty, oversized, or contains invalid characters"
        );
        Ok(Self(Zeroizing::new(trimmed.to_owned())))
    }

    /// Returns the raw token text for `Authorization: Bearer` headers.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for RelayBearerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RelayBearerToken([redacted])")
    }
}

/// Resolved Ed25519 signing seed kept in memory only during request signing.
#[derive(Clone)]
pub struct SigningSeed([u8; ED25519_SEED_BYTES]);

impl SigningSeed {
    /// Parses a 32-byte Ed25519 seed from base64, URL-safe base64, or 64-char hex.
    pub fn parse(encoded: &str) -> anyhow::Result<Self> {
        let trimmed = encoded.trim();
        if trimmed.is_empty() {
            anyhow::bail!("cloud notification signing key is empty");
        }
        if let Some(bytes) = decode_fixed_32_hex(trimmed) {
            return Ok(Self(bytes));
        }
        for engine in [&STANDARD, &URL_SAFE_NO_PAD] {
            if let Ok(decoded) = engine.decode(trimmed)
                && decoded.len() == ED25519_SEED_BYTES
            {
                let mut seed = [0_u8; ED25519_SEED_BYTES];
                seed.copy_from_slice(&decoded);
                return Ok(Self(seed));
            }
        }
        anyhow::bail!("cloud notification signing key must decode to 32 bytes")
    }

    /// Returns the raw 32-byte Ed25519 seed.
    pub const fn as_bytes(&self) -> &[u8; ED25519_SEED_BYTES] {
        &self.0
    }
}

impl fmt::Debug for SigningSeed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SigningSeed([redacted])")
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CloudNotificationSettings")
            .field("revision", &self.revision)
            .field("enabled", &self.enabled)
            .field("image_previews_enabled", &self.image_previews_enabled)
            .field("encrypted_details_enabled", &self.encrypted_details_enabled)
            .field(
                "encrypted_snapshots_enabled",
                &self.encrypted_snapshots_enabled,
            )
            .field("paired", &self.is_paired())
            .field("relay_token_expires_at", &self.relay_token_expires_at)
            .field("e2ee_recipient_count", &self.e2ee_recipients.len())
            .finish()
    }
}

impl Settings {
    /// Returns true when a complete, unambiguous Ed25519 or bearer-token pairing is present.
    pub const fn is_paired(&self) -> bool {
        if self.nvr_id.is_none() {
            return false;
        }
        let ed25519_complete = self.signing_key_version.is_some()
            && self.signing_key.is_some()
            && self.relay_token.is_none()
            && self.relay_token_expires_at.is_none();
        let bearer_complete = self.relay_token.is_some()
            && self.signing_key_version.is_none()
            && self.signing_key.is_none();
        ed25519_complete || bearer_complete
    }

    /// Validates all configuration bounds, pairing completeness, and preview invariants.
    pub fn validate(&self) -> anyhow::Result<()> {
        let auth_present = self.signing_key_version.is_some()
            || self.signing_key.is_some()
            || self.relay_token.is_some()
            || self.relay_token_expires_at.is_some();
        if auth_present && !self.is_paired() {
            anyhow::bail!(
                "cloud notification pairing requires nvr_id and either (signing_key_version + signing_key) or relay_token"
            );
        }
        if self.image_previews_enabled && (!self.enabled || !self.is_paired()) {
            anyhow::bail!(
                "cloud notification image previews require enabled cloud notifications and active pairing"
            );
        }
        if self.encrypted_details_enabled && (!self.enabled || !self.is_paired()) {
            anyhow::bail!(
                "cloud notification encrypted details require enabled cloud notifications and active pairing"
            );
        }
        if self.encrypted_snapshots_enabled && (!self.enabled || !self.is_paired()) {
            anyhow::bail!(
                "cloud notification encrypted snapshots require enabled cloud notifications and active pairing"
            );
        }
        if (self.encrypted_details_enabled || self.encrypted_snapshots_enabled)
            && self.relay_token.is_none()
        {
            anyhow::bail!(
                "cloud notification E2EE features require bearer relay_token pairing mode"
            );
        }
        if let Some(reference) = &self.e2ee_private_key {
            validate_secret_reference(reference, "e2ee_private_key")?;
        }
        anyhow::ensure!(
            self.e2ee_recipients.len() <= MAX_E2EE_RECIPIENTS,
            "cloud notification e2ee_recipients exceeds {MAX_E2EE_RECIPIENTS}"
        );
        for (idx, recipient) in self.e2ee_recipients.iter().enumerate() {
            let parsed = crate::notifications::cloud_e2ee::E2eeRecipient::from_public_key_b64url(
                &recipient.public_key,
            )?;
            anyhow::ensure!(
                parsed.key_id_hex() == recipient.key_id,
                "cloud notification e2ee_recipients key_id mismatch"
            );
            anyhow::ensure!(
                !self.e2ee_recipients[..idx]
                    .iter()
                    .any(|prev| prev.key_id == recipient.key_id),
                "cloud notification e2ee_recipients contains duplicate key_id"
            );
        }
        if let Some(nvr_id) = &self.nvr_id {
            parse_nvr_id(nvr_id)?;
        }
        if let Some(version) = self.signing_key_version {
            anyhow::ensure!(
                version >= 1,
                "cloud notification signing key version must be at least 1"
            );
        }
        if let Some(reference) = &self.signing_key {
            validate_secret_reference(reference, "signing_key")?;
        }
        if let Some(reference) = &self.relay_token {
            validate_secret_reference(reference, "relay_token")?;
        }
        if let Some(expires_at) = self.relay_token_expires_at {
            anyhow::ensure!(
                expires_at > 0,
                "cloud notification relay_token_expires_at must be positive Unix seconds"
            );
        }
        Ok(())
    }

    /// Returns the validated pairing reference when paired.
    pub fn pairing_reference(&self) -> anyhow::Result<Option<PairingReference>> {
        self.validate()?;
        if !self.is_paired() {
            return Ok(None);
        }
        let raw_nvr_id = self
            .nvr_id
            .as_deref()
            .expect("paired settings must have an nvr_id");
        let nvr_id = parse_nvr_id(raw_nvr_id)?;
        let auth = self.relay_token.clone().map_or_else(
            || {
                let signing_key_version = self
                    .signing_key_version
                    .expect("Ed25519 paired settings must have a signing key version");
                let signing_key_reference = self
                    .signing_key
                    .clone()
                    .expect("Ed25519 paired settings must have a signing key reference");
                PairingAuth::Ed25519 {
                    signing_key_version,
                    signing_key_reference,
                }
            },
            |token_reference| PairingAuth::BearerToken {
                token_reference,
                expires_at: self.relay_token_expires_at,
            },
        );
        let service_origin = if super::remote_relay::is_test_loopback_origin_active() {
            super::remote_relay::effective_service_origin()
        } else {
            KEEPPEEK_PUSH_RELAY_ORIGIN.to_owned()
        };
        Ok(Some(PairingReference {
            service_origin,
            nvr_id,
            nvr_id_canonical: Uuid::from_bytes(nvr_id).hyphenated().to_string(),
            auth,
        }))
    }
}

/// Validates a compact ES256 Relay JWT locally without needing the relay signing key.
pub fn parse_and_validate_relay_jwt(
    raw_token: &str,
    expected_nvr_id: &str,
    now_secs: i64,
) -> anyhow::Result<ValidatedRelayJwt> {
    let token = RelayBearerToken::parse(raw_token)?;
    let (header_bytes, payload_bytes) = decode_jwt_segments(token.as_str())?;
    let header: RelayJwtHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| anyhow::anyhow!("relay_token header is invalid JSON"))?;
    anyhow::ensure!(header.alg == "ES256", "relay_token algorithm must be ES256");
    let claims: RelayJwtClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| anyhow::anyhow!("relay_token payload is invalid JSON"))?;
    anyhow::ensure!(
        claims.iss == KEEPPEEK_PUSH_RELAY_ORIGIN,
        "relay_token issuer must match {KEEPPEEK_PUSH_RELAY_ORIGIN}"
    );
    anyhow::ensure!(
        claims.aud == KEEPPEEK_PUSH_RELAY_AUDIENCE,
        "relay_token audience is invalid"
    );
    anyhow::ensure!(
        claims.scope == KEEPPEEK_PUSH_RELAY_SCOPE,
        "relay_token scope must be {KEEPPEEK_PUSH_RELAY_SCOPE}"
    );
    let expected_bytes = parse_nvr_id(expected_nvr_id)?;
    let claim_bytes = parse_nvr_id(&claims.nvr_id)?;
    anyhow::ensure!(
        claim_bytes == expected_bytes,
        "relay_token nvr_id does not match the target NVR"
    );
    anyhow::ensure!(claims.exp > now_secs, "relay_token is expired");
    Ok(ValidatedRelayJwt {
        nvr_id: claim_bytes,
        nvr_id_canonical: Uuid::from_bytes(claim_bytes).hyphenated().to_string(),
        exp: claims.exp,
    })
}

/// Extracts the `exp` claim from a compact JWT payload without echoing token bytes.
pub fn extract_jwt_exp(raw_token: &str) -> Option<i64> {
    let (_, payload_bytes) = decode_jwt_segments(raw_token.trim_ascii()).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&payload_bytes).ok()?;
    value.get("exp").and_then(serde_json::Value::as_i64)
}

/// Returns the stricter (minimum) expiry timestamp between config metadata and JWT `exp`.
pub fn effective_relay_token_expires_at(
    config_exp: Option<i64>,
    jwt_exp: Option<i64>,
) -> Option<i64> {
    match (config_exp, jwt_exp) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

fn decode_jwt_segments(token: &str) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let mut parts = token.split('.');
    let Some(header_b64) = parts.next() else {
        anyhow::bail!("relay_token must have exactly three segments");
    };
    let Some(payload_b64) = parts.next() else {
        anyhow::bail!("relay_token must have exactly three segments");
    };
    let Some(sig_b64) = parts.next() else {
        anyhow::bail!("relay_token must have exactly three segments");
    };
    if parts.next().is_some()
        || header_b64.is_empty()
        || payload_b64.is_empty()
        || sig_b64.is_empty()
    {
        anyhow::bail!("relay_token must have exactly three non-empty segments");
    }
    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64.as_bytes())
        .map_err(|_| anyhow::anyhow!("relay_token header is not valid base64url"))?;
    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| anyhow::anyhow!("relay_token payload is not valid base64url"))?;
    Ok((header_bytes, payload_bytes))
}

/// Parses and validates the `[cloud_notifications]` TOML section without resolving secrets.
pub(super) fn parse_settings(value: toml::Value) -> anyhow::Result<Settings> {
    let settings: Settings = value
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid cloud_notifications settings"))?;
    settings.validate()?;
    Ok(settings)
}

/// Parses a 16-byte NVR identifier encoded as a hyphenated or simple 32-character UUID/hex string.
pub fn parse_nvr_id(value: &str) -> anyhow::Result<[u8; NVR_ID_BYTES]> {
    let trimmed = value.trim();
    let parsed = Uuid::parse_str(trimmed)
        .map_err(|_| anyhow::anyhow!("cloud notification nvr_id must be a valid 16-byte ID"))?;
    Ok(*parsed.as_bytes())
}

/// Validates that a destination is a canonical HTTPS origin without path or credentials.
pub fn validate_service_origin(origin: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !origin.is_empty() && origin.len() <= MAX_SERVICE_ORIGIN_BYTES,
        "cloud notification service origin exceeds allowed length"
    );
    let parsed = Url::parse(origin)
        .map_err(|_| anyhow::anyhow!("cloud notification requires a canonical HTTPS origin"))?;
    anyhow::ensure!(
        parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.path() == "/"
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && parsed.origin().ascii_serialization() == origin,
        "cloud notification requires a canonical HTTPS origin"
    );
    Ok(())
}

fn validate_secret_reference(reference: &str, field_name: &str) -> anyhow::Result<()> {
    let key = reference
        .strip_prefix("{secret:")
        .and_then(|value| value.strip_suffix('}'));
    anyhow::ensure!(
        key.is_some_and(
            |value| value.len() <= MAX_SECRET_KEY_BYTES && super::valid_secret_key(value)
        ),
        "cloud notification {field_name} must use a private secret reference"
    );
    Ok(())
}

fn decode_fixed_32_hex(input: &str) -> Option<[u8; ED25519_SEED_BYTES]> {
    if input.len() != ED25519_SEED_BYTES * 2 || !input.is_ascii() {
        return None;
    }
    let bytes = input.as_bytes();
    let mut output = [0_u8; ED25519_SEED_BYTES];
    for (index, slot) in output.iter_mut().enumerate() {
        let high = hex_nibble(bytes[index * 2])?;
        let low = hex_nibble(bytes[index * 2 + 1])?;
        *slot = (high << 4) | low;
    }
    Some(output)
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        Config, Secrets, config_from_table, load_config, load_configuration_table, update_settings,
        write_configuration_table,
    };
    use std::collections::BTreeMap;

    fn synthetic_jwt(claims: serde_json::Value) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"ES256","kid":"kv-1"}"#);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        format!("{header}.{payload}.c2ln")
    }

    #[test]
    fn defaults_off_and_preserves_secret_reference_without_resolving() {
        let default = Config::default();
        assert!(!default.cloud_notifications.enabled);
        assert!(!default.cloud_notifications.image_previews_enabled);
        assert!(!default.cloud_notifications.encrypted_details_enabled);
        assert!(!default.cloud_notifications.encrypted_snapshots_enabled);
        assert!(!default.cloud_notifications.is_paired());

        let source = toml::from_str(
            r#"
            [cloud_notifications]
            revision = 2
            enabled = true
            image_previews_enabled = false
            nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10"
            signing_key_version = 3
            signing_key = "{secret:CLOUD_SIGNING_KEY}"
            "#,
        )
        .unwrap();
        let canary = "secret-signing-canary-value-1234";
        let secrets = Secrets(BTreeMap::from([(
            "CLOUD_SIGNING_KEY".to_owned(),
            canary.to_owned(),
        )]));
        for secrets in [Secrets::default(), secrets] {
            let config = config_from_table(&source, &secrets).unwrap();
            let serialized = toml::to_string(&config).unwrap();
            assert!(config.cloud_notifications.enabled);
            assert!(!config.cloud_notifications.image_previews_enabled);
            assert!(config.cloud_notifications.is_paired());
            assert_eq!(
                config.cloud_notifications.signing_key.as_deref(),
                Some("{secret:CLOUD_SIGNING_KEY}")
            );
            assert!(serialized.contains("{secret:CLOUD_SIGNING_KEY}"));
            assert!(!serialized.contains(canary));
            let pairing = config
                .cloud_notifications
                .pairing_reference()
                .unwrap()
                .unwrap();
            assert_eq!(pairing.service_origin, KEEPPEEK_PUSH_RELAY_ORIGIN);
            let debug_output = format!("{:?}", config.cloud_notifications);
            assert!(!debug_output.contains("01020304"));
            assert!(!debug_output.contains(canary));
        }
    }

    #[test]
    fn allows_unpaired_stable_nvr_id_and_rejects_service_origin_or_bad_auth() {
        let unpaired = toml::from_str(
            r#"
            [cloud_notifications]
            nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10"
            "#,
        )
        .unwrap();
        let cfg = config_from_table(&unpaired, &Secrets::default()).unwrap();
        assert!(!cfg.cloud_notifications.is_paired());
        assert!(cfg.cloud_notifications.nvr_id.is_some());

        for entry in [
            "enabled = false\nimage_previews_enabled = true",
            "enabled = true\nimage_previews_enabled = true",
            "service_origin = \"https://evil.example\"\nnvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nrelay_token = \"{secret:K}\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nsigning_key_version = 0\nsigning_key = \"{secret:K}\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nsigning_key_version = 1\nsigning_key = \"private-canary\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nsigning_key_version = 1\nsigning_key = \"{secret:K|url}\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nrelay_token = \"private-canary\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nrelay_token = \"{secret:K|url}\"",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nrelay_token = \"{secret:K}\"\nrelay_token_expires_at = 0",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nrelay_token_expires_at = 1800000000",
            "nvr_id = \"0102030405060708090a0b0c0d0e0f10\"\nsigning_key_version = 1\nrelay_token = \"{secret:K}\"",
            "nvr_id = \"not-a-uuid\"\nsigning_key_version = 1\nsigning_key = \"{secret:K}\"",
        ] {
            let root = toml::from_str(&format!("[cloud_notifications]\n{entry}")).unwrap();
            let error = config_from_table(&root, &Secrets::default()).err().unwrap();
            assert!(
                !error.to_string().contains("private-canary"),
                "error leaked private value: {error}"
            );
        }
    }

    #[test]
    fn survives_unrelated_writes_and_validates_signing_seed_parsing() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-cloud-notif-cfg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("config.toml");
        let source = toml::from_str(
            r#"
            unrelated = "keep"

            [cloud_notifications]
            revision = 4
            enabled = true
            image_previews_enabled = true
            nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10"
            signing_key_version = 2
            signing_key = "{secret:CLOUD_SIGNING_KEY}"
            "#,
        )
        .unwrap();
        write_configuration_table(&path, &source).unwrap();
        let mut config = load_config(&path).unwrap();
        config.port = 8089;
        update_settings(&path, &config).unwrap();
        let reloaded = load_configuration_table(&path).unwrap();
        assert_eq!(
            reloaded["cloud_notifications"],
            source["cloud_notifications"]
        );
        assert_eq!(reloaded["unrelated"], source["unrelated"]);

        let raw_seed = [0x5a_u8; 32];
        let b64 = STANDARD.encode(raw_seed);
        let hex = "5a".repeat(32);
        assert_eq!(SigningSeed::parse(&b64).unwrap().as_bytes(), &raw_seed);
        assert_eq!(SigningSeed::parse(&hex).unwrap().as_bytes(), &raw_seed);
        assert!(format!("{:?}", SigningSeed::parse(&b64).unwrap()).contains("redacted"));
        assert!(SigningSeed::parse("short").is_err());

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn bearer_relay_token_mode_validates_jwt_claims_and_expiry() {
        let nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10";
        let now = 1_765_000_000_i64;
        let exp = now + 30 * 86_400;
        let valid_jwt = synthetic_jwt(serde_json::json!({
            "iss": KEEPPEEK_PUSH_RELAY_ORIGIN,
            "aud": KEEPPEEK_PUSH_RELAY_AUDIENCE,
            "scope": KEEPPEEK_PUSH_RELAY_SCOPE,
            "nvr_id": nvr_id,
            "exp": exp,
        }));
        let parsed = parse_and_validate_relay_jwt(&valid_jwt, nvr_id, now).unwrap();
        assert_eq!(parsed.nvr_id_canonical, nvr_id);
        assert_eq!(parsed.exp, exp);
        assert_eq!(extract_jwt_exp(&valid_jwt), Some(exp));
        assert_eq!(
            effective_relay_token_expires_at(Some(exp + 60), Some(exp)),
            Some(exp)
        );
        assert_eq!(
            effective_relay_token_expires_at(Some(exp - 60), Some(exp)),
            Some(exp - 60)
        );

        for bad in [
            synthetic_jwt(serde_json::json!({
                "iss": "https://evil.example",
                "aud": KEEPPEEK_PUSH_RELAY_AUDIENCE,
                "scope": KEEPPEEK_PUSH_RELAY_SCOPE,
                "nvr_id": nvr_id,
                "exp": exp,
            })),
            synthetic_jwt(serde_json::json!({
                "iss": KEEPPEEK_PUSH_RELAY_ORIGIN,
                "aud": "wrong-aud",
                "scope": KEEPPEEK_PUSH_RELAY_SCOPE,
                "nvr_id": nvr_id,
                "exp": exp,
            })),
            synthetic_jwt(serde_json::json!({
                "iss": KEEPPEEK_PUSH_RELAY_ORIGIN,
                "aud": KEEPPEEK_PUSH_RELAY_AUDIENCE,
                "scope": "app_manage",
                "nvr_id": nvr_id,
                "exp": exp,
            })),
            synthetic_jwt(serde_json::json!({
                "iss": KEEPPEEK_PUSH_RELAY_ORIGIN,
                "aud": KEEPPEEK_PUSH_RELAY_AUDIENCE,
                "scope": KEEPPEEK_PUSH_RELAY_SCOPE,
                "nvr_id": "f1f2f3f4-f5f6-f7f8-f9fa-fbfcfdfeff00",
                "exp": exp,
            })),
            synthetic_jwt(serde_json::json!({
                "iss": KEEPPEEK_PUSH_RELAY_ORIGIN,
                "aud": KEEPPEEK_PUSH_RELAY_AUDIENCE,
                "scope": KEEPPEEK_PUSH_RELAY_SCOPE,
                "nvr_id": nvr_id,
                "exp": now,
            })),
        ] {
            let err = parse_and_validate_relay_jwt(&bad, nvr_id, now)
                .err()
                .unwrap();
            assert!(!err.to_string().contains(&bad));
        }

        let source = toml::from_str(
            r#"
            [cloud_notifications]
            revision = 1
            enabled = true
            nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10"
            relay_token = "{secret:KEEPPEEK_PUSH_RELAY_TOKEN}"
            relay_token_expires_at = 1767592000
            "#,
        )
        .unwrap();
        let secrets = Secrets(BTreeMap::from([(
            "KEEPPEEK_PUSH_RELAY_TOKEN".to_owned(),
            valid_jwt.clone(),
        )]));
        let config = config_from_table(&source, &secrets).unwrap();
        let serialized = toml::to_string(&config).unwrap();
        assert!(serialized.contains("{secret:KEEPPEEK_PUSH_RELAY_TOKEN}"));
        assert!(!serialized.contains(&valid_jwt));
        assert!(!format!("{:?}", config.cloud_notifications).contains(&valid_jwt));
    }

    #[test]
    fn pairing_reference_uses_loopback_test_relay_origin_only_when_valid() {
        let mut settings = Settings {
            enabled: true,
            nvr_id: Some("01020304-0506-0708-090a-0b0c0d0e0f10".to_owned()),
            signing_key_version: Some(1),
            signing_key: Some("{secret:CLOUD_SIGNING_KEY}".to_owned()),
            ..Settings::default()
        };
        let env_name = super::super::remote_relay::TEST_RELAY_LOOPBACK_ORIGIN_ENV;
        let previous = std::env::var_os(env_name);

        // SAFETY: Scoped test mutation of process env var; restored before exit.
        unsafe {
            std::env::set_var(env_name, "http://127.0.0.1:18080/");
        }
        assert_eq!(
            settings
                .pairing_reference()
                .unwrap()
                .unwrap()
                .service_origin,
            "http://127.0.0.1:18080"
        );

        unsafe {
            std::env::set_var(env_name, "http://example.com:18080");
        }
        assert_eq!(
            settings
                .pairing_reference()
                .unwrap()
                .unwrap()
                .service_origin,
            KEEPPEEK_PUSH_RELAY_ORIGIN
        );

        settings.enabled = false;
        unsafe {
            if let Some(val) = previous {
                std::env::set_var(env_name, val);
            } else {
                std::env::remove_var(env_name);
            }
        }
    }
}
