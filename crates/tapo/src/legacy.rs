//! Sans-I/O legacy Tapo HTTPS protocol, `securePassthrough`, `multipleRequest`, and `controlChild`.

use std::collections::BTreeMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::credentials::CameraCredentials;
use crate::crypto::{
    HashAlgorithm, LegacySessionKeys, compute_digest_passwd, compute_tapo_tag,
    decrypt_secure_passthrough, derive_legacy_session_keys, encrypt_secure_passthrough,
    legacy_old_password_hash, validate_device_confirm,
};
use crate::error::{Error, ErrorKind};
use crate::{BATCH_MAX, JSON_BODY_MAX, JSON_DEPTH_MAX};

/// Next step required after sending the initial legacy login request.
#[derive(Debug)]
pub enum LoginStep1Outcome {
    /// Camera returned a challenge requiring a second `digest_passwd` login request.
    NeedDigestPasswd {
        /// Second-step login JSON payload to transmit.
        request: Value,
        /// Server nonce used to derive session keys after step 2 succeeds.
        device_nonce: String,
        /// Password digest algorithm proven by `device_confirm`.
        algorithm: HashAlgorithm,
    },
    /// Older firmware authenticated directly on step 1 without `securePassthrough`.
    Authenticated {
        /// Session token returned by the device.
        stok: Zeroizing<String>,
    },
}

/// Authenticated legacy HTTPS session state for one physical Tapo device.
pub struct LegacySession {
    stok: Zeroizing<String>,
    seq: Option<u64>,
    keys: Option<LegacySessionKeys>,
    cnonce: Option<Zeroizing<String>>,
    algorithm: HashAlgorithm,
    secure: bool,
}

impl LegacySession {
    /// Creates an old-style unencrypted HTTPS session with an active `stok`.
    #[must_use]
    pub const fn new_unencrypted(stok: Zeroizing<String>) -> Self {
        Self {
            stok,
            seq: None,
            keys: None,
            cnonce: None,
            algorithm: HashAlgorithm::Md5,
            secure: false,
        }
    }

    /// Creates an `encrypt_type=3` `securePassthrough` session.
    #[must_use]
    pub const fn new_secure(
        stok: Zeroizing<String>,
        start_seq: u64,
        keys: LegacySessionKeys,
        cnonce: Zeroizing<String>,
        algorithm: HashAlgorithm,
    ) -> Self {
        Self {
            stok,
            seq: Some(start_seq),
            keys: Some(keys),
            cnonce: Some(cnonce),
            algorithm,
            secure: true,
        }
    }

    /// Returns whether this session wraps calls in `securePassthrough`.
    #[must_use]
    pub const fn is_secure(&self) -> bool {
        self.secure
    }

    /// Returns the active negotiated password digest algorithm.
    #[must_use]
    pub const fn algorithm(&self) -> HashAlgorithm {
        self.algorithm
    }

    /// Returns the current sequence counter when using `securePassthrough`.
    #[must_use]
    pub const fn current_seq(&self) -> Option<u64> {
        self.seq
    }

    /// Returns the relative HTTP path `/stok=<token>/ds` for authenticated requests.
    #[must_use]
    pub fn ds_path(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("/stok={}/ds", self.stok.as_str()))
    }

    /// Encrypts (when secure) and frames an inner JSON request, advancing `seq` once.
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] if the serialized body exceeds [`JSON_BODY_MAX`],
    /// or [`ErrorKind::SessionExpired`] if sequence numbers are exhausted.
    pub fn prepare_request(
        &mut self,
        inner: &Value,
        credentials: &CameraCredentials,
    ) -> Result<PreparedWireRequest, Error> {
        let inner_bytes = serialize_bounded_json(inner)?;
        if !self.secure {
            return Ok(PreparedWireRequest {
                path: self.ds_path(),
                seq_header: None,
                tapo_tag: None,
                body: inner_bytes,
            });
        }
        let seq = self
            .seq
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        let next_seq = seq
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        let cnonce = self
            .cnonce
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;

        let ciphertext = encrypt_secure_passthrough(keys, &inner_bytes)?;
        let wire_value = json!({
            "method": "securePassthrough",
            "params": { "request": BASE64.encode(&ciphertext) }
        });
        let wire_text = serde_json::to_string(&wire_value)?;
        if wire_text.len() > JSON_BODY_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let tag = compute_tapo_tag(
            cnonce,
            credentials.password(),
            self.algorithm,
            &wire_text,
            seq,
        );
        self.seq = Some(next_seq);
        Ok(PreparedWireRequest {
            path: self.ds_path(),
            seq_header: Some(seq),
            tapo_tag: Some(tag),
            body: wire_text.into_bytes(),
        })
    }

    /// Parses and decrypts (when secure) a `/stok=.../ds` HTTP JSON response body.
    ///
    /// # Errors
    /// Returns typed session, suspension, padding, or protocol errors.
    pub fn decode_response(&self, body: &[u8]) -> Result<Value, Error> {
        let outer = parse_bounded_json(body)?;
        check_top_error(&outer)?;
        if !self.secure {
            return Ok(outer);
        }
        let Some(encoded) = outer
            .get("result")
            .and_then(|res| res.get("response"))
            .and_then(Value::as_str)
        else {
            return Ok(outer);
        };
        let ciphertext = BASE64
            .decode(encoded)
            .map_err(|_| Error::new(ErrorKind::MalformedResponse))?;
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        let plaintext = decrypt_secure_passthrough(keys, &ciphertext)?;
        let inner = parse_bounded_json(&plaintext)?;
        check_top_error(&inner)?;
        Ok(inner)
    }
}

impl fmt::Debug for LegacySession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LegacySession")
            .field("secure", &self.secure)
            .field("algorithm", &self.algorithm)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

/// Wire-ready legacy HTTP POST body and headers with redacted [`fmt::Debug`].
pub struct PreparedWireRequest {
    path: Zeroizing<String>,
    seq_header: Option<u64>,
    tapo_tag: Option<Zeroizing<String>>,
    body: Vec<u8>,
}

impl PreparedWireRequest {
    /// Relative HTTP target path containing `stok`.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Optional `Seq` header value for `securePassthrough`.
    #[must_use]
    pub const fn seq_header(&self) -> Option<u64> {
        self.seq_header
    }

    /// Optional `Tapo_tag` header value for `securePassthrough`.
    #[must_use]
    pub fn tapo_tag(&self) -> Option<&str> {
        self.tapo_tag.as_deref().map(String::as_str)
    }

    /// Serialized JSON request bytes.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }
}

impl fmt::Debug for PreparedWireRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedWireRequest")
            .field("seq_header", &self.seq_header)
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Builds the initial `encrypt_type=3` login request.
#[must_use]
pub fn build_secure_login_step1(username: &str, cnonce: &str) -> Value {
    json!({
        "method": "login",
        "params": {
            "cnonce": cnonce,
            "encrypt_type": "3",
            "username": username,
        }
    })
}

/// Builds the legacy unencrypted hashed login request (`hashed: true`).
#[must_use]
pub fn build_old_hashed_login(credentials: &CameraCredentials) -> Value {
    let pw_hash = legacy_old_password_hash(credentials.password());
    json!({
        "method": "login",
        "params": {
            "hashed": true,
            "password": pw_hash.as_str(),
            "username": credentials.username(),
        }
    })
}

/// Inspects a probe response to check whether the camera supports `encrypt_type=3`.
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] or [`ErrorKind::MalformedResponse`] on invalid JSON.
pub fn supports_secure_login_probe(body: &[u8]) -> Result<bool, Error> {
    let value = parse_bounded_json(body)?;
    let code = value.get("error_code").and_then(Value::as_i64);
    let has_type_3 = value
        .pointer("/result/data/encrypt_type")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|item| item.as_str() == Some("3")));
    Ok(code == Some(-40413) && has_type_3)
}

/// Parses step 1 of legacy or `encrypt_type=3` login and verifies `device_confirm`.
///
/// # Errors
/// Returns typed authentication, suspension, or malformed-response errors.
pub fn parse_login_step1(
    body: &[u8],
    cnonce: &str,
    credentials: &CameraCredentials,
) -> Result<LoginStep1Outcome, Error> {
    let value = parse_bounded_json(body)?;
    if let Some(sec_left) = extract_suspension_secs(&value) {
        return Err(Error::new(ErrorKind::Suspended {
            retry_after_secs: sec_left,
        }));
    }
    if value.pointer("/result/data/code").and_then(Value::as_i64) == Some(-40411) {
        return Err(Error::with_vendor_code(
            ErrorKind::InvalidCameraAccount,
            -40411,
        ));
    }
    if let (Some(nonce), Some(device_confirm)) = (
        value.pointer("/result/data/nonce").and_then(Value::as_str),
        value
            .pointer("/result/data/device_confirm")
            .and_then(Value::as_str),
    ) {
        let algorithm =
            validate_device_confirm(cnonce, nonce, device_confirm, credentials.password())?;
        let digest = compute_digest_passwd(cnonce, nonce, credentials.password(), algorithm);
        let request = json!({
            "method": "login",
            "params": {
                "cnonce": cnonce,
                "digest_passwd": digest.as_str(),
                "encrypt_type": "3",
                "username": credentials.username(),
            }
        });
        return Ok(LoginStep1Outcome::NeedDigestPasswd {
            request,
            device_nonce: nonce.to_owned(),
            algorithm,
        });
    }
    check_top_error(&value)?;
    let stok = value
        .pointer("/result/stok")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    Ok(LoginStep1Outcome::Authenticated {
        stok: Zeroizing::new(stok.to_owned()),
    })
}

/// Parses step 2 of `encrypt_type=3` login and constructs an active [`LegacySession`].
///
/// # Errors
/// Rejects suspended sessions, non-root `user_group`, missing `stok`/`start_seq`, or errors.
pub fn parse_login_step2(
    body: &[u8],
    cnonce: Zeroizing<String>,
    device_nonce: &str,
    credentials: &CameraCredentials,
    algorithm: HashAlgorithm,
) -> Result<LegacySession, Error> {
    let value = parse_bounded_json(body)?;
    if let Some(sec_left) = extract_suspension_secs(&value) {
        return Err(Error::new(ErrorKind::Suspended {
            retry_after_secs: sec_left,
        }));
    }
    check_top_error(&value)?;
    if let Some(group) = value.pointer("/result/user_group").and_then(Value::as_str)
        && group != "root"
    {
        return Err(Error::new(ErrorKind::InvalidCameraAccount));
    }
    let stok = value
        .pointer("/result/stok")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let start_seq = value
        .pointer("/result/start_seq")
        .and_then(Value::as_u64)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let keys =
        derive_legacy_session_keys(&cnonce, device_nonce, credentials.password(), algorithm)?;
    Ok(LegacySession::new_secure(
        Zeroizing::new(stok.to_owned()),
        start_seq,
        keys,
        cnonce,
        algorithm,
    ))
}

/// Single subrequest inside a `multipleRequest` batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchSubRequest {
    /// Tapo method name (for example `"getDeviceInfo"`).
    pub method: String,
    /// Optional method parameter object.
    pub params: Option<Value>,
}

impl BatchSubRequest {
    /// Creates a new subrequest entry.
    #[must_use]
    pub fn new(method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }
}

/// Single matched subresponse extracted from a `multipleRequest` result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchSubResponse {
    /// Method name associated with this subresponse.
    pub method: String,
    /// Subresponse `error_code` (`0` on success).
    pub error_code: i64,
    /// Subresponse `result` payload when present.
    pub result: Option<Value>,
}

/// Builds a bounded `multipleRequest` JSON envelope.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `items` is empty or exceeds [`BATCH_MAX`].
pub fn build_multiple_request(items: &[BatchSubRequest]) -> Result<Value, Error> {
    if items.is_empty() || items.len() > BATCH_MAX {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let requests: Vec<Value> = items
        .iter()
        .map(|item| {
            item.params.as_ref().map_or_else(
                || json!({ "method": item.method }),
                |params| json!({ "method": item.method, "params": params }),
            )
        })
        .collect();
    Ok(json!({
        "method": "multipleRequest",
        "params": { "requests": requests }
    }))
}

/// Matches `multipleRequest` subresponses by method identity rather than array position.
///
/// Handles out-of-order, duplicated, missing, and partially errored subresponses without
/// discarding successful siblings.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `requested` exceeds [`BATCH_MAX`], or
/// [`ErrorKind::MalformedResponse`] if the envelope lacks a `result.responses` array.
pub fn match_multiple_responses(
    requested: &[&str],
    response: &Value,
) -> Result<Vec<Option<BatchSubResponse>>, Error> {
    if requested.is_empty() || requested.len() > BATCH_MAX {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let raw_list = response
        .pointer("/result/responses")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if raw_list.len() > BATCH_MAX * 2 {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }

    let any_named = raw_list
        .iter()
        .any(|item| item.get("method").and_then(Value::as_str).is_some());
    if !any_named {
        return match_unnamed_positional(requested, raw_list);
    }

    let mut matched = vec![None; requested.len()];
    for item in raw_list {
        let Some(method) = item.get("method").and_then(Value::as_str) else {
            continue;
        };
        let Some(slot) = requested
            .iter()
            .enumerate()
            .position(|(idx, req)| *req == method && matched[idx].is_none())
        else {
            continue;
        };
        matched[slot] = Some(parse_batch_item(method, item));
    }
    Ok(matched)
}

fn match_unnamed_positional(
    requested: &[&str],
    raw_list: &[Value],
) -> Result<Vec<Option<BatchSubResponse>>, Error> {
    if raw_list.len() != requested.len() {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let out = requested
        .iter()
        .zip(raw_list.iter())
        .map(|(method, item)| Some(parse_batch_item(method, item)))
        .collect();
    Ok(out)
}

fn parse_batch_item(method: &str, item: &Value) -> BatchSubResponse {
    let error_code = item.get("error_code").and_then(Value::as_i64).unwrap_or(0);
    let result = item.get("result").cloned();
    BatchSubResponse {
        method: method.to_owned(),
        error_code,
        result,
    }
}

/// Splits `getAudioConfig` out of a batch for encrypted hubs that fail combined audio batches.
#[must_use]
pub fn split_audio_config_batch(
    items: &[BatchSubRequest],
) -> (Vec<BatchSubRequest>, Option<BatchSubRequest>) {
    let mut rest = Vec::with_capacity(items.len());
    let mut audio = None;
    for item in items {
        if item.method == "getAudioConfig" && audio.is_none() {
            audio = Some(item.clone());
        } else {
            rest.push(item.clone());
        }
    }
    (rest, audio)
}

/// Wraps a camera request inside a hub `controlChild` envelope targeting `device_id`.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `device_id` is empty.
pub fn wrap_control_child(device_id: &str, inner_request: Value) -> Result<Value, Error> {
    if device_id.is_empty() || device_id.len() > 128 {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(json!({
        "method": "controlChild",
        "params": {
            "childControl": {
                "device_id": device_id,
                "request_data": inner_request,
            }
        }
    }))
}

/// Unwraps a hub `controlChild` response while preserving per-method `error_code` values.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if the child envelope is missing or invalid.
pub fn unwrap_control_child(response: &Value) -> Result<Value, Error> {
    let outer_code = response
        .get("error_code")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if outer_code != 0 {
        return Err(Error::from_vendor_code(
            outer_code,
            extract_suspension_secs(response),
        ));
    }
    if let Some(responses) = response
        .pointer("/result/responses")
        .and_then(Value::as_array)
        && let Some(first) = responses.first()
    {
        return unwrap_single_child_item(first);
    }
    unwrap_single_child_item(response)
}

fn unwrap_single_child_item(item: &Value) -> Result<Value, Error> {
    let item_code = item.get("error_code").and_then(Value::as_i64).unwrap_or(0);
    if item_code != 0 {
        return Err(Error::from_vendor_code(
            item_code,
            extract_suspension_secs(item),
        ));
    }
    if let Some(inner) = item
        .pointer("/result/response_data")
        .or_else(|| item.pointer("/result/responseData"))
    {
        return Ok(inner.clone());
    }
    if let Some(result) = item.get("result") {
        return Ok(result.clone());
    }
    Err(Error::new(ErrorKind::MalformedResponse))
}

/// Parses `"on"` / `"off"` strings or booleans into `Option<bool>`.
#[must_use]
pub fn parse_on_off(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) if text.eq_ignore_ascii_case("on") => Some(true),
        Value::String(text) if text.eq_ignore_ascii_case("off") => Some(false),
        _ => None,
    }
}

/// Formats a boolean as Tapo's `"on"` or `"off"` wire string.
#[must_use]
pub const fn format_on_off(enabled: bool) -> &'static str {
    if enabled { "on" } else { "off" }
}

/// Parses an integer or numeric string (such as `"50"`) into `Option<i64>`.
#[must_use]
pub fn parse_i64_flexible(value: &Value) -> Option<i64> {
    match value {
        Value::Number(num) => num.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// Extracts single-channel or `*_chn` multi-channel objects into a sorted map.
#[must_use]
pub fn extract_channel_map(
    parent: &Value,
    item_key: &str,
    chn_key: &str,
) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    if let Some(chn_obj) = parent.get(chn_key).and_then(Value::as_object) {
        for (k, v) in chn_obj {
            out.insert(k.clone(), v.clone());
        }
        return out;
    }
    if let Some(single) = parent.get(item_key) {
        out.insert("default".to_owned(), single.clone());
    }
    out
}

/// Parses JSON bytes while enforcing [`JSON_BODY_MAX`] and [`JSON_DEPTH_MAX`].
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] when size or nesting depth exceeds bounds, or
/// [`ErrorKind::MalformedResponse`] on invalid UTF-8 or JSON syntax.
pub fn parse_bounded_json(bytes: &[u8]) -> Result<Value, Error> {
    if bytes.len() > JSON_BODY_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let value: Value = serde_json::from_slice(bytes)?;
    check_json_depth(&value, JSON_DEPTH_MAX)?;
    Ok(value)
}

/// Serializes a JSON value while enforcing [`JSON_BODY_MAX`] and [`JSON_DEPTH_MAX`].
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] when depth or output length exceeds bounds.
pub fn serialize_bounded_json(value: &Value) -> Result<Vec<u8>, Error> {
    check_json_depth(value, JSON_DEPTH_MAX)?;
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > JSON_BODY_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    Ok(bytes)
}

fn check_json_depth(root: &Value, max_depth: usize) -> Result<(), Error> {
    assert!(max_depth > 0, "JSON max depth must be nonzero");
    let mut stack: Vec<(&Value, usize)> = vec![(root, 1)];
    while let Some((node, depth)) = stack.pop() {
        if depth > max_depth {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        match node {
            Value::Array(items) => {
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(map) => {
                for val in map.values() {
                    stack.push((val, depth + 1));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    Ok(())
}

pub(crate) fn check_top_error(value: &Value) -> Result<(), Error> {
    if let Some(sec_left) = extract_suspension_secs(value) {
        return Err(Error::new(ErrorKind::Suspended {
            retry_after_secs: sec_left,
        }));
    }
    let code = value.get("error_code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        return Err(Error::from_vendor_code(code, None));
    }
    Ok(())
}

pub(crate) fn extract_suspension_secs(value: &Value) -> Option<u64> {
    let suspended_code = value
        .get("error_code")
        .and_then(Value::as_i64)
        .is_some_and(|c| matches!(c, -40404 | -40408))
        || value
            .pointer("/result/data/code")
            .and_then(Value::as_i64)
            .is_some_and(|c| matches!(c, -40404 | -40408));
    if (suspended_code || value.pointer("/result/data/max_time").is_some())
        && let Some(sec) = value
            .pointer("/result/data/sec_left")
            .or_else(|| value.pointer("/result/data/retry_after"))
            .and_then(Value::as_u64)
            .filter(|&secs| secs > 0)
    {
        return Some(sec);
    }
    if value.pointer("/data/code").and_then(Value::as_i64) == Some(-40404)
        && let Some(sec) = value
            .pointer("/data/sec_left")
            .and_then(Value::as_u64)
            .filter(|&secs| secs > 0)
    {
        return Some(sec);
    }
    None
}
