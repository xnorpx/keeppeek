//! Parses bounded discovery responses and exchanges authorization codes through OAuth 2.0 PKCE.

use super::{Exchange, Oidc, ProviderUnavailable};
use crate::access::{
    oauth2_pkce::{AccessToken, encode_client_secret_basic, is_valid_pkce_verifier},
    oidc_transport::{Policy, Transport},
};
use anyhow::{Result, anyhow, ensure};
use jsonwebtoken::jwk::JwkSet;
use serde::{Deserialize, de::DeserializeOwned};
use std::fmt;
use url::Url;
use zeroize::Zeroize;

#[derive(Deserialize)]
pub(super) struct Metadata {
    issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub id_token_signing_alg_values_supported: Vec<String>,
    response_types_supported: Vec<String>,
    subject_types_supported: Vec<String>,
    code_challenge_methods_supported: Option<Vec<String>>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

impl Metadata {
    pub(super) fn discover(config: &Oidc, transport: &Transport) -> Result<(Self, JwkSet)> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            config.issuer.trim_end_matches('/')
        );
        let metadata: Self = fetch(transport, &url)?;
        ensure!(
            metadata.issuer == config.issuer,
            "OIDC discovery issuer mismatch"
        );
        let policy = Policy::new(config)?;
        for endpoint in [
            &metadata.authorization_endpoint,
            &metadata.token_endpoint,
            &metadata.jwks_uri,
        ] {
            policy.endpoint(endpoint)?;
        }
        ensure!(
            metadata
                .response_types_supported
                .iter()
                .any(|value| value == "code"),
            "OIDC code flow is unavailable"
        );
        ensure!(
            metadata
                .subject_types_supported
                .iter()
                .any(|value| matches!(value.as_str(), "public" | "pairwise")),
            "OIDC subject type is unavailable"
        );
        ensure!(
            metadata
                .code_challenge_methods_supported
                .as_ref()
                .is_none_or(|values| values.iter().any(|value| value == "S256")),
            "OIDC S256 is unavailable"
        );
        if config.client_secret.is_some() {
            ensure!(
                metadata
                    .token_endpoint_auth_methods_supported
                    .as_ref()
                    .is_none_or(|values| values.iter().any(|value| value == "client_secret_basic")),
                "OIDC client authentication is unavailable"
            );
        }
        ensure!(
            metadata
                .id_token_signing_alg_values_supported
                .iter()
                .any(|value| matches!(value.as_str(), "RS256" | "PS256" | "ES256" | "EdDSA")),
            "OIDC signing algorithm is unavailable"
        );
        let keys = fetch_keys(transport, &metadata.jwks_uri)?;
        Ok((metadata, keys))
    }
}

fn has_json_content_type(headers: &ureq::http::HeaderMap) -> bool {
    let content_type = headers
        .get("Content-Type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    content_type
        .split(';')
        .next()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

fn fetch<T: DeserializeOwned>(transport: &Transport, url: &str) -> Result<T> {
    let request = ureq::http::Request::builder()
        .uri(url)
        .header("Accept", "application/json")
        .body(vec![])
        .map_err(|_| anyhow!("invalid OIDC discovery request"))?;
    let response = transport
        .request(request)
        .map_err(|_| anyhow!(ProviderUnavailable))?;
    ensure!(
        response.status() == ureq::http::StatusCode::OK,
        "OIDC discovery failed"
    );
    ensure!(
        has_json_content_type(response.headers()),
        "invalid OIDC discovery content type"
    );
    serde_json::from_slice(response.body()).map_err(|_| anyhow!("invalid OIDC discovery response"))
}

pub(super) fn fetch_keys(transport: &Transport, url: &str) -> Result<JwkSet> {
    let keys: JwkSet = fetch(transport, url)?;
    ensure!(
        !keys.keys.is_empty() && keys.keys.len() <= 32,
        "OIDC key count is invalid"
    );
    Ok(keys)
}

pub(super) struct TokenExchangeResponse {
    pub access_token: AccessToken,
    pub id_token: String,
}

impl fmt::Debug for TokenExchangeResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenExchangeResponse")
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct RawTokenResponse {
    access_token: String,
    token_type: String,
    id_token: String,
}

impl Drop for RawTokenResponse {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.id_token.zeroize();
    }
}

pub(super) fn exchange(
    config: &Oidc,
    endpoint: &str,
    transport: &Transport,
    input: Exchange<'_>,
) -> Result<TokenExchangeResponse> {
    let parsed_endpoint =
        Url::parse(endpoint).map_err(|_| anyhow!("invalid OIDC token endpoint"))?;
    ensure!(
        parsed_endpoint.fragment().is_none(),
        "invalid OIDC token endpoint"
    );
    let parsed_redirect =
        Url::parse(&config.redirect_uri).map_err(|_| anyhow!("invalid OIDC redirect URI"))?;
    ensure!(
        parsed_redirect.fragment().is_none(),
        "invalid OIDC redirect URI"
    );
    ensure!(
        is_valid_pkce_verifier(input.verifier.secret()),
        "OIDC code exchange failed"
    );

    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", "authorization_code")
        .append_pair("code", input.code)
        .append_pair("redirect_uri", &config.redirect_uri)
        .append_pair("code_verifier", input.verifier.secret());
    if config.client_secret.is_none() {
        form.append_pair("client_id", &config.client_id);
    }
    let body = form.finish().into_bytes();

    let mut builder = ureq::http::Request::builder()
        .method("POST")
        .uri(endpoint)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded");
    if let Some(secret) = &config.client_secret {
        let auth_header = encode_client_secret_basic(&config.client_id, secret);
        builder = builder.header("Authorization", auth_header.as_str());
    }
    let request = builder
        .body(body)
        .map_err(|_| anyhow!("OIDC code exchange failed"))?;

    let response = transport
        .request(request)
        .map_err(|_| anyhow!(ProviderUnavailable))?;
    ensure!(
        response.status() == ureq::http::StatusCode::OK
            && has_json_content_type(response.headers()),
        "OIDC code exchange failed"
    );
    let mut parsed: RawTokenResponse = serde_json::from_slice(response.body())
        .map_err(|_| anyhow!("OIDC code exchange failed"))?;
    ensure!(
        parsed.token_type.eq_ignore_ascii_case("bearer")
            && !parsed.access_token.is_empty()
            && !parsed.id_token.is_empty(),
        "OIDC code exchange failed"
    );
    Ok(TokenExchangeResponse {
        access_token: AccessToken::new(std::mem::take(&mut parsed.access_token)),
        id_token: std::mem::take(&mut parsed.id_token),
    })
}

#[cfg(test)]
#[path = "oidc_protocol_tests.rs"]
mod tests;
