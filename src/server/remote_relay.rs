//! Server control-plane dispatch for optional outbound remote relay signaling.
//!
//! All actions require `AccessRole::Administrator`. Relay tokens and Ed25519 private keys are
//! stored only in `secrets.toml` and referenced from `config.toml` via `{secret:KEY}`.

use crate::{
    access::AccessRole,
    api::proto::{self, ok as control_ok, remote_relay_command, remote_relay_result},
    config::{
        self,
        remote_relay::{
            DEFAULT_NVR_ED25519_KEY_SECRET_KEY, DEFAULT_RELAY_TOKEN_SECRET_KEY, Settings,
            default_nvr_ed25519_key_ref, default_relay_token_ref, validate_service_origin,
        },
        secrets_store,
    },
    relay::{RemoteRelayTunnelState, claim_pairing_code, load_or_generate_ed25519_keypair},
};
use std::path::Path;
use uuid::Uuid;

use super::{ApiPrincipal, ControlCommandError, ServerState};

/// Capability advertised in `ServerCapabilities.capability_ids`.
pub(super) const CAPABILITY_ID: &str = "keeppeek.remote-relay.v1";

pub(super) const fn required_role(_command: &proto::RemoteRelayCommand) -> AccessRole {
    AccessRole::Administrator
}

pub(super) const fn audit_operation(command: &proto::RemoteRelayCommand) -> Option<&'static str> {
    match command.action {
        Some(remote_relay_command::Action::UpdateRemoteRelaySettings(_)) => {
            Some("remote_relay_settings_update")
        }
        Some(remote_relay_command::Action::RedeemPairingCode(_)) => {
            Some("remote_relay_pair_redeem")
        }
        Some(remote_relay_command::Action::UnpairRemoteRelay(_)) => Some("remote_relay_unpair"),
        _ => None,
    }
}

pub(super) fn dispatch(
    state: &ServerState,
    principal: &ApiPrincipal,
    command: proto::RemoteRelayCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    if !matches!(principal.role, AccessRole::Administrator) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            "administrator role is required",
        ));
    }
    let config_path = state.camera_config_path.as_deref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "configuration path is unavailable",
        )
    })?;
    let result = match command.action {
        Some(remote_relay_command::Action::GetRemoteRelaySettings(_)) => {
            let settings = load_current_settings(config_path)?;
            remote_relay_result::Result::Settings(proto_settings(&settings))
        }
        Some(remote_relay_command::Action::UpdateRemoteRelaySettings(req)) => {
            let updated = update_settings(state, config_path, &req)?;
            if let Some(handle) = &state.remote_relay {
                handle.request_reload();
            }
            remote_relay_result::Result::Settings(proto_settings(&updated))
        }
        Some(remote_relay_command::Action::GetRemoteRelayStatus(_)) => {
            let settings = load_current_settings(config_path)?;
            let status = if let Some(handle) = &state.remote_relay {
                proto_status(handle.status_snapshot())
            } else {
                proto::RemoteRelayStatus {
                    state: if settings.enabled {
                        proto::RemoteRelayState::Unpaired as i32
                    } else {
                        proto::RemoteRelayState::Disabled as i32
                    },
                    paired: settings.is_paired(),
                    nvr_id: settings.nvr_id.unwrap_or_default(),
                    active_sessions: 0,
                    max_sessions: crate::relay::MAX_RELAY_SESSIONS as u32,
                    last_connected_at_ms: None,
                    last_error_at_ms: None,
                    last_error: String::new(),
                    reconnect_attempts: 0,
                    public_key_ed25519: String::new(),
                }
            };
            remote_relay_result::Result::Status(status)
        }
        Some(remote_relay_command::Action::RedeemPairingCode(req)) => {
            let pairing = redeem_pairing_code(state, config_path, &req)?;
            if let Some(handle) = &state.remote_relay {
                handle.request_reload();
            }
            remote_relay_result::Result::Pairing(pairing)
        }
        Some(remote_relay_command::Action::UnpairRemoteRelay(_)) => {
            unpair_remote_relay(state, config_path)?;
            if let Some(handle) = &state.remote_relay {
                handle.request_reload();
            }
            remote_relay_result::Result::Unpair(proto::RemoteRelayUnpairResult { unpaired: true })
        }
        None => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "remote relay action is required",
            ));
        }
    };
    Ok(control_ok::Result::RemoteRelayResult(
        proto::RemoteRelayResult {
            result: Some(result),
        },
    ))
}

fn load_current_settings(config_path: &Path) -> Result<Settings, ControlCommandError> {
    let cfg = config::load_config(config_path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("failed to load configuration: {error}"),
        )
    })?;
    Ok(cfg.remote_relay)
}

fn update_settings(
    state: &ServerState,
    config_path: &Path,
    req: &proto::UpdateRemoteRelaySettings,
) -> Result<Settings, ControlCommandError> {
    let _guard = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut settings = load_current_settings(config_path)?;
    if settings.revision != req.expected_revision {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "remote relay settings revision mismatch",
        ));
    }
    settings.enabled = req.enabled;
    if let Some(origin) = &req.service_origin {
        let validated = validate_service_origin(origin).map_err(|error| {
            ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, error.to_string())
        })?;
        settings.service_origin = Some(validated);
    }
    if let Some(keepalive) = req.keepalive_secs {
        settings.keepalive_secs = keepalive;
        settings.keepalive_secs = settings.clamped_keepalive_secs();
    }
    settings.revision = settings.revision.saturating_add(1);
    persist_settings(config_path, &settings)?;
    Ok(settings)
}

fn redeem_pairing_code(
    state: &ServerState,
    config_path: &Path,
    req: &proto::RedeemPairingCode,
) -> Result<proto::RemoteRelayPairingResult, ControlCommandError> {
    let _guard = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut settings = load_current_settings(config_path)?;
    let origin_raw = req
        .service_origin
        .as_deref()
        .or(settings.service_origin.as_deref())
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "service_origin is required to redeem a pairing code",
            )
        })?;
    let origin = validate_service_origin(origin_raw).map_err(|error| {
        ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, error.to_string())
    })?;
    let secrets_path = config::secrets_path(config_path);
    let secrets = config::load_secrets(config_path).unwrap_or_default();
    let existing_key = secrets.get(DEFAULT_NVR_ED25519_KEY_SECRET_KEY);
    let (kp, priv_b64, pub_b64) = load_or_generate_ed25519_keypair(existing_key)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let nvr_id = settings
        .nvr_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let claim = claim_pairing_code(&origin, &req.code, &nvr_id, &pub_b64, &kp).map_err(|e| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("pairing claim failed: {e}"),
        )
    })?;
    secrets_store::set_secret_entry_with_lock(
        &secrets_path,
        &state.config_update,
        DEFAULT_NVR_ED25519_KEY_SECRET_KEY,
        priv_b64.as_str(),
    )
    .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    secrets_store::set_secret_entry_with_lock(
        &secrets_path,
        &state.config_update,
        DEFAULT_RELAY_TOKEN_SECRET_KEY,
        claim.signal_token.as_str(),
    )
    .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    settings.enabled = true;
    settings.service_origin = Some(origin);
    settings.nvr_id = Some(claim.nvr_id.clone());
    settings.relay_token = Some(default_relay_token_ref());
    settings.nvr_ed25519_key = Some(default_nvr_ed25519_key_ref());
    settings.revision = settings.revision.saturating_add(1);
    persist_settings(config_path, &settings)?;
    Ok(proto::RemoteRelayPairingResult {
        nvr_id: claim.nvr_id,
        signaling_url: claim.signaling_url,
        public_key_ed25519: pub_b64,
        expires_at_ms: claim.expires_at.map(|s| s.saturating_mul(1000)),
        rotate_after_ms: claim.rotate_after.map(|s| s.saturating_mul(1000)),
    })
}

fn unpair_remote_relay(state: &ServerState, config_path: &Path) -> Result<(), ControlCommandError> {
    let _guard = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut settings = load_current_settings(config_path)?;
    settings.enabled = false;
    settings.nvr_id = None;
    settings.relay_token = None;
    settings.revision = settings.revision.saturating_add(1);
    persist_settings(config_path, &settings)?;
    let secrets_path = config::secrets_path(config_path);
    let _ = secrets_store::remove_secret_entry_with_lock(
        &secrets_path,
        &state.config_update,
        DEFAULT_RELAY_TOKEN_SECRET_KEY,
    );
    Ok(())
}

fn persist_settings(config_path: &Path, settings: &Settings) -> Result<(), ControlCommandError> {
    let raw = std::fs::read_to_string(config_path)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let mut root: toml::Table = toml::from_str(&raw)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let value = toml::Value::try_from(settings)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    root.insert("remote_relay".to_owned(), value);
    let serialized = toml::to_string_pretty(&root)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let tmp = config_path.with_extension("toml.tmp");
    std::fs::write(&tmp, serialized)
        .and_then(|()| std::fs::rename(&tmp, config_path))
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))
}

fn proto_settings(settings: &Settings) -> proto::RemoteRelaySettings {
    proto::RemoteRelaySettings {
        revision: settings.revision,
        enabled: settings.enabled,
        service_origin: settings.service_origin.clone().unwrap_or_default(),
        keepalive_secs: settings.clamped_keepalive_secs(),
        nvr_id: settings.nvr_id.clone().unwrap_or_default(),
        paired: settings.is_paired(),
        static_ice_server_count: settings.ice_servers.len() as u32,
    }
}

fn proto_status(snapshot: crate::relay::RemoteRelayStatusSnapshot) -> proto::RemoteRelayStatus {
    let state = match snapshot.state {
        RemoteRelayTunnelState::Disabled => proto::RemoteRelayState::Disabled,
        RemoteRelayTunnelState::Unpaired => proto::RemoteRelayState::Unpaired,
        RemoteRelayTunnelState::Connecting => proto::RemoteRelayState::Connecting,
        RemoteRelayTunnelState::Connected => proto::RemoteRelayState::Connected,
        RemoteRelayTunnelState::BackingOff => proto::RemoteRelayState::BackingOff,
        RemoteRelayTunnelState::StoppedSubscriptionInactive => {
            proto::RemoteRelayState::StoppedSubscriptionInactive
        }
        RemoteRelayTunnelState::Revoked => proto::RemoteRelayState::Revoked,
        RemoteRelayTunnelState::Error => proto::RemoteRelayState::Error,
    };
    proto::RemoteRelayStatus {
        state: state as i32,
        paired: snapshot.paired,
        nvr_id: snapshot.nvr_id,
        active_sessions: snapshot.active_sessions,
        max_sessions: snapshot.max_sessions,
        last_connected_at_ms: snapshot.last_connected_at_ms,
        last_error_at_ms: snapshot.last_error_at_ms,
        last_error: snapshot.last_error,
        reconnect_attempts: snapshot.reconnect_attempts,
        public_key_ed25519: snapshot.public_key_ed25519,
    }
}
