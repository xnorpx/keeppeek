//! Standalone authentication browser E2E fixture binary compiled without unit tests.

#[allow(dead_code)]
#[path = "../src/access/oidc_fixture.rs"]
pub mod oidc_fixture;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{
    Algorithm, EncodingKey, Header,
    jwk::{Jwk, JwkSet},
};
use keeppeek::server::authentication_browser_fixture::{BrowserOidcServer, run_browser_fixture};
use oidc_fixture::{Fixture, Request, Response};
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// Public test-only key from openidconnect's Ed25519 verification fixture.
const SIGNING_KEY_DER: &str = "MC4CAQAwBQYDK2VwBCIEICWeYPLxoZKHZlQ6rkBi11E9JwchynXtljATLqym/XS9";

#[derive(Default)]
struct BrowserProviderState {
    origin: String,
    browser_origin: String,
    browser_group: String,
    nonce: String,
    challenge: String,
    code_used: bool,
    outage: bool,
    now_ms: Option<i64>,
}

fn sign_token(claims: &serde_json::Value) -> (String, JwkSet) {
    let bytes = STANDARD.decode(SIGNING_KEY_DER).unwrap();
    let key = EncodingKey::from_ed_der(&bytes);
    let mut jwk = Jwk::from_encoding_key(&key, Algorithm::EdDSA).unwrap();
    jwk.common.key_id = Some("fixture-0".into());
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = jwk.common.key_id.clone();
    let token = jsonwebtoken::encode(&header, claims, &key).unwrap();
    (token, JwkSet { keys: vec![jwk] })
}

fn base_claims() -> serde_json::Value {
    serde_json::json!({
        "iss": "https://identity.example",
        "aud": "keeppeek",
        "sub": "synthetic-provider-subject-private",
        "iat": 1_800_000_000,
        "exp": 1_800_000_120,
        "nonce": "synthetic-nonce",
        "groups": ["viewers"],
        "name": "Fixture User",
        "at_hash": URL_SAFE_NO_PAD.encode(&Sha512::digest(b"synthetic-access-token")[..32]),
    })
}

fn serve_oidc(state: &mut BrowserProviderState, request: Request) -> Response {
    if state.outage {
        return Response {
            status: 503,
            headers: vec![],
            body: b"private upstream failure".to_vec(),
        };
    }
    if request.path.starts_with("/authorize?") {
        return authorize_browser(state, &request.path);
    }
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/.well-known/openid-configuration") => Response::json(&serde_json::json!({
            "issuer": state.origin,
            "authorization_endpoint": format!("{}/authorize", state.origin),
            "token_endpoint": format!("{}/token", state.origin),
            "jwks_uri": format!("{}/jwks", state.origin),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["EdDSA"],
            "code_challenge_methods_supported": ["S256"],
        })),
        ("GET", "/jwks") => {
            Response::json(&serde_json::to_value(sign_token(&base_claims()).1).unwrap())
        }
        ("POST", "/token") => exchange_token(state, &request),
        _ => Response {
            status: 404,
            headers: vec![],
            body: vec![],
        },
    }
}

fn authorize_browser(state: &mut BrowserProviderState, path: &str) -> Response {
    let url = url::Url::parse(&format!("{}{path}", state.origin)).unwrap();
    let query: HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        query["redirect_uri"],
        format!("{}/auth/callback", state.browser_origin)
    );
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["client_id"], "keeppeek");
    state.nonce.clone_from(&query["nonce"]);
    state.challenge.clone_from(&query["code_challenge"]);
    state.now_ms = Some(chrono::Utc::now().timestamp_millis());
    state.code_used = false;
    let mut callback = url::Url::parse(&format!("{}/auth/callback", state.browser_origin)).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", "synthetic-code")
        .append_pair("state", &query["state"]);
    Response {
        status: 303,
        headers: vec![
            ("Location".into(), callback.into()),
            ("Referrer-Policy".into(), "no-referrer".into()),
        ],
        body: vec![],
    }
}

fn exchange_token(state: &mut BrowserProviderState, request: &Request) -> Response {
    assert!(
        request
            .headers
            .get("content-type")
            .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"))
    );
    let values: HashMap<_, _> = url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect();
    let verifier = values.get("code_verifier").map_or("", String::as_str);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let expected_redirect = format!("{}/auth/callback", state.browser_origin);
    let valid = !state.code_used
        && values
            .get("code")
            .is_some_and(|code| code == "synthetic-code")
        && values
            .get("grant_type")
            .is_some_and(|grant| grant == "authorization_code")
        && values
            .get("client_id")
            .is_some_and(|client| client == "keeppeek")
        && values
            .get("redirect_uri")
            .is_some_and(|uri| uri == &expected_redirect)
        && challenge == state.challenge;
    if !valid {
        return Response {
            status: 400,
            headers: vec![],
            body: br#"{"error":"invalid_grant"}"#.to_vec(),
        };
    }
    state.code_used = true;
    let mut claims = base_claims();
    claims["iss"] = state.origin.clone().into();
    claims["nonce"] = state.nonce.clone().into();
    claims["groups"] = serde_json::json!([state.browser_group]);
    if let Some(now_ms) = state.now_ms {
        claims["iat"] = (now_ms / 1_000).into();
        claims["exp"] = (now_ms / 1_000 + 120).into();
    }
    let id_token = sign_token(&claims).0;
    Response::json(&serde_json::json!({
        "access_token": "synthetic-access-token",
        "token_type": "Bearer",
        "expires_in": 120,
        "id_token": id_token,
    }))
}

fn write_private_pem(path: &Path, content: &str) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).unwrap();
    file.write_all(content.as_bytes()).unwrap();
    file.sync_all().unwrap();
}

fn write_browser_certificate(directory: &Path) -> (PathBuf, PathBuf) {
    let (cert, key) = test_tapo::generate_self_signed_p256(vec!["127.0.0.1".into()]).unwrap();
    let certificate_path = directory.join("tls-cert.pem");
    let key_path = directory.join("tls-key.pem");
    write_private_pem(&certificate_path, &cert.pem());
    write_private_pem(&key_path, key.pkcs8_pem());
    (certificate_path, key_path)
}

fn run() {
    let origin = std::env::var("KEEPPEEK_AUTH_E2E_ORIGIN").expect("browser origin is required");
    let state = Arc::new(Mutex::new(BrowserProviderState {
        browser_origin: origin.clone(),
        browser_group: "viewers".into(),
        ..Default::default()
    }));
    let server_state = state.clone();
    let fixture =
        Fixture::for_browser(move |request| serve_oidc(&mut server_state.lock().unwrap(), request));
    let issuer = fixture.origin.clone();
    let ca_certificate_der = fixture.certificate.der().to_vec();
    state.lock().unwrap().origin.clone_from(&issuer);
    let oidc_server = BrowserOidcServer {
        issuer,
        ca_certificate_der,
        set_mode: Box::new(move |available, administrator| {
            let _keep_alive = &fixture;
            let mut guard = state.lock().unwrap();
            guard.outage = !available;
            guard.browser_group = if administrator {
                "administrators".into()
            } else {
                "viewers".into()
            };
        }),
    };
    run_browser_fixture(origin, oidc_server, write_browser_certificate);
}

fn main() {
    // Debug catalog initialization exceeds the default 1 MiB Windows main-thread stack.
    std::thread::Builder::new()
        .name("auth-e2e-fixture".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(run)
        .expect("spawn auth fixture thread")
        .join()
        .expect("auth fixture thread panicked");
}
