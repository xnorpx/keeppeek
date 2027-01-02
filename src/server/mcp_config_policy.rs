//! Authoritative MCP configuration parity security policy and atomic TOML persistence helpers.
//!
//! Enforces `MCP_PROTECTED_FIELDS`, strict `{secret:KEY}` reference validation (including key
//! existence in `secrets.toml`), Tapo protocol/TLS rules, and loopback anti-lockout checks.

use super::{
    ServerState, configuration_revision,
    mcp::{McpContext, ToolError},
};
use crate::{
    cameras::tapo::{TapoCameraConfig, TapoControlProtocol, TapoTlsMode},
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
        reason: "External authentication providers require interactive browser verification proof and are forbidden over MCP",
    },
    ProtectedFieldSpec {
        path: "external_identities",
        reason: "Provisioned external identity records are server-managed",
    },
    ProtectedFieldSpec {
        path: "mcp.enabled",
        reason: "MCP must never enable itself; use disable_mcp_access to turn MCP off",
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

/// Returns the matching protected field specification if `dot_path` is forbidden from MCP writes.
#[must_use]
pub fn is_protected_config_path(dot_path: &str) -> Option<&'static ProtectedFieldSpec> {
    let normalized = dot_path.trim().trim_matches('.');
    if normalized.is_empty() {
        return None;
    }
    let segments: Vec<&str> = normalized.split('.').collect();
    // Any non-reserved top-level table is a camera namespace; protect `<ns>.<cam>.profile_identity`.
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
        if path_matches_pattern(&segments, &pattern) {
            return Some(spec);
        }
    }
    None
}

fn path_matches_pattern(segments: &[&str], pattern: &[&str]) -> bool {
    // Match exact path, child path beneath a protected subtree, or parent replacing a protected key.
    let min_len = segments.len().min(pattern.len());
    for i in 0..min_len {
        if pattern[i] != "*" && segments[i] != pattern[i] {
            return false;
        }
    }
    segments.len() >= pattern.len()
}

/// Returns true when `dot_path` holds a credential, token, or key that MUST use `{secret:KEY}`.
#[must_use]
pub fn is_secret_bearing_config_path(dot_path: &str) -> bool {
    let normalized = dot_path.trim().trim_matches('.');
    let segments: Vec<&str> = normalized.split('.').collect();
    match segments.as_slice() {
        ["camera_defaults", "username" | "password"]
        | ["event_forwarder", "mqtt", "password"]
        | ["reporting", "credential"]
        | ["external_auth", "oidc", "client_secret"]
        | ["external_auth", "proxy", "shared_secret"] => true,
        ["camera_ingest", "sources", _, "password"]
        | ["isapi_callbacks", "sources", _, "password"] => true,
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

/// Returns true when `dot_path` is a camera RTSP URL field that must not embed plaintext credentials.
#[must_use]
pub fn is_rtsp_url_config_path(dot_path: &str) -> bool {
    let normalized = dot_path.trim().trim_matches('.');
    let segments: Vec<&str> = normalized.split('.').collect();
    matches!(
        segments.as_slice(),
        [ns, _cam, "main_rtsp_url" | "sub_rtsp_url"] if !config::is_reserved_section(ns)
    )
}

/// Validates that `raw` is a strict `{secret:KEY}` or `{secret:KEY|url}` reference whose key exists.
pub(super) fn validate_secret_reference_exists(
    config_path: &Path,
    raw: &str,
    field: &str,
) -> Result<(), ToolError> {
    let trimmed = raw.trim();
    let Some(key) = config::extract_secret_reference_key(trimmed) else {
        return Err(structured_field_error(
            field,
            "must be a {secret:KEY} or {secret:KEY|url} reference; raw credentials are rejected",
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
    for (field, value) in [
        ("tapo.account_username", tapo.account_username.as_deref()),
        ("tapo.account_password", tapo.account_password.as_deref()),
        ("tapo.cloud_email", tapo.cloud_email.as_deref()),
        ("tapo.cloud_password", tapo.cloud_password.as_deref()),
    ] {
        if let Some(raw) = value {
            validate_secret_reference_exists(config_path, raw, field)?;
        }
    }
    if let Some(port) = tapo.control_port
        && port == 0
    {
        return Err(structured_field_error(
            "tapo.control_port",
            "control_port must be between 1 and 65535",
        ));
    }
    if let Some(port) = tapo.media_port
        && port == 0
    {
        return Err(structured_field_error(
            "tapo.media_port",
            "media_port must be between 1 and 65535",
        ));
    }
    if let Some(channel) = tapo.media_channel
        && channel > 15
    {
        return Err(structured_field_error(
            "tapo.media_channel",
            "media_channel must be between 0 and 15",
        ));
    }
    match tapo.protocol {
        Some(
            TapoControlProtocol::KlapV1
            | TapoControlProtocol::KlapV2
            | TapoControlProtocol::KlapAuto,
        ) => {
            if tapo.cloud_email.is_none() || tapo.cloud_password.is_none() {
                return Err(structured_field_error(
                    "tapo.protocol",
                    "KLAP protocols require both tapo.cloud_email and tapo.cloud_password secret references",
                ));
            }
        }
        Some(TapoControlProtocol::LegacyHttps) => {
            let has_cloud = tapo.cloud_password.is_some();
            let has_account = tapo.account_username.is_some() && tapo.account_password.is_some();
            if !has_cloud && !has_account {
                return Err(structured_field_error(
                    "tapo.protocol",
                    "legacy_https requires tapo.cloud_password or explicit tapo.account_username and tapo.account_password secret references",
                ));
            }
        }
        Some(TapoControlProtocol::Auto) | None => {}
    }
    match tapo.tls_mode {
        Some(TapoTlsMode::PinnedSha256) => {
            let valid = tapo.tls_sha256.as_deref().is_some_and(is_valid_sha256_hex);
            if !valid {
                return Err(structured_field_error(
                    "tapo.tls_sha256",
                    "tls_mode 'pinned_sha256' requires a 64-character hexadecimal SHA-256 fingerprint",
                ));
            }
        }
        Some(TapoTlsMode::Strict) if tapo.tls_sha256.is_some() => {
            return Err(structured_field_error(
                "tapo.tls_sha256",
                "tls_mode 'strict' cannot be combined with tls_sha256",
            ));
        }
        _ => {
            if let Some(fp) = tapo.tls_sha256.as_deref()
                && !is_valid_sha256_hex(fp)
            {
                return Err(structured_field_error(
                    "tapo.tls_sha256",
                    "tls_sha256 must be a 64-character hexadecimal SHA-256 fingerprint",
                ));
            }
        }
    }
    Ok(())
}

fn is_valid_sha256_hex(raw: &str) -> bool {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| *ch != ':' && *ch != ' ')
        .collect();
    cleaned.len() == 64 && cleaned.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Ensures `[access].local_networks` retains loopback trust so MCP cannot lock out local admin.
pub(super) fn validate_access_anti_lockout(access: &AccessConfig) -> Result<(), ToolError> {
    let v4_loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let v6_loopback = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let keeps_loopback = access
        .local_networks
        .iter()
        .any(|net| net.contains(&v4_loopback) || net.contains(&v6_loopback));
    if !keeps_loopback {
        return Err(structured_field_error(
            "access.local_networks",
            "local_networks must retain loopback (127.0.0.0/8 or ::1/128) to prevent administrator lockout",
        ));
    }
    Ok(())
}

/// Builds a structured `ToolError::invalid_params` payload carrying `{ field, reason }`.
pub(super) fn structured_field_error(field: &str, reason: &str) -> ToolError {
    ToolError::invalid_params_with_data(
        format!("{field}: {reason}"),
        json!({
            "field": field,
            "reason": reason,
        }),
    )
}

/// Checks whether `expected` matches either the runtime config revision or the full snapshot revision.
pub(super) fn revision_matches_current(
    state: &ServerState,
    expected: &str,
    current_runtime_rev: &str,
) -> bool {
    expected == current_runtime_rev
        || super::configuration::current_snapshot_revision(state).as_deref() == Some(expected)
}

/// Loads the raw `config.toml` table and current `configuration_revision`.
pub(super) fn load_config_table_and_revision(
    config_path: &Path,
) -> Result<(toml::Table, config::Secrets, String), ToolError> {
    let text = std::fs::read_to_string(config_path)
        .map_err(|error| ToolError::internal(format!("failed to read config.toml: {error}")))?;
    let root: toml::Table = toml::from_str(&text)
        .map_err(|error| ToolError::internal(format!("failed to parse config.toml: {error}")))?;
    let secrets = config::load_secrets(config_path)
        .map_err(|error| ToolError::internal(format!("failed to load secrets.toml: {error}")))?;
    let current = config::validate_config_table(&root, &secrets).map_err(|error| {
        ToolError::internal(format!("current configuration is invalid: {error}"))
    })?;
    let revision = configuration_revision(&current);
    Ok((root, secrets, revision))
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
    let (mut root, secrets, current_rev) = load_config_table_and_revision(config_path)?;
    if !revision_matches_current(ctx.state, expected, &current_rev) {
        return Err(ToolError::invalid_params_with_data(
            format!(
                "configuration revision conflict: expected {expected}, current is {current_rev}"
            ),
            json!({
                "expected_configuration_revision": expected,
                "current_configuration_revision": current_rev,
            }),
        ));
    }
    mutate(&mut root, config_path, &secrets)?;
    let validated = config::validate_config_table(&root, &secrets).map_err(|error| {
        let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
        ToolError::invalid_params(format!(
            "configuration validation failed: {}",
            redactor.redact_str(&error.to_string())
        ))
    })?;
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
