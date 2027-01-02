//! Authoritative MCP configuration parity security policy and atomic TOML persistence helpers.
//!
//! Enforces `MCP_PROTECTED_FIELDS`, strict `{secret:KEY}` reference validation (including key
//! existence in `secrets.toml`), Tapo protocol and TLS rules, Bearer `[access]` restrictions,
//! and loopback anti-lockout checks.

use super::{
    ServerState, configuration, configuration_revision,
    mcp::{McpContext, ToolError},
};
use crate::{
    cameras::tapo::{TapoCameraConfig, TapoControlProtocol},
    config::{self, AccessConfig, Config},
};
use serde_json::json;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
};

/// One protected `config.toml` field path that MCP must never write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtectedFieldSpec {
    /// Dot-delimited field path (`*` matches one dynamic segment, e.g. `cameras.*.profile_identity`).
    pub path: &'static str,
    /// Human-readable security or safety justification.
    pub reason: &'static str,
}

/// Hard security denylist of configuration paths forbidden from MCP writes under all roles/flags.
pub const MCP_PROTECTED_FIELDS: &[ProtectedFieldSpec] = &[
    ProtectedFieldSpec {
        path: "access_key",
        reason: "Root compatibility access key is managed only by CLI and setup flows",
    },
    ProtectedFieldSpec {
        path: "access_credentials",
        reason: "Cryptographic auth verifiers, Ed25519 pubkeys, and credential grants are never writable via MCP",
    },
    ProtectedFieldSpec {
        path: "external_auth",
        reason: "External authentication providers require interactive browser verification proof",
    },
    ProtectedFieldSpec {
        path: "external_identities",
        reason: "Provisioned external identity records are server-managed",
    },
    ProtectedFieldSpec {
        path: "reporting",
        reason: "Diagnostic bug-report destination and credentials are protected from MCP redirection",
    },
    ProtectedFieldSpec {
        path: "mcp.enabled",
        reason: "MCP must never enable itself. Use disable_mcp_access to turn MCP off",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_writes",
        reason: "MCP must never raise its own write privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_snapshots",
        reason: "MCP must never raise its own snapshot privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_camera_debugging",
        reason: "MCP must never raise its own camera debugging privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_camera_device_writes",
        reason: "MCP must never raise its own camera device write privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_data_management",
        reason: "MCP must never raise its own data management privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.allow_destructive_data_writes",
        reason: "MCP must never raise its own destructive data write privilege",
    },
    ProtectedFieldSpec {
        path: "mcp.max_timeline_sample_frames",
        reason: "Timeline frame-sampling quota is a privilege-bounded MCP setting",
    },
    ProtectedFieldSpec {
        path: "mcp.data_camera_ids",
        reason: "MCP must never expand its own camera data scope allowlist",
    },
    ProtectedFieldSpec {
        path: "mcp.debug_camera_ids",
        reason: "MCP must never expand its own camera debug scope allowlist",
    },
    ProtectedFieldSpec {
        path: "mcp.enabled_at_unix_secs",
        reason: "Server-managed MCP enablement timestamp",
    },
    ProtectedFieldSpec {
        path: "mcp.long_enabled_warning_silenced",
        reason: "MCP must never silence its own operator security warnings",
    },
    ProtectedFieldSpec {
        path: "mcp.camera_debugging_warning_silenced_ids",
        reason: "MCP must never silence its own operator security warnings",
    },
    ProtectedFieldSpec {
        path: "mcp.data_management_warning_silenced_ids",
        reason: "MCP must never silence its own operator security warnings",
    },
    ProtectedFieldSpec {
        path: "mcp.destructive_data_writes_warning_silenced_ids",
        reason: "MCP must never silence its own operator security warnings",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.nvr_id",
        reason: "Cloud NVR identity is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.service_origin",
        reason: "Cloud relay origin is fixed by deployment security policy",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.e2ee_private_key",
        reason: "Cloud E2EE private key reference is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.e2ee_recipients",
        reason: "Cloud E2EE recipient public keys are managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.relay_token",
        reason: "Cloud relay bearer token reference is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.relay_token_expires_at",
        reason: "Server-managed relay token expiry timestamp",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.signing_key",
        reason: "Cloud signing key reference is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "cloud_notifications.signing_key_version",
        reason: "Cloud signing key version is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "remote_relay.nvr_id",
        reason: "Remote relay NVR identity is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "remote_relay.service_origin",
        reason: "Remote relay origin is fixed by deployment security policy",
    },
    ProtectedFieldSpec {
        path: "remote_relay.nvr_ed25519_key",
        reason: "Remote relay Ed25519 key reference is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "remote_relay.relay_token",
        reason: "Remote relay bearer token reference is managed by pairing flows",
    },
    ProtectedFieldSpec {
        path: "storage.metadata",
        reason: "System-bound catalog and volume identities are read-only to prevent catalog corruption",
    },
    ProtectedFieldSpec {
        path: "storage.metadata_pending",
        reason: "Staged metadata relocation handoff state is server-managed",
    },
    ProtectedFieldSpec {
        path: "storage_migration",
        reason: "Pending storage migration journal is server-managed",
    },
    ProtectedFieldSpec {
        path: "state_store",
        reason: "Internal StateStore adapter namespaces are server-managed",
    },
    ProtectedFieldSpec {
        path: "runtime_profiles",
        reason: "Runtime camera profiles are managed via set_runtime_profile",
    },
    ProtectedFieldSpec {
        path: "cameras.*.profile_identity",
        reason: "Camera profile_identity is a system-managed immutable identity",
    },
];

/// Returns the matching protected field specification if `segments` is forbidden from MCP writes.
#[must_use]
pub fn is_protected_config_segments(segments: &[&str]) -> Option<&'static ProtectedFieldSpec> {
    if segments.is_empty() {
        return None;
    }
    if segments.len() >= 3
        && !config::is_reserved_section(segments[0])
        && segments[2] == "profile_identity"
    {
        return MCP_PROTECTED_FIELDS
            .iter()
            .find(|spec| spec.path == "cameras.*.profile_identity");
    }
    for spec in MCP_PROTECTED_FIELDS {
        let pattern: Vec<&str> = spec.path.split('.').collect();
        if path_matches_pattern(segments, &pattern) {
            return Some(spec);
        }
    }
    None
}

/// Returns the matching protected field specification if `dot_path` is forbidden from MCP writes.
#[must_use]
pub fn is_protected_config_path(dot_path: &str) -> Option<&'static ProtectedFieldSpec> {
    let normalized = dot_path.trim().trim_matches('.');
    if normalized.is_empty() {
        return None;
    }
    let segments: Vec<&str> = normalized.split('.').collect();
    is_protected_config_segments(&segments)
}

/// Returns the first protected descendant specification when `segments` is an ancestor of a
/// protected path (used to block deleting a parent table like `/mcp` or `/storage`).
#[must_use]
pub fn protected_descendant_of_segments(segments: &[&str]) -> Option<&'static ProtectedFieldSpec> {
    if let Some(direct) = is_protected_config_segments(segments) {
        return Some(direct);
    }
    if segments.is_empty() {
        return None;
    }
    if !config::is_reserved_section(segments[0]) && segments.len() <= 2 {
        return MCP_PROTECTED_FIELDS
            .iter()
            .find(|spec| spec.path == "cameras.*.profile_identity");
    }
    for spec in MCP_PROTECTED_FIELDS {
        let pattern: Vec<&str> = spec.path.split('.').collect();
        if segments.len() < pattern.len() && prefix_matches(segments, &pattern[..segments.len()]) {
            return Some(spec);
        }
    }
    None
}

fn path_matches_pattern(segments: &[&str], pattern: &[&str]) -> bool {
    segments.len() >= pattern.len() && prefix_matches(&segments[..pattern.len()], pattern)
}

fn prefix_matches(segments: &[&str], pattern: &[&str]) -> bool {
    segments
        .iter()
        .zip(pattern.iter())
        .all(|(seg, pat)| *pat == "*" || *seg == *pat)
}

/// Returns true when `segments` holds a credential, token, or key that MUST use `{secret:KEY}`.
#[must_use]
pub fn is_secret_bearing_config_segments(segments: &[&str]) -> bool {
    match segments {
        ["camera_defaults", "username" | "password"]
        | ["event_forwarder", "mqtt", "password"]
        | ["reporting", "credential"]
        | ["external_auth", "oidc", "client_secret"]
        | ["external_auth", "proxy", "shared_secret"] => true,
        ["camera_ingest", "sources", _, "password"]
        | ["isapi_callbacks", "sources", _, "password"]
        | ["remote_relay", "ice_servers", _, "credential"] => true,
        [
            "configuration_templates",
            "templates",
            _,
            "values",
            "username_secret_reference" | "password_secret_reference",
        ] => true,
        ["storage", "archive", .., last]
            if matches!(
                *last,
                "password" | "secret_access_key" | "access_key_id" | "token"
            ) =>
        {
            true
        }
        [ns, _cam, "username" | "password" | "uid"] if !config::is_reserved_section(ns) => true,
        [
            ns,
            _cam,
            "tapo",
            "account_username" | "account_password" | "cloud_email" | "cloud_password",
        ] if !config::is_reserved_section(ns) => true,
        _ => false,
    }
}

/// Returns true when `dot_path` holds a credential, token, or key that MUST use `{secret:KEY}`.
#[must_use]
pub fn is_secret_bearing_config_path(dot_path: &str) -> bool {
    let normalized = dot_path.trim().trim_matches('.');
    if normalized.is_empty() {
        return false;
    }
    let segments: Vec<&str> = normalized.split('.').collect();
    is_secret_bearing_config_segments(&segments)
}

/// Returns true when `segments` is a camera RTSP URL field that must not embed plaintext secrets.
#[must_use]
pub fn is_rtsp_url_config_segments(segments: &[&str]) -> bool {
    matches!(
        segments,
        [ns, _cam, "main_rtsp_url" | "sub_rtsp_url"] if !config::is_reserved_section(ns)
    )
}

/// Returns true when `dot_path` is a camera RTSP URL field that must not embed plaintext secrets.
#[must_use]
pub fn is_rtsp_url_config_path(dot_path: &str) -> bool {
    let normalized = dot_path.trim().trim_matches('.');
    if normalized.is_empty() {
        return false;
    }
    let segments: Vec<&str> = normalized.split('.').collect();
    is_rtsp_url_config_segments(&segments)
}

/// Rejects `[access]` policy mutations over Bearer-authenticated MCP sessions.
pub(super) fn forbid_bearer_access_mutation(ctx: &McpContext<'_>) -> Result<(), ToolError> {
    if ctx.identity.principal.credential_binding().is_some() {
        return Err(ToolError::forbidden(
            "Bearer credentials cannot modify [access] trust settings. Use trusted local access instead.",
        ));
    }
    Ok(())
}

/// Validates that `raw` is a strict `{secret:KEY}` or `{secret:KEY|url}` reference whose key exists.
pub(super) fn validate_secret_reference_exists(
    config_path: &Path,
    raw: &str,
    field: &str,
) -> Result<(), ToolError> {
    if raw.is_empty() {
        return Err(structured_field_error(
            field,
            "must be a {secret:KEY} or {secret:KEY|url} reference",
        ));
    }
    if raw.trim().is_empty() {
        return Err(structured_field_error(
            field,
            "whitespace-only value is rejected. Provide a {secret:KEY} reference",
        ));
    }
    let Some(key) = config::extract_secret_reference_key(raw.trim()) else {
        return Err(structured_field_error(
            field,
            "must be a {secret:KEY} or {secret:KEY|url} reference. Raw credentials are rejected",
        ));
    };
    let exists = config::secret_key_exists(config_path, key).map_err(|error| {
        ToolError::internal(format!(
            "failed to verify secret key existence for {field}: {error}"
        ))
    })?;
    if !exists {
        return Err(structured_field_error(
            field,
            &format!("referenced secret key '{key}' does not exist in secrets.toml"),
        ));
    }
    Ok(())
}

/// Validates a `[cameras.<id>.tapo]` configuration block submitted over MCP.
pub(super) fn validate_tapo_mcp_config(
    config_path: &Path,
    tapo: &TapoCameraConfig,
) -> Result<(), ToolError> {
    for (field, val) in [
        ("tapo.account_username", tapo.account_username.as_deref()),
        ("tapo.account_password", tapo.account_password.as_deref()),
        ("tapo.cloud_email", tapo.cloud_email.as_deref()),
        ("tapo.cloud_password", tapo.cloud_password.as_deref()),
    ] {
        if let Some(raw) = val {
            validate_secret_reference_exists(config_path, raw, field)?;
        }
    }
    match tapo.protocol {
        Some(
            TapoControlProtocol::KlapAuto
            | TapoControlProtocol::KlapV1
            | TapoControlProtocol::KlapV2,
        ) => {
            if tapo.cloud_email.is_none() || tapo.cloud_password.is_none() {
                return Err(structured_field_error(
                    "tapo.protocol",
                    "klap_* protocols require both tapo.cloud_email and tapo.cloud_password references",
                ));
            }
        }
        Some(TapoControlProtocol::LegacyHttps) => {
            let has_cloud_pass = tapo.cloud_password.is_some();
            let has_account = tapo.account_username.is_some() && tapo.account_password.is_some();
            if !has_cloud_pass && !has_account {
                return Err(structured_field_error(
                    "tapo.protocol",
                    "legacy_https requires tapo.cloud_password or both tapo.account_username and tapo.account_password",
                ));
            }
        }
        Some(TapoControlProtocol::Auto) | None => {}
    }
    let secrets = config::load_secrets(config_path).map_err(|error| {
        ToolError::internal(format!("failed to load secrets.toml for tapo: {error}"))
    })?;
    let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
    let resolved = tapo
        .resolve_secrets(&|raw: &str| config::resolve_secret_references(config_path, raw))
        .map_err(|error| {
            structured_field_error("tapo", &redactor.redact_str(&error.to_string()))
        })?;
    resolved
        .validate()
        .map_err(|error| structured_field_error("tapo", &redactor.redact_str(&error.to_string())))
}

/// Validates that `[access].local_networks` retains both IPv4 and IPv6 loopback and rejects
/// catch-all global CIDRs (`0.0.0.0/0`, `::/0`) in `local_networks` and `trusted_proxies`.
pub(super) fn validate_access_anti_lockout(access: &AccessConfig) -> Result<(), ToolError> {
    let v4_loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6_loopback = IpAddr::V6(Ipv6Addr::LOCALHOST);
    for net in &access.local_networks {
        if net.prefix_len() == 0 {
            return Err(structured_field_error(
                "access.local_networks",
                "catch-all prefix /0 is forbidden in local_networks",
            ));
        }
    }
    for net in &access.trusted_proxies {
        if net.prefix_len() == 0 {
            return Err(structured_field_error(
                "access.trusted_proxies",
                "catch-all prefix /0 is forbidden in trusted_proxies",
            ));
        }
    }
    let has_v4 = access
        .local_networks
        .iter()
        .any(|net| net.contains(&v4_loopback));
    let has_v6 = access
        .local_networks
        .iter()
        .any(|net| net.contains(&v6_loopback));
    if !(has_v4 && has_v6) {
        return Err(structured_field_error(
            "access.local_networks",
            "local_networks must keep both IPv4 (127.0.0.1) and IPv6 (::1) loopback",
        ));
    }
    Ok(())
}

/// Builds a structured `ToolError::invalid_params_with_data` payload carrying `{ field, reason }`.
pub(super) fn structured_field_error(field: &str, reason: &str) -> ToolError {
    ToolError::invalid_params_with_data(
        format!("{field}: {reason}"),
        json!({
            "field": field,
            "reason": reason,
        }),
    )
}

/// Loads the raw `config.toml` table, secrets, and both current revisions (runtime and snapshot).
pub(super) fn load_config_table_and_revisions(
    config_path: &Path,
) -> Result<(toml::Table, config::Secrets, String, Option<String>), ToolError> {
    let text = std::fs::read_to_string(config_path)
        .map_err(|error| ToolError::internal(format!("failed to read config.toml: {error}")))?;
    let root: toml::Table = toml::from_str(&text)
        .map_err(|error| ToolError::internal(format!("failed to parse config.toml: {error}")))?;
    let secrets = config::load_secrets(config_path)
        .map_err(|error| ToolError::internal(format!("failed to load secrets.toml: {error}")))?;
    let current = config::validated_configuration_table_with_secrets(config_path, &root, &secrets)
        .map_err(|error| {
            ToolError::internal(format!("current configuration is invalid: {error}"))
        })?;
    let runtime_rev = configuration_revision(&current);
    let snapshot_rev = configuration::snapshot_revision_for_table(config_path, &root).ok();
    Ok((root, secrets, runtime_rev, snapshot_rev))
}

/// Verifies `expected` against the locked single-read `(runtime_rev, snapshot_rev)` pair.
pub(super) fn verify_locked_revision(
    expected: &str,
    runtime_rev: &str,
    snapshot_rev: Option<&str>,
) -> Result<(), ToolError> {
    if expected == runtime_rev || snapshot_rev == Some(expected) {
        return Ok(());
    }
    Err(ToolError::invalid_params_with_data(
        format!("configuration revision conflict: expected {expected}, current is {runtime_rev}"),
        json!({
            "expected_configuration_revision": expected,
            "current_configuration_revision": runtime_rev,
        }),
    ))
}

/// Atomically mutates, validates, and writes `config.toml` under the shared `config_update` lock.
pub(super) fn commit_config_table_update<F>(
    ctx: &McpContext<'_>,
    expected_revision: &str,
    mutate: F,
) -> Result<(Config, String), ToolError>
where
    F: FnOnce(&mut toml::Table, &Path, &config::Secrets) -> Result<(), ToolError>,
{
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal(
            "configuration path is unavailable on this server",
        ));
    };
    let expected = expected_revision.trim();
    if expected.is_empty() {
        return Err(ToolError::invalid_params(
            "expected_configuration_revision is required",
        ));
    }
    let _guard = ctx
        .state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (mut root, secrets, runtime_rev, snapshot_rev) =
        load_config_table_and_revisions(config_path)?;
    verify_locked_revision(expected, &runtime_rev, snapshot_rev.as_deref())?;
    mutate(&mut root, config_path, &secrets)?;
    let validated =
        config::validated_configuration_table_with_secrets(config_path, &root, &secrets).map_err(
            |error| {
                let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
                ToolError::invalid_params(format!(
                    "configuration validation failed: {}",
                    redactor.redact_str(&error.to_string())
                ))
            },
        )?;
    validate_access_anti_lockout(&validated.access)?;
    let serialized = toml::to_string_pretty(&root).map_err(|error| {
        ToolError::internal(format!("failed to serialize updated config.toml: {error}"))
    })?;
    config::write_private_file_atomically(config_path, serialized.as_bytes()).map_err(|error| {
        ToolError::internal(format!("failed to persist config.toml atomically: {error}"))
    })?;
    ctx.state.mcp.refresh_secrets(config_path, secrets);
    let next_revision = configuration_revision(&validated);
    Ok((validated, next_revision))
}

/// Returns whether a server is running under `keeppeek-supervisor` with restart control wired.
pub(super) fn is_supervised_restart_available(state: &ServerState) -> bool {
    state
        .restart_control
        .as_ref()
        .is_some_and(|control| control.supervised)
}
