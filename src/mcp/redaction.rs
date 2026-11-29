//! Serialization-layer secret redaction for KeepPeek MCP responses.
//!
//! Every JSON-RPC response and error passes through [`SecretRedactor`] before
//! serialization. Raw secret values, URL-encoded secret variants, URL userinfo
//! credentials, and values stored under sensitive keys are replaced with
//! `[REDACTED]`, while `{secret:KEY}` and `{secret:KEY|url}` references remain
//! untouched.

use crate::{
    config::{Secrets, is_secret_reference},
    logging::LogHub,
};
use serde_json::Value;

/// Marker used in place of redacted sensitive values.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";
const DEPTH_LIMIT_PLACEHOLDER: &str = "[REDACTED:DEPTH_LIMIT]";
const MAX_REDACTION_DEPTH: usize = 64;
const MIN_RAW_SUBSTRING_SECRET_BYTES: usize = 4;
// Require token boundaries only for short lowercase word-like identifiers so
// configured usernames such as "admin" do not corrupt "local-administrator" or
// "keeppeek.group-admin.v1", while never exempting passwords or mixed secrets.
const MAX_BOUNDED_USERNAME_WORD_BYTES: usize = 8;

const OPAQUE_ID_KEYS: &[&str] = &[
    "plan_id",
    "configuration_revision",
    "expected_configuration_revision",
    "discovery_id",
    "template_id",
    "rule_id",
    "event_id",
];

const SENSITIVE_KEY_FRAGMENTS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "access_key",
    "verifier",
    "cookie",
    "authorization",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "passphrase",
    "signing_key",
    "grant",
];

const INLINE_KEY_MARKERS: &[&str] = &[
    "password=",
    "passwd=",
    "secret=",
    "token=",
    "access_key=",
    "verifier=",
    "cookie=",
    "authorization=",
    "api_key=",
    "apikey=",
    "private_key=",
    "grant=",
];

/// Redacts raw secrets across strings and nested JSON values.
#[derive(Clone, Default)]
pub struct SecretRedactor {
    sensitive_values: Vec<String>,
    log_hub: Option<LogHub>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedactionPath {
    Root,
    ResultObject,
    ResultContentArray,
    ResultContentItem,
    Other,
}

impl SecretRedactor {
    /// Builds a redactor from `secrets`, optional extra raw values, and an optional `LogHub`.
    #[must_use]
    pub fn new(
        secrets: &Secrets,
        extra_values: impl IntoIterator<Item = String>,
        log_hub: Option<LogHub>,
    ) -> Self {
        let mut sensitive_values = Vec::new();
        for value in secrets.redaction_values().into_iter().chain(extra_values) {
            push_sensitive_variants(&mut sensitive_values, value);
        }
        sensitive_values.sort_unstable_by(|left, right| {
            right.len().cmp(&left.len()).then_with(|| left.cmp(right))
        });
        sensitive_values.dedup();
        Self {
            sensitive_values,
            log_hub,
        }
    }

    /// Recursively redacts `value` in place up to the bounded nesting depth.
    pub fn redact_value(&self, value: &mut Value) {
        self.redact_value_at_depth(value, 0, false, RedactionPath::Root);
    }

    /// Redacts raw secrets, URL credentials, and inline secret pairs in `text`.
    #[must_use]
    pub fn redact_str(&self, text: &str) -> String {
        if text.is_empty() || is_secret_reference(text) {
            return text.to_owned();
        }
        let mut redacted = text.to_owned();
        for sensitive in &self.sensitive_values {
            if !sensitive.is_empty() {
                redacted = replace_sensitive_value(&redacted, sensitive);
            }
        }
        redacted = redact_url_userinfo(&redacted);
        redacted = redact_inline_assignments(&redacted);
        if let Some(hub) = &self.log_hub {
            redacted = apply_log_hub_preserving_secret_refs(hub, &redacted);
        }
        redacted
    }

    fn redact_opaque_id_value(&self, value: &mut Value, depth: usize) {
        if let Value::String(text) = value {
            if text.is_empty() || is_secret_reference(text) {
                return;
            }
            // Skip raw-secret substring matching so opaque IDs stay intact, but still scrub URL/inline secrets.
            let mut redacted = redact_url_userinfo(text);
            redacted = redact_inline_assignments(&redacted);
            *text = redacted;
        } else {
            self.redact_value_at_depth(value, depth, false, RedactionPath::Other);
        }
    }

    fn redact_value_at_depth(
        &self,
        value: &mut Value,
        depth: usize,
        under_sensitive_key: bool,
        path: RedactionPath,
    ) {
        if depth > MAX_REDACTION_DEPTH {
            *value = Value::String(DEPTH_LIMIT_PLACEHOLDER.to_owned());
            return;
        }
        match value {
            Value::Null | Value::Bool(_) => {}
            Value::Number(_) => {
                if under_sensitive_key {
                    *value = Value::String(REDACTED_PLACEHOLDER.to_owned());
                }
            }
            Value::String(text) => {
                if under_sensitive_key {
                    if !text.is_empty() && !is_secret_reference(text) {
                        *text = REDACTED_PLACEHOLDER.to_owned();
                    }
                } else {
                    *text = self.redact_str(text);
                }
            }
            Value::Array(items) => {
                let item_path = if path == RedactionPath::ResultContentArray {
                    RedactionPath::ResultContentItem
                } else {
                    RedactionPath::Other
                };
                for item in items {
                    self.redact_value_at_depth(item, depth + 1, under_sensitive_key, item_path);
                }
            }
            Value::Object(entries) => {
                let is_top_level_image_content = path == RedactionPath::ResultContentItem
                    && entries.get("type").and_then(Value::as_str) == Some("image");
                for (key, entry_value) in entries {
                    if is_top_level_image_content && key == "data" {
                        continue;
                    }
                    if is_opaque_id_key(key) {
                        self.redact_opaque_id_value(entry_value, depth + 1);
                        continue;
                    }
                    let next_path = match (path, key.as_str()) {
                        (RedactionPath::Root, "result") => RedactionPath::ResultObject,
                        (RedactionPath::ResultObject, "content") => {
                            RedactionPath::ResultContentArray
                        }
                        _ => RedactionPath::Other,
                    };
                    let key_sensitive = is_sensitive_key(key);
                    self.redact_value_at_depth(entry_value, depth + 1, key_sensitive, next_path);
                }
            }
        }
    }
}

fn push_sensitive_variants(target: &mut Vec<String>, value: String) {
    if value.len() < MIN_RAW_SUBSTRING_SECRET_BYTES {
        return;
    }
    let form_encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
    let rfc3986_encoded = percent_encode_rfc3986(&value);
    target.push(value);
    if form_encoded.len() >= MIN_RAW_SUBSTRING_SECRET_BYTES {
        target.push(form_encoded);
    }
    if rfc3986_encoded.len() >= MIN_RAW_SUBSTRING_SECRET_BYTES {
        target.push(rfc3986_encoded);
    }
}

fn is_opaque_id_key(key: &str) -> bool {
    OPAQUE_ID_KEYS
        .iter()
        .any(|opaque| key.eq_ignore_ascii_case(opaque))
}

fn requires_identifier_boundary(sensitive: &str) -> bool {
    sensitive.len() <= MAX_BOUNDED_USERNAME_WORD_BYTES
        && sensitive.bytes().all(|byte| byte.is_ascii_lowercase())
}

const fn is_identifier_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn has_identifier_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    if let Some(&prev) = start.checked_sub(1).and_then(|idx| bytes.get(idx)) {
        if is_identifier_part(prev) {
            return false;
        }
        if matches!(prev, b'-' | b'.')
            && start
                .checked_sub(2)
                .and_then(|idx| bytes.get(idx))
                .is_some_and(|&outer| is_identifier_part(outer))
        {
            return false;
        }
    }
    if let Some(&next) = bytes.get(end) {
        if is_identifier_part(next) {
            return false;
        }
        if matches!(next, b'-' | b'.')
            && bytes
                .get(end + 1)
                .is_some_and(|&outer| is_identifier_part(outer))
        {
            return false;
        }
    }
    true
}

fn replace_sensitive_value(text: &str, sensitive: &str) -> String {
    if !requires_identifier_boundary(sensitive) {
        return text.replace(sensitive, REDACTED_PLACEHOLDER);
    }
    let bytes = text.as_bytes();
    let mut output: Option<String> = None;
    let mut emit_from = 0;
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find(sensitive) {
        let start = search_from + offset;
        let end = start + sensitive.len();
        if has_identifier_boundary(bytes, start, end) {
            let buffer = output.get_or_insert_with(|| String::with_capacity(text.len()));
            buffer.push_str(&text[emit_from..start]);
            buffer.push_str(REDACTED_PLACEHOLDER);
            emit_from = end;
            search_from = end;
        } else {
            let step = text[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + step;
        }
    }
    output.map_or_else(
        || text.to_owned(),
        |mut buffer| {
            buffer.push_str(&text[emit_from..]);
            buffer
        },
    )
}

fn percent_encode_rfc3986(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "next_page_token" | "page_token" | "secret_keys_count"
    ) || lower.ends_with("_configured")
        || lower.ends_with("_count")
    {
        return false;
    }
    SENSITIVE_KEY_FRAGMENTS
        .iter()
        .any(|fragment| lower.contains(fragment))
}

fn redact_url_userinfo(text: &str) -> String {
    let mut redacted = text.to_owned();
    let mut search_from = 0;
    while let Some(scheme_offset) = redacted[search_from..].find("://") {
        let authority_start = search_from + scheme_offset + 3;
        let authority_end = redacted[authority_start..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '/' | '?' | '#')
            })
            .map_or(redacted.len(), |offset| authority_start + offset);
        let Some(at_offset) = redacted[authority_start..authority_end].rfind('@') else {
            search_from = authority_end;
            continue;
        };
        let userinfo_end = authority_start + at_offset;
        let userinfo = &redacted[authority_start..userinfo_end];
        if userinfo_uses_secret_reference(userinfo) {
            search_from = userinfo_end + 1;
            continue;
        }
        redacted.replace_range(authority_start..userinfo_end, REDACTED_PLACEHOLDER);
        search_from = authority_start + REDACTED_PLACEHOLDER.len() + 1;
    }
    redacted
}

fn userinfo_uses_secret_reference(userinfo: &str) -> bool {
    if is_secret_reference(userinfo) {
        return true;
    }
    let Some((user, pass)) = userinfo.split_once(':') else {
        return false;
    };
    !user.is_empty() && is_secret_reference(pass)
}

fn redact_inline_assignments(text: &str) -> String {
    let mut redacted = text.to_owned();
    for marker in INLINE_KEY_MARKERS {
        let mut search_from = 0;
        loop {
            let lowercase = redacted[search_from..].to_ascii_lowercase();
            let Some(offset) = lowercase.find(marker) else {
                break;
            };
            let start = search_from + offset;
            let value_start = start + marker.len();
            let value_end = redacted[value_start..]
                .find(|character: char| {
                    character.is_whitespace()
                        || matches!(character, '&' | '#' | ',' | ';' | '"' | '\'')
                })
                .map_or(redacted.len(), |offset| value_start + offset);
            let candidate = &redacted[value_start..value_end];
            if is_secret_reference(candidate)
                || (*marker == "token=" && is_loopback_secret_entry_url_prefix(&redacted[..start]))
            {
                search_from = value_end;
            } else {
                redacted.replace_range(value_start..value_end, REDACTED_PLACEHOLDER);
                search_from = value_start + REDACTED_PLACEHOLDER.len();
            }
            if search_from >= redacted.len() {
                break;
            }
        }
    }
    redacted
}

fn is_loopback_secret_entry_url_prefix(prefix: &str) -> bool {
    let Some(before_path) = prefix.strip_suffix("/mcp/secret-entry?") else {
        return false;
    };
    let Some(scheme_pos) = before_path.rfind("http://") else {
        return false;
    };
    let before_scheme = &before_path[..scheme_pos];
    if let Some(prev) = before_scheme.chars().next_back()
        && !(prev.is_whitespace() || matches!(prev, '"' | '\'' | '(' | '[' | '{' | '<'))
    {
        return false;
    }
    let enclosing_token = before_scheme
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or("");
    if enclosing_token.contains("//") {
        return false;
    }
    let authority = &before_path[scheme_pos + "http://".len()..];
    is_loopback_authority(authority)
}

fn is_loopback_authority(authority: &str) -> bool {
    if authority.is_empty()
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '@'))
    {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if ipv6 != "::1" {
            return false;
        }
        return match tail {
            "" => true,
            _ => tail.strip_prefix(':').is_some_and(is_valid_tcp_port),
        };
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    (host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
        && port.is_none_or(is_valid_tcp_port)
}

fn is_valid_tcp_port(port: &str) -> bool {
    !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn apply_log_hub_preserving_secret_refs(hub: &LogHub, text: &str) -> String {
    let mut preserved = Vec::new();
    let masked = if text.contains("{secret:") {
        mask_secret_ref_spans(text, &mut preserved)
    } else {
        text.to_owned()
    };
    let mut output = hub.redact_secrets_only(&masked);
    if output != masked {
        let mut preserved_idents = Vec::new();
        let ident_masked = mask_protected_identifier_tokens(&masked, hub, &mut preserved_idents);
        if !preserved_idents.is_empty() {
            output = hub.redact_secrets_only(&ident_masked);
            for (token, original) in preserved_idents {
                output = output.replace(&token, &original);
            }
        }
    }
    for (token, original) in preserved {
        output = output.replace(&token, &original);
    }
    output
}

fn mask_protected_identifier_tokens(
    text: &str,
    hub: &LogHub,
    preserved: &mut Vec<(String, String)>,
) -> String {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut index = 0;
    while index < bytes.len() {
        if !(bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'-' | b'.')) {
            index += 1;
            continue;
        }
        let raw_start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'_' | b'-' | b'.'))
        {
            index += 1;
        }
        let mut start = raw_start;
        let mut end = index;
        while start < end && matches!(bytes[start], b'.' | b'-') {
            start += 1;
        }
        while end > start && matches!(bytes[end - 1], b'.' | b'-') {
            end -= 1;
        }
        let Some(token) = text.get(start..end) else {
            continue;
        };
        if token.is_empty() || token.starts_with("__KEEPPEEK_") {
            continue;
        }
        let token_redacted = hub.redact_secrets_only(token);
        if token_redacted == token || token_redacted == REDACTED_PLACEHOLDER {
            continue;
        }
        if all_replaced_spans_require_boundary(token, &token_redacted) {
            output.push_str(&text[cursor..start]);
            let placeholder = format!("__KEEPPEEK_SAFE_IDENT_{}__", preserved.len());
            preserved.push((placeholder.clone(), token.to_owned()));
            output.push_str(&placeholder);
            cursor = end;
        }
    }
    output.push_str(&text[cursor..]);
    output
}

fn all_replaced_spans_require_boundary(token: &str, token_redacted: &str) -> bool {
    let mut parts = token_redacted.split(REDACTED_PLACEHOLDER);
    let Some(prefix) = parts.next() else {
        return false;
    };
    let Some(mut rest) = token.strip_prefix(prefix) else {
        return false;
    };
    let remaining_parts: Vec<&str> = parts.collect();
    let Some((&last_part, middle_parts)) = remaining_parts.split_last() else {
        return false;
    };
    for part in middle_parts {
        if part.is_empty() {
            return false;
        }
        let Some(match_end) = rest.find(part) else {
            return false;
        };
        let span = &rest[..match_end];
        if span.is_empty() || !requires_identifier_boundary(span) {
            return false;
        }
        rest = &rest[match_end + part.len()..];
    }
    let Some(final_span) = rest.strip_suffix(last_part) else {
        return false;
    };
    !final_span.is_empty() && requires_identifier_boundary(final_span)
}

fn mask_secret_ref_spans(text: &str, preserved: &mut Vec<(String, String)>) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let Some(ref_offset) = rest.find("{secret:") else {
            output.push_str(rest);
            break;
        };
        let ref_start = cursor + ref_offset;
        let Some(close_offset) = text[ref_start..].find('}') else {
            output.push_str(rest);
            break;
        };
        let ref_end = ref_start + close_offset + 1;
        let candidate = &text[ref_start..ref_end];
        if !is_secret_reference(candidate) {
            output.push_str(&text[cursor..ref_end]);
            cursor = ref_end;
            continue;
        }
        let span_start = expand_prefix_for_ref(text, cursor, ref_start);
        let span_end = if text[ref_end..].starts_with('@') {
            ref_end + 1
        } else {
            ref_end
        };
        output.push_str(&text[cursor..span_start]);
        let placeholder = format!("__KEEPPEEK_SECRET_REF_{}__", preserved.len());
        preserved.push((placeholder.clone(), text[span_start..span_end].to_owned()));
        output.push_str(&placeholder);
        cursor = span_end;
    }
    output
}

fn expand_prefix_for_ref(text: &str, cursor: usize, ref_start: usize) -> usize {
    let prefix = &text[cursor..ref_start];
    if let Some(scheme) = prefix.rfind("://") {
        let authority_start = cursor + scheme + 3;
        if !text[authority_start..ref_start]
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '@'))
        {
            return authority_start;
        }
    }
    let lower_prefix = prefix.to_ascii_lowercase();
    for marker in INLINE_KEY_MARKERS {
        if lower_prefix.ends_with(marker) {
            return ref_start - marker.len();
        }
    }
    ref_start
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn redacts_raw_and_url_encoded_secrets_while_preserving_references() {
        let secrets = Secrets::from_map(BTreeMap::from([
            ("CAMERA_PASSWORD".to_owned(), "s3cr3t/p@ss word!".to_owned()),
            (
                "KEEPPEEK_ACCESS_KEY".to_owned(),
                "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            ),
        ]));
        let redactor = SecretRedactor::new(&secrets, Vec::new(), None);
        let mut payload = json!({
            "password": "raw-password-value",
            "password_ref": "{secret:CAMERA_PASSWORD}",
            "password_configured": true,
            "next_page_token": "cursor-42",
            "rtsp_url_raw": "rtsp://admin:s3cr3t%2Fp%40ss%20word%21@192.0.2.10/main",
            "rtsp_url_ref": "rtsp://admin:{secret:CAMERA_PASSWORD|url}@192.0.2.10/main",
            "error_text": "failed with s3cr3t/p@ss word! and key 550e8400-e29b-41d4-a716-446655440000",
            "nested": {
                "api_key": "plain-api-key",
                "verifier": "sha256-hash",
                "cookie": "session=abc",
                "authorization": "Bearer xyz"
            }
        });

        redactor.redact_value(&mut payload);

        let serialized = serde_json::to_string(&payload).unwrap();
        assert!(!serialized.contains("s3cr3t/p@ss word!"));
        assert!(!serialized.contains("s3cr3t%2Fp%40ss%20word%21"));
        assert!(!serialized.contains("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!serialized.contains("raw-password-value"));
        assert!(!serialized.contains("plain-api-key"));
        assert!(!serialized.contains("sha256-hash"));
        assert!(!serialized.contains("session=abc"));
        assert!(!serialized.contains("Bearer xyz"));

        assert_eq!(payload["password"], REDACTED_PLACEHOLDER);
        assert_eq!(payload["password_ref"], "{secret:CAMERA_PASSWORD}");
        assert_eq!(payload["password_configured"], true);
        assert_eq!(payload["next_page_token"], "cursor-42");
        assert_eq!(
            payload["rtsp_url_ref"],
            "rtsp://admin:{secret:CAMERA_PASSWORD|url}@192.0.2.10/main"
        );
        assert_eq!(payload["rtsp_url_raw"], "rtsp://[REDACTED]@192.0.2.10/main");
    }

    #[test]
    fn redacts_with_log_hub_and_preserves_secret_references() {
        let hub = LogHub::default();
        hub.set_sensitive_values(["top-secret-hub-value".to_owned()]);
        let redactor = SecretRedactor::new(&Secrets::default(), Vec::new(), Some(hub));

        let output = redactor.redact_str(
            "url=rtsp://admin:{secret:CAM_PASS|url}@192.0.2.10 detail=top-secret-hub-value",
        );
        assert!(output.contains("{secret:CAM_PASS|url}"));
        assert!(!output.contains("top-secret-hub-value"));
        assert!(output.contains(REDACTED_PLACEHOLDER));
    }

    #[test]
    fn enforces_maximum_recursion_depth() {
        let redactor = SecretRedactor::new(&Secrets::default(), Vec::new(), None);
        let mut value = json!("leaf");
        for _ in 0..70 {
            value = json!({ "child": value });
        }
        redactor.redact_value(&mut value);
        let serialized = serde_json::to_string(&value).unwrap();
        assert!(serialized.contains(DEPTH_LIMIT_PLACEHOLDER));
    }

    #[test]
    fn preserves_top_level_image_base64_and_redacts_nested_and_opaque_urls() {
        let secrets = Secrets::from_map(BTreeMap::from([
            ("TINY".to_owned(), "ab".to_owned()),
            ("LONG_PASS".to_owned(), "SuperSecret123!".to_owned()),
        ]));
        let redactor = SecretRedactor::new(&secrets, Vec::new(), None);
        let image_data = "abSuperSecret123!Base64Payload==";
        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": {
                "content": [
                    {
                        "type": "image",
                        "mimeType": "image/jpeg",
                        "data": image_data
                    }
                ],
                "structuredContent": {
                    "plan_id": "plan-ab-SuperSecret123!",
                    "configuration_revision": "rev-ab-999",
                    "template_id": "rtsp://admin:hunter2@192.0.2.10/main",
                    "rule_id": "password=raw-inline-secret",
                    "nested_log_fields": {
                        "type": "image",
                        "data": "leaked SuperSecret123! in log field"
                    },
                    "password": "ab",
                    "detail": "cable leaked SuperSecret123! near label ab"
                }
            }
        });

        redactor.redact_value(&mut payload);

        assert_eq!(payload["result"]["content"][0]["data"], image_data);
        let structured = &payload["result"]["structuredContent"];
        assert_eq!(structured["plan_id"], "plan-ab-SuperSecret123!");
        assert_eq!(structured["configuration_revision"], "rev-ab-999");
        assert_eq!(
            structured["template_id"],
            "rtsp://[REDACTED]@192.0.2.10/main"
        );
        assert_eq!(structured["rule_id"], "password=[REDACTED]");
        assert_eq!(
            structured["nested_log_fields"]["data"],
            "leaked [REDACTED] in log field"
        );
        assert_eq!(structured["password"], REDACTED_PLACEHOLDER);
        assert_eq!(
            structured["detail"],
            "cable leaked [REDACTED] near label ab"
        );
    }

    #[test]
    fn preserves_loopback_secret_entry_url_while_redacting_other_tokens() {
        let redactor = SecretRedactor::new(&Secrets::default(), Vec::new(), None);
        let loopback = "http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890";
        assert_eq!(redactor.redact_str(loopback), loopback);

        let localhost = "http://localhost:8081/mcp/secret-entry?token=AbCdEf1234567890";
        assert_eq!(redactor.redact_str(localhost), localhost);

        let remote = "https://evil.example/mcp/secret-entry?token=AbCdEf1234567890";
        assert_eq!(
            redactor.redact_str(remote),
            "https://evil.example/mcp/secret-entry?token=[REDACTED]"
        );

        let inline = "token=AbCdEf1234567890";
        assert_eq!(redactor.redact_str(inline), "token=[REDACTED]");
    }

    #[test]
    fn preserves_loopback_secret_entry_url_with_log_hub_and_rejects_embedded_urls() {
        let hub = LogHub::default();
        hub.set_sensitive_values(["top-secret-hub-value".to_owned()]);
        hub.set_log_only_sensitive_values([
            "192.0.2.10".to_owned(),
            "C:\\Users\\demo\\config.toml".to_owned(),
        ]);
        let redactor = SecretRedactor::new(&Secrets::default(), Vec::new(), Some(hub.clone()));

        let loopback = "http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890";
        assert_eq!(redactor.redact_str(loopback), loopback);

        let ipv6 = "http://[::1]:8081/mcp/secret-entry?token=AbCdEf1234567890";
        assert_eq!(redactor.redact_str(ipv6), ipv6);

        let with_json_quote =
            r#"{"local_ui_url":"http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890"}"#;
        assert_eq!(redactor.redact_str(with_json_quote), with_json_quote);
        let with_markdown =
            "[open link](http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890)";
        assert_eq!(redactor.redact_str(with_markdown), with_markdown);
        let with_quotes = "\"http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890\"";
        assert_eq!(redactor.redact_str(with_quotes), with_quotes);
        assert_eq!(
            redactor.redact_str(
                "rtsp://admin:{secret:CAM_PASS|url}@192.0.2.10/main open http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890 (secret top-secret-hub-value cfg C:\\Users\\demo\\config.toml)"
            ),
            "rtsp://admin:{secret:CAM_PASS|url}@192.0.2.10/main open http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890 (secret [REDACTED] cfg C:\\Users\\demo\\config.toml)"
        );
        assert_eq!(
            redactor.redact_str(
                "http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890#token=FragmentSecret99"
            ),
            "http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890#token=[REDACTED]"
        );

        for disguised in [
            "https://evil.example/http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890",
            "https://evil.example/?next=http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890",
            "https://evil.example/?next='http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890'",
            "https://evil.example/?next=\"http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890\"",
            "https://evil.example/?x=(http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890)",
            "//evil.example/?next=(http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890)",
            "https://evil.example/a,http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890",
            "xhttp://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:8081@evil.example/mcp/secret-entry?token=AbCdEf1234567890",
            "http://[::1]evil.example/mcp/secret-entry?token=AbCdEf1234567890",
            "http://[::1]:bad/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:0/mcp/secret-entry?token=AbCdEf1234567890",
            "http://[::1]:0/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:00080/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:notaport/mcp/secret-entry?token=AbCdEf1234567890",
            "http://127.0.0.1:8081/extra/http://127.0.0.1:8081/mcp/secret-entry?token=AbCdEf1234567890",
        ] {
            let redacted = redactor.redact_str(disguised);
            assert!(
                !redacted.contains("AbCdEf1234567890"),
                "expected disguised token to be redacted: {disguised} -> {redacted}"
            );
            assert!(redacted.contains("token=[REDACTED]"), "{redacted}");
        }

        // Logs must keep redacting loopback secret-entry tokens.
        assert_eq!(
            hub.redact_output(loopback),
            "http://127.0.0.1:8081/mcp/secret-entry?token=[REDACTED]"
        );
    }

    #[test]
    fn short_username_redaction_preserves_compound_identifiers() {
        let secrets = Secrets::from_map(BTreeMap::from([
            ("CAMERA_USERNAME".to_owned(), "admin".to_owned()),
            (
                "LONG_API_KEY".to_owned(),
                "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            ),
        ]));
        let hub = LogHub::default();
        hub.set_sensitive_values(["admin".to_owned()]);
        for redactor in [
            SecretRedactor::new(&secrets, Vec::new(), None),
            SecretRedactor::new(&secrets, Vec::new(), Some(hub)),
        ] {
            let mut payload = json!({
                "principal_id": "local-administrator",
                "owner_kind": "keeppeek.group-admin.v1",
                "role_label": "administrator",
                "group_slug": "group-admin",
                "standalone_username": "admin",
                "inline_user": "user=admin host=192.0.2.10",
                "sentence_user": "leaked admin.",
                "embedded_detail": "prefix_550e8400-e29b-41d4-a716-446655440000_end"
            });

            redactor.redact_value(&mut payload);

            assert_eq!(payload["principal_id"], "local-administrator");
            assert_eq!(payload["owner_kind"], "keeppeek.group-admin.v1");
            assert_eq!(payload["role_label"], "administrator");
            assert_eq!(payload["group_slug"], "group-admin");
            assert_eq!(payload["standalone_username"], REDACTED_PLACEHOLDER);
            assert_eq!(payload["inline_user"], "user=[REDACTED] host=192.0.2.10");
            assert_eq!(payload["sentence_user"], "leaked [REDACTED].");
            assert_eq!(payload["embedded_detail"], "prefix_[REDACTED]_end");
        }
    }

    #[test]
    fn password_secrets_stay_redacted_inside_compound_tokens_and_with_log_hub() {
        let secrets = Secrets::from_map(BTreeMap::from([
            ("CAMERA_PASS_1".to_owned(), "MyCamPass2026".to_owned()),
            ("CAMERA_PASS_2".to_owned(), "Secret99".to_owned()),
        ]));
        let hub = LogHub::default();
        hub.set_sensitive_values(["MyCamPass2026".to_owned(), "Secret99".to_owned()]);
        for redactor in [
            SecretRedactor::new(&secrets, Vec::new(), None),
            SecretRedactor::new(&secrets, Vec::new(), Some(hub)),
        ] {
            let mut payload = json!({
                "prefixed": "prefix_MyCamPass2026",
                "hyphenated": "token-MyCamPass2026",
                "log_file": "MyCamPass2026.log",
                "short_digit_mixed": "prefix_Secret99"
            });

            redactor.redact_value(&mut payload);

            assert_eq!(payload["prefixed"], "prefix_[REDACTED]");
            assert_eq!(payload["hyphenated"], "token-[REDACTED]");
            assert_eq!(payload["log_file"], "[REDACTED].log");
            assert_eq!(payload["short_digit_mixed"], "prefix_[REDACTED]");
        }
    }
}
