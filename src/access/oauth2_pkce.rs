//! Minimal OAuth 2.0 Authorization Code + PKCE S256 primitives (RFC 6749 and RFC 7636).

use std::fmt;

use anyhow::{Result, ensure};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rand::RngExt as _;
use sha2::{Digest as _, Sha256};
use url::Url;
use zeroize::{Zeroize, Zeroizing};

const CSRF_RANDOM_BYTES: usize = 16;
const PKCE_VERIFIER_RANDOM_BYTES: usize = 32;
const PKCE_VERIFIER_LEN_MIN: usize = 43;
const PKCE_VERIFIER_LEN_MAX: usize = 128;
const MAX_SCOPES: usize = 32;
const MAX_SCOPE_BYTES: usize = 128;

const _: () = {
    assert!(CSRF_RANDOM_BYTES >= 16);
    assert!(PKCE_VERIFIER_RANDOM_BYTES >= 32);
    assert!(PKCE_VERIFIER_LEN_MIN == 43);
    assert!(PKCE_VERIFIER_LEN_MAX == 128);
};

/// Single-use random token for OAuth 2.0 `state` and OIDC `nonce` parameters.
pub struct CsrfToken(String);

impl CsrfToken {
    #[cfg(test)]
    pub const fn new(secret: String) -> Self {
        Self(secret)
    }

    pub fn new_random() -> Self {
        let mut bytes = [0_u8; CSRF_RANDOM_BYTES];
        rand::rng().fill(&mut bytes);
        let encoded = URL_SAFE_NO_PAD.encode(bytes);
        bytes.zeroize();
        Self(encoded)
    }

    pub const fn secret(&self) -> &String {
        &self.0
    }
}

impl fmt::Debug for CsrfToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CsrfToken([REDACTED])")
    }
}

impl Drop for CsrfToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Bearer access token returned by an OIDC token endpoint.
pub struct AccessToken(String);

impl AccessToken {
    pub const fn new(secret: String) -> Self {
        Self(secret)
    }

    pub const fn secret(&self) -> &String {
        &self.0
    }
}

impl fmt::Debug for AccessToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AccessToken([REDACTED])")
    }
}

impl Drop for AccessToken {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Secret PKCE code verifier held across an authorization redirect (RFC 7636 §4.1).
pub struct PkceCodeVerifier(String);

impl PkceCodeVerifier {
    #[cfg(test)]
    pub const fn new(secret: String) -> Self {
        Self(secret)
    }

    pub const fn secret(&self) -> &String {
        &self.0
    }
}

impl fmt::Debug for PkceCodeVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PkceCodeVerifier([REDACTED])")
    }
}

impl Drop for PkceCodeVerifier {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// S256 PKCE code challenge derived from a [`PkceCodeVerifier`] (RFC 7636 §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PkceCodeChallenge(String);

impl PkceCodeChallenge {
    pub fn new_random_sha256() -> (Self, PkceCodeVerifier) {
        let mut bytes = [0_u8; PKCE_VERIFIER_RANDOM_BYTES];
        rand::rng().fill(&mut bytes);
        let verifier = PkceCodeVerifier(URL_SAFE_NO_PAD.encode(bytes));
        bytes.zeroize();
        let challenge = Self::from_code_verifier_sha256(&verifier);
        (challenge, verifier)
    }

    pub fn from_code_verifier_sha256(verifier: &PkceCodeVerifier) -> Self {
        Self(URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.secret().as_bytes())))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Checks RFC 7636 §4.1 length (43..=128) and unreserved ASCII character constraints.
pub(super) fn is_valid_pkce_verifier(value: &str) -> bool {
    (PKCE_VERIFIER_LEN_MIN..=PKCE_VERIFIER_LEN_MAX).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
}

// ponytail: Supports only Authorization Code + PKCE S256 + Basic client auth required by KeepPeek
// OIDC; add token refresh or client_secret_post only if a provider flow ever requires them.
pub(super) fn build_authorization_url(
    authorization_url: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &[String],
    nonce: &CsrfToken,
    challenge: &PkceCodeChallenge,
) -> Result<(Url, CsrfToken)> {
    ensure!(!client_id.is_empty(), "OIDC client_id must not be empty");
    ensure!(scopes.len() <= MAX_SCOPES, "OIDC scope count exceeds limit");
    let mut url = Url::parse(authorization_url)?;
    ensure!(
        url.fragment().is_none(),
        "OIDC authorization URL must not have a fragment"
    );
    let parsed_redirect = Url::parse(redirect_uri)?;
    ensure!(
        parsed_redirect.fragment().is_none(),
        "OIDC redirect URI must not have a fragment"
    );

    let mut scope_list = String::from("openid");
    for scope in scopes {
        if scope == "openid" {
            continue;
        }
        ensure!(
            !scope.is_empty()
                && scope.len() <= MAX_SCOPE_BYTES
                && scope
                    .bytes()
                    .all(|byte| (0x21..=0x7e).contains(&byte) && !matches!(byte, b'"' | b'\\')),
            "invalid OIDC scope token"
        );
        scope_list.push(' ');
        scope_list.push_str(scope);
    }

    let state = CsrfToken::new_random();
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("state", state.secret())
        .append_pair("code_challenge", challenge.as_str())
        .append_pair("code_challenge_method", "S256")
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", &scope_list)
        .append_pair("nonce", nonce.secret());
    Ok((url, state))
}

/// Encodes `client_id` and `client_secret` per RFC 6749 §2.3.1 (`application/x-www-form-urlencoded`
/// before Base64 HTTP Basic encoding).
pub(super) fn encode_client_secret_basic(
    client_id: &str,
    client_secret: &str,
) -> Zeroizing<String> {
    let encoded_id: String = url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
    let encoded_secret = Zeroizing::new(
        url::form_urlencoded::byte_serialize(client_secret.as_bytes()).collect::<String>(),
    );
    let combined = Zeroizing::new(format!("{encoded_id}:{}", encoded_secret.as_str()));
    Zeroizing::new(format!("Basic {}", STANDARD.encode(combined.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b_vector_and_redacts_debug() {
        let verifier =
            PkceCodeVerifier::new("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".to_owned());
        assert!(is_valid_pkce_verifier(verifier.secret()));
        let challenge = PkceCodeChallenge::from_code_verifier_sha256(&verifier);
        assert_eq!(
            challenge.as_str(),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert!(!format!("{verifier:?}").contains("dBjftJeZ4CVP"));

        let (random_challenge, random_verifier) = PkceCodeChallenge::new_random_sha256();
        assert!(is_valid_pkce_verifier(random_verifier.secret()));
        assert_eq!(
            PkceCodeChallenge::from_code_verifier_sha256(&random_verifier),
            random_challenge
        );
        assert!(!is_valid_pkce_verifier("short"));
        assert!(!is_valid_pkce_verifier(&"a".repeat(129)));
    }

    #[test]
    fn client_secret_basic_urlencodes_before_base64_per_rfc6749() {
        assert_eq!(
            encode_client_secret_basic("aaa", "bbb").as_str(),
            "Basic YWFhOmJiYg=="
        );
        // RFC 6749 §2.3.1 example: client_id `s6BhdRkqt3`, secret `7Fjfp0ZBr1KtDRbnfVdmIw`
        // plus special characters `a:b` -> `a%3Ab`.
        assert_eq!(
            encode_client_secret_basic("a:b", "c+d").as_str(),
            format!("Basic {}", STANDARD.encode(b"a%3Ab:c%2Bd"))
        );
    }
}
