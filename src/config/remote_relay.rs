//! Configuration for optional outbound remote relay signaling (`[remote_relay]`).
//!
//! Settings live under `[remote_relay]` in `config.toml` and default to disabled.
//! Keep relay bearer tokens and Ed25519 private keys as `{secret:KEY}` references.

use serde::{Deserialize, Serialize};
use url::Url;

/// Hardcoded HTTPS origin of the remote relay signaling service.
pub const KEEPPEEK_REMOTE_RELAY_ORIGIN: &str = "https://keeppeek.app";
/// Environment variable overriding the relay origin for local loopback tests only.
pub const TEST_RELAY_LOOPBACK_ORIGIN_ENV: &str = "KEEPPEEK_TEST_RELAY_LOOPBACK_ORIGIN";
/// Default keepalive interval in seconds for outbound WebSocket signaling.
pub const DEFAULT_KEEPALIVE_SECS: u32 = 35;
/// Minimum allowed keepalive interval in seconds.
pub const MIN_KEEPALIVE_SECS: u32 = 30;
/// Maximum allowed keepalive interval in seconds.
pub const MAX_KEEPALIVE_SECS: u32 = 45;
/// Maximum length of the HTTPS relay service origin.
pub const MAX_SERVICE_ORIGIN_BYTES: usize = 512;
/// Maximum number of static STUN/TURN URIs allowed in `[remote_relay]`.
pub const MAX_STATIC_ICE_SERVERS: usize = 16;
/// Default secret reference for the relay bearer token.
pub const DEFAULT_RELAY_TOKEN_SECRET_KEY: &str = "REMOTE_RELAY_TOKEN";
/// Default secret reference for the recorder Ed25519 private key.
pub const DEFAULT_NVR_ED25519_KEY_SECRET_KEY: &str = "REMOTE_RELAY_NVR_ED25519_KEY";

/// Static STUN/TURN server entry configured under `[[remote_relay.ice_servers]]`.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StaticIceServer {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl std::fmt::Debug for StaticIceServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticIceServer")
            .field("urls", &self.urls)
            .field("username_configured", &self.username.is_some())
            .field("credential_configured", &self.credential.is_some())
            .finish()
    }
}

/// Configuration persisted under `[remote_relay]` in `config.toml`.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvr_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nvr_ed25519_key: Option<String>,
    #[serde(default = "default_keepalive_secs")]
    pub keepalive_secs: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ice_servers: Vec<StaticIceServer>,
}

const fn default_keepalive_secs() -> u32 {
    DEFAULT_KEEPALIVE_SECS
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: 0,
            enabled: false,
            nvr_id: None,
            relay_token: None,
            nvr_ed25519_key: None,
            keepalive_secs: DEFAULT_KEEPALIVE_SECS,
            ice_servers: Vec::new(),
        }
    }
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRelaySettings")
            .field("revision", &self.revision)
            .field("enabled", &self.enabled)
            .field("nvr_id", &self.nvr_id)
            .field("relay_token_configured", &self.relay_token.is_some())
            .field(
                "nvr_ed25519_key_configured",
                &self.nvr_ed25519_key.is_some(),
            )
            .field("keepalive_secs", &self.keepalive_secs)
            .field("ice_server_count", &self.ice_servers.len())
            .finish()
    }
}

impl Settings {
    /// Clamps `keepalive_secs` into the supported `30..=45` range.
    #[must_use]
    pub const fn clamped_keepalive_secs(&self) -> u32 {
        if self.keepalive_secs < MIN_KEEPALIVE_SECS {
            MIN_KEEPALIVE_SECS
        } else if self.keepalive_secs > MAX_KEEPALIVE_SECS {
            MAX_KEEPALIVE_SECS
        } else {
            self.keepalive_secs
        }
    }

    /// Validates `[remote_relay]` settings and secret-reference requirements.
    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(token) = &self.relay_token {
            anyhow::ensure!(
                super::contains_secret_reference(token),
                "remote_relay.relay_token must use a {{secret:KEY}} reference"
            );
        }
        if let Some(key) = &self.nvr_ed25519_key {
            anyhow::ensure!(
                super::contains_secret_reference(key),
                "remote_relay.nvr_ed25519_key must use a {{secret:KEY}} reference"
            );
        }
        anyhow::ensure!(
            self.ice_servers.len() <= MAX_STATIC_ICE_SERVERS,
            "remote_relay.ice_servers exceeds {MAX_STATIC_ICE_SERVERS} entries"
        );
        for server in &self.ice_servers {
            anyhow::ensure!(!server.urls.is_empty(), "ice_servers entry has empty urls");
            for raw_url in &server.urls {
                validate_ice_uri_scheme(raw_url)?;
            }
            if let Some(cred) = &server.credential {
                anyhow::ensure!(
                    super::contains_secret_reference(cred),
                    "remote_relay.ice_servers credential must use a {{secret:KEY}} reference"
                );
            }
        }
        Ok(())
    }

    /// Returns true when the recorder has an ID and secret references.
    #[must_use]
    pub const fn is_paired(&self) -> bool {
        self.nvr_id.is_some() && self.relay_token.is_some() && self.nvr_ed25519_key.is_some()
    }
}

/// Parses and validates `[remote_relay]` from raw TOML without resolving secret values.
pub fn parse_settings(value: toml::Value) -> anyhow::Result<Settings> {
    let mut settings: Settings = value.try_into()?;
    settings.keepalive_secs = settings.clamped_keepalive_secs();
    settings.validate()?;
    Ok(settings)
}

/// Validates that `origin` is a canonical `https://` origin without path, query, or fragment.
pub fn validate_service_origin(origin: &str) -> anyhow::Result<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    anyhow::ensure!(
        !trimmed.is_empty() && trimmed.len() <= MAX_SERVICE_ORIGIN_BYTES,
        "remote_relay.service_origin is empty or exceeds {MAX_SERVICE_ORIGIN_BYTES} bytes"
    );
    let url = Url::parse(trimmed)?;
    anyhow::ensure!(
        url.scheme() == "https",
        "remote_relay.service_origin must use https://"
    );
    anyhow::ensure!(url.host_str().is_some(), "service_origin requires a host");
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none(),
        "service_origin must not contain credentials"
    );
    anyhow::ensure!(
        matches!(url.path(), "" | "/") && url.query().is_none() && url.fragment().is_none(),
        "service_origin must not contain a path, query, or fragment"
    );
    Ok(trimmed.to_owned())
}

/// Parses an `http://` loopback origin with an explicit port for local integration tests.
#[must_use]
pub fn parse_test_loopback_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.len() > MAX_SERVICE_ORIGIN_BYTES {
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    if url.scheme() != "http" {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return None;
    }
    let port = url.port()?;
    Some(format!("http://{host}:{port}"))
}

/// Returns the active relay origin, allowing a loopback `http://` test override via env var.
#[must_use]
pub fn effective_service_origin() -> String {
    std::env::var(TEST_RELAY_LOOPBACK_ORIGIN_ENV)
        .ok()
        .as_deref()
        .and_then(parse_test_loopback_origin)
        .unwrap_or_else(|| KEEPPEEK_REMOTE_RELAY_ORIGIN.to_owned())
}

/// Returns true when a valid loopback test relay origin override is configured.
#[must_use]
pub fn is_test_loopback_origin_active() -> bool {
    std::env::var(TEST_RELAY_LOOPBACK_ORIGIN_ENV)
        .ok()
        .as_deref()
        .and_then(parse_test_loopback_origin)
        .is_some()
}

/// Checks that an ICE server URI uses only `stun:`, `turn:`, or `turns:`.
pub fn validate_ice_uri_scheme(raw: &str) -> anyhow::Result<()> {
    let lower = raw.trim().to_ascii_lowercase();
    anyhow::ensure!(
        lower.starts_with("stun:") || lower.starts_with("turn:") || lower.starts_with("turns:"),
        "ICE server URI must start with stun:, turn:, or turns:"
    );
    Ok(())
}

/// Returns the default `{secret:...}` reference for the relay bearer token.
#[must_use]
pub fn default_relay_token_ref() -> String {
    format!("{{secret:{DEFAULT_RELAY_TOKEN_SECRET_KEY}}}")
}

/// Returns the default `{secret:...}` reference for the recorder Ed25519 key.
#[must_use]
pub fn default_nvr_ed25519_key_ref() -> String {
    format!("{{secret:{DEFAULT_NVR_ED25519_KEY_SECRET_KEY}}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_settings_and_clamps_keepalive() {
        let raw: toml::Value = toml::from_str(
            r#"
enabled = true
nvr_id = "nvr-123"
relay_token = "{secret:REMOTE_RELAY_TOKEN}"
nvr_ed25519_key = "{secret:REMOTE_RELAY_NVR_ED25519_KEY}"
keepalive_secs = 10
"#,
        )
        .unwrap();
        let parsed = parse_settings(raw).unwrap();
        assert_eq!(parsed.keepalive_secs, 30);
        assert!(parsed.is_paired());
        assert_eq!(
            validate_service_origin("https://keeppeek.app/").unwrap(),
            KEEPPEEK_REMOTE_RELAY_ORIGIN
        );
    }

    #[test]
    fn rejects_service_origin_and_plaintext_secret() {
        let custom_origin: toml::Value = toml::from_str(
            r#"
enabled = true
service_origin = "https://evil.example"
"#,
        )
        .unwrap();
        assert!(parse_settings(custom_origin).is_err());

        let plaintext_token: toml::Value = toml::from_str(
            r#"
enabled = true
relay_token = "raw-token"
"#,
        )
        .unwrap();
        assert!(parse_settings(plaintext_token).is_err());
    }

    #[test]
    fn parses_only_strict_loopback_http_test_origins() {
        assert_eq!(
            parse_test_loopback_origin("http://127.0.0.1:8080/").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            parse_test_loopback_origin("http://localhost:9000").as_deref(),
            Some("http://localhost:9000")
        );
        assert_eq!(
            parse_test_loopback_origin("http://[::1]:9001").as_deref(),
            Some("http://[::1]:9001")
        );
        for rejected in [
            "https://127.0.0.1:8080",
            "http://127.0.0.1",
            "http://192.168.1.10:8080",
            "http://example.com:8080",
            "http://user:pass@127.0.0.1:8080",
            "http://127.0.0.1:8080/path",
            "http://127.0.0.1:8080?a=1",
            "http://127.0.0.1:8080#frag",
        ] {
            assert_eq!(parse_test_loopback_origin(rejected), None, "{rejected}");
        }
    }
}
