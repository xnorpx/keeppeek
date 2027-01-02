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
            default_nvr_ed25519_key_ref, default_relay_token_ref, effective_service_origin,
            is_test_loopback_origin_active, parse_test_loopback_origin, validate_service_origin,
        },
        secrets_store,
    },
    relay::{
        PairingClaimResponse, RemoteRelayTunnelState, claim_pairing_code,
        load_or_generate_ed25519_keypair, normalize_pairing_code,
    },
};
use std::path::Path;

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
                handle.notify_config_changed(&updated, None);
            }
            sync_webrtc_nat_mapping(state, config_path, updated.enabled);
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
            let (pairing, updated, pub_b64) = redeem_pairing_code(state, config_path, &req)?;
            if let Some(handle) = &state.remote_relay {
                handle.notify_config_changed(&updated, Some(pub_b64));
            }
            sync_webrtc_nat_mapping(state, config_path, updated.enabled);
            remote_relay_result::Result::Pairing(pairing)
        }
        Some(remote_relay_command::Action::UnpairRemoteRelay(_)) => {
            let updated = unpair_remote_relay(state, config_path)?;
            if let Some(handle) = &state.remote_relay {
                handle.notify_config_changed(&updated, None);
            }
            sync_webrtc_nat_mapping(state, config_path, updated.enabled);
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

fn sync_webrtc_nat_mapping(state: &ServerState, config_path: &Path, remote_relay_enabled: bool) {
    if let Ok(cfg) = config::load_config(config_path) {
        let should_map = cfg.webrtc.network_config(remote_relay_enabled).nat_mapping;
        state.webrtc.set_nat_mapping_enabled(should_map);
    }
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

fn ensure_hardcoded_origin(requested: Option<&str>) -> Result<(), ControlCommandError> {
    let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let effective = effective_service_origin();
    let validated = if is_test_loopback_origin_active() {
        parse_test_loopback_origin(raw).ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("remote relay origin is fixed to {effective}"),
            )
        })?
    } else {
        validate_service_origin(raw).map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("remote relay origin is fixed to {effective}"),
            )
        })?
    };
    if validated != effective {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("remote relay origin is fixed to {effective}"),
        ));
    }
    Ok(())
}

fn update_settings(
    state: &ServerState,
    config_path: &Path,
    req: &proto::UpdateRemoteRelaySettings,
) -> Result<Settings, ControlCommandError> {
    ensure_hardcoded_origin(req.service_origin.as_deref())?;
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
) -> Result<(proto::RemoteRelayPairingResult, Settings, String), ControlCommandError> {
    ensure_hardcoded_origin(req.service_origin.as_deref())?;
    let normalized_code = normalize_pairing_code(&req.code).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "pairing code must be 8 valid characters (for example ABCD-1234)",
        )
    })?;
    let (nvr_id, kp, priv_b64, pub_b64) = {
        let _guard = state
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cfg = config::load_config(config_path).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("failed to load configuration: {error}"),
            )
        })?;
        let secrets = config::load_secrets(config_path).unwrap_or_default();
        let existing_key = secrets.get(DEFAULT_NVR_ED25519_KEY_SECRET_KEY);
        let (kp, priv_b64, pub_b64) =
            load_or_generate_ed25519_keypair(existing_key).map_err(|e| {
                ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string())
            })?;
        let nvr_id = crate::relay::resolve_pairing_nvr_id(
            cfg.remote_relay.nvr_id.as_deref(),
            cfg.cloud_notifications.nvr_id.as_deref(),
        );
        (nvr_id, kp, priv_b64, pub_b64)
    };
    let origin = effective_service_origin();
    let claim =
        claim_pairing_code(&origin, &normalized_code, &nvr_id, &pub_b64, &kp).map_err(|e| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("pairing claim failed: {e}"),
            )
        })?;
    let updated = commit_pairing_claim(state, config_path, &claim, priv_b64.as_str())?;
    let pairing = proto::RemoteRelayPairingResult {
        nvr_id: claim.nvr_id,
        signaling_url: claim.signaling_url,
        public_key_ed25519: pub_b64.clone(),
        expires_at_ms: claim.expires_at.map(|s| s.saturating_mul(1000)),
        rotate_after_ms: claim.rotate_after.map(|s| s.saturating_mul(1000)),
    };
    Ok((pairing, updated, pub_b64))
}

fn commit_pairing_claim(
    state: &ServerState,
    config_path: &Path,
    claim: &PairingClaimResponse,
    priv_b64: &str,
) -> Result<Settings, ControlCommandError> {
    let settings = {
        let _guard = state
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut settings = load_current_settings(config_path)?;
        let secrets_path = config::secrets_path(config_path);
        secrets_store::set_secret_entry_locked(
            &secrets_path,
            DEFAULT_NVR_ED25519_KEY_SECRET_KEY,
            priv_b64,
        )
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
        secrets_store::set_secret_entry_locked(
            &secrets_path,
            DEFAULT_RELAY_TOKEN_SECRET_KEY,
            claim.signal_token.as_str(),
        )
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
        settings.enabled = true;
        settings.nvr_id = Some(claim.nvr_id.clone());
        settings.relay_token = Some(default_relay_token_ref());
        settings.nvr_ed25519_key = Some(default_nvr_ed25519_key_ref());
        settings.revision = settings.revision.saturating_add(1);
        persist_settings(config_path, &settings)?;
        settings
    };
    // Release config_update before register_paired_mobile_ed25519_key locks it again.
    if let Some(app_pubkey) = claim
        .app_pubkey_ed25519
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let now_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(i64::MAX);
        state
            .access_manager()
            .register_paired_mobile_ed25519_key(&claim.nvr_id, app_pubkey, now_ms)
            .map_err(|e| {
                ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string())
            })?;
    }
    Ok(settings)
}

fn unpair_remote_relay(
    state: &ServerState,
    config_path: &Path,
) -> Result<Settings, ControlCommandError> {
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
    let _ =
        secrets_store::remove_secret_entry_locked(&secrets_path, DEFAULT_RELAY_TOKEN_SECRET_KEY);
    Ok(settings)
}

fn persist_settings(config_path: &Path, settings: &Settings) -> Result<(), ControlCommandError> {
    let raw = std::fs::read_to_string(config_path)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let mut root: toml::Table = toml::from_str(&raw)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    let value = toml::Value::try_from(settings)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))?;
    root.insert("remote_relay".to_owned(), value);
    config::write_configuration_table(config_path, &root)
        .map_err(|e| ControlCommandError::new(proto::ErrorCode::Internal, 500, e.to_string()))
}

fn proto_settings(settings: &Settings) -> proto::RemoteRelaySettings {
    proto::RemoteRelaySettings {
        revision: settings.revision,
        enabled: settings.enabled,
        service_origin: effective_service_origin(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{RecordingDemand, StorageConfig};
    use crate::webrtc::WebRtc;
    use std::collections::HashMap;
    use std::time::Duration;
    use uuid::Uuid;

    struct TempConfigDir(std::path::PathBuf);

    impl TempConfigDir {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("keeppeek-remote-relay-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write_minimal_config(&self) -> std::path::PathBuf {
            let path = self.0.join("config.toml");
            std::fs::write(&path, "host = \"127.0.0.1\"\nport = 8081\n").unwrap();
            path
        }
    }

    impl Drop for TempConfigDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_state(config_path: &Path) -> ServerState {
        let cfg = config::load_config(config_path).unwrap();
        let mut state = ServerState::new(
            &cfg,
            &HashMap::new(),
            &HashMap::new(),
            &StorageConfig::default(),
            RecordingDemand::new(Duration::from_secs(5)),
            WebRtc::new(),
        )
        .with_camera_config_path(config_path.to_path_buf());
        state.access_manager = crate::access::AccessManager::open_with_config_update(
            config_path,
            crate::access::AccessKey::unset(),
            state.config_update.clone(),
        )
        .unwrap();
        state
    }

    #[test]
    fn commit_pairing_claim_persists_secrets_and_config_without_deadlock() {
        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);
        let (_, priv_b64, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let claim = PairingClaimResponse {
            nvr_id: "nvr-paired-1".to_owned(),
            signaling_url: "wss://relay.example/api/v1/signal/nvr".to_owned(),
            signal_token: "sig-token-123".to_owned(),
            events_token: "evt-token-456".to_owned(),
            rotate_after: None,
            expires_at: None,
            app_pubkey_ed25519: None,
        };

        let updated =
            commit_pairing_claim(&state, &config_path, &claim, priv_b64.as_str()).unwrap();

        assert!(updated.enabled);
        assert!(updated.is_paired());
        assert_eq!(updated.revision, 1);

        let loaded = config::load_config(&config_path).unwrap();
        assert_eq!(loaded.remote_relay, updated);
        let secrets = config::load_secrets(&config_path).unwrap();
        assert_eq!(
            secrets.get(DEFAULT_RELAY_TOKEN_SECRET_KEY),
            Some("sig-token-123")
        );
        assert_eq!(
            secrets.get(DEFAULT_NVR_ED25519_KEY_SECRET_KEY),
            Some(priv_b64.as_str())
        );
    }

    #[test]
    fn unpair_remote_relay_removes_token_without_deadlock() {
        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);
        let (_, priv_b64, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let claim = PairingClaimResponse {
            nvr_id: "nvr-paired-2".to_owned(),
            signaling_url: "wss://keeppeek.app/api/v1/signal/nvr".to_owned(),
            signal_token: "sig-token-abc".to_owned(),
            events_token: "evt-token-def".to_owned(),
            rotate_after: None,
            expires_at: None,
            app_pubkey_ed25519: None,
        };
        commit_pairing_claim(&state, &config_path, &claim, priv_b64.as_str()).unwrap();

        let unpaired = unpair_remote_relay(&state, &config_path).unwrap();
        assert!(!unpaired.enabled);
        assert!(!unpaired.is_paired());
        assert_eq!(unpaired.nvr_id, None);
        assert_eq!(unpaired.relay_token, None);
        assert_eq!(unpaired.revision, 2);

        let secrets = config::load_secrets(&config_path).unwrap();
        assert_eq!(secrets.get(DEFAULT_RELAY_TOKEN_SECRET_KEY), None);
    }

    #[test]
    fn update_settings_clamps_keepalive_rejects_custom_origin_and_enforces_revision() {
        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);

        let bad_origin = update_settings(
            &state,
            &config_path,
            &proto::UpdateRemoteRelaySettings {
                expected_revision: 0,
                enabled: true,
                service_origin: Some("https://evil.example".to_owned()),
                keepalive_secs: None,
            },
        )
        .unwrap_err();
        assert_eq!(bad_origin._http_status, 400);
        assert_eq!(bad_origin.code, proto::ErrorCode::InvalidRequest);

        let updated = update_settings(
            &state,
            &config_path,
            &proto::UpdateRemoteRelaySettings {
                expected_revision: 0,
                enabled: true,
                service_origin: None,
                keepalive_secs: Some(99),
            },
        )
        .unwrap();
        assert!(updated.enabled);
        assert_eq!(updated.revision, 1);
        assert_eq!(updated.keepalive_secs, 45);

        let conflict = update_settings(
            &state,
            &config_path,
            &proto::UpdateRemoteRelaySettings {
                expected_revision: 0,
                enabled: false,
                service_origin: None,
                keepalive_secs: None,
            },
        )
        .unwrap_err();
        assert_eq!(conflict._http_status, 409);
    }

    #[test]
    fn redeem_pairing_code_rejects_invalid_code_and_custom_origin_before_network() {
        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);

        let bad_code = redeem_pairing_code(
            &state,
            &config_path,
            &proto::RedeemPairingCode {
                code: "BAD".to_owned(),
                service_origin: None,
            },
        )
        .unwrap_err();
        assert_eq!(bad_code._http_status, 400);
        assert_eq!(bad_code.code, proto::ErrorCode::InvalidRequest);

        for rejected in ["https://evil.example", "http://keeppeek.app"] {
            let err = redeem_pairing_code(
                &state,
                &config_path,
                &proto::RedeemPairingCode {
                    code: "ABCD-1234".to_owned(),
                    service_origin: Some(rejected.to_owned()),
                },
            )
            .unwrap_err();
            assert_eq!(err._http_status, 400);
            assert_eq!(err.code, proto::ErrorCode::InvalidRequest);
        }
    }

    #[test]
    fn capability_advertised_without_notifications_when_config_path_exists() {
        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);
        assert!(state.notifications.is_none());
        let caps = super::super::server_capability_ids(&state);
        assert!(caps.iter().any(|cap| cap == CAPABILITY_ID));
    }

    #[test]
    fn commit_pairing_claim_registers_app_ed25519_pubkey() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest as _, Sha256};

        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);
        let (_, nvr_priv_b64, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let (app_kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let app_pub_bytes = app_kp.verifying_key().to_bytes();
        let app_pub_b64url = URL_SAFE_NO_PAD.encode(app_pub_bytes);
        let expected_key_id = Sha256::digest(app_pub_bytes)[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10";
        let claim = PairingClaimResponse {
            nvr_id: nvr_id.to_owned(),
            signaling_url: "wss://keeppeek.app/api/v1/signal/nvr".to_owned(),
            signal_token: "sig-token-e2e".to_owned(),
            events_token: "evt-token-e2e".to_owned(),
            rotate_after: None,
            expires_at: None,
            app_pubkey_ed25519: Some(app_pub_b64url),
        };

        commit_pairing_claim(&state, &config_path, &claim, nvr_priv_b64.as_str()).unwrap();
        let now_ms = 1_800_000_000_000;
        let stored = state
            .access_manager()
            .paired_mobile_pubkey(&expected_key_id, nvr_id, now_ms);
        assert_eq!(stored.as_deref(), Some(app_pub_bytes.as_slice()));
        let loaded = config::load_config(&config_path).unwrap();
        assert!(loaded.remote_relay.enabled);
        assert_eq!(loaded.remote_relay.nvr_id.as_deref(), Some(nvr_id));
    }

    #[test]
    fn resolve_pairing_nvr_id_reuses_cloud_notifications_id() {
        assert_eq!(
            crate::relay::resolve_pairing_nvr_id(Some("relay-id"), Some("cloud-id")),
            "relay-id"
        );
        assert_eq!(
            crate::relay::resolve_pairing_nvr_id(None, Some("  cloud-id  ")),
            "cloud-id"
        );
        let generated = crate::relay::resolve_pairing_nvr_id(None, None);
        assert!(Uuid::parse_str(&generated).is_ok());
    }

    #[test]
    fn relayed_session_owner_receives_initial_capabilities_after_pair_and_repair() {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        use sha2::{Digest as _, Sha256};

        let dir = TempConfigDir::new();
        let config_path = dir.write_minimal_config();
        let state = test_state(&config_path);
        let (_, nvr_priv_b64, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let (app_kp, _, _) = load_or_generate_ed25519_keypair(None).unwrap();
        let app_pub_bytes = app_kp.verifying_key().to_bytes();
        let app_pub_b64url = URL_SAFE_NO_PAD.encode(app_pub_bytes);
        let expected_key_id = Sha256::digest(app_pub_bytes)[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let nvr_id = "01020304-0506-0708-090a-0b0c0d0e0f10";
        let claim = PairingClaimResponse {
            nvr_id: nvr_id.to_owned(),
            signaling_url: "wss://keeppeek.app/api/v1/signal/nvr".to_owned(),
            signal_token: "sig-token-e2e".to_owned(),
            events_token: "evt-token-e2e".to_owned(),
            rotate_after: None,
            expires_at: None,
            app_pubkey_ed25519: Some(app_pub_b64url),
        };

        commit_pairing_claim(&state, &config_path, &claim, nvr_priv_b64.as_str()).unwrap();
        commit_pairing_claim(&state, &config_path, &claim, nvr_priv_b64.as_str()).unwrap();
        let now_ms = i64::try_from(super::super::unix_time_ms()).unwrap_or(i64::MAX);
        let (credential, pubkey) = state
            .access_manager()
            .paired_mobile_credential(&expected_key_id, nvr_id, now_ms)
            .expect("paired mobile credential must exist");
        assert_eq!(credential.revision, 2);
        assert_eq!(pubkey.as_slice(), app_pub_bytes.as_slice());

        let session_id = crate::webrtc::SessionId::from_u64(42);
        state.register_relayed_session_owner(session_id, credential);
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let handler = super::super::ServerControlHandler::new(state, router_tx);
        assert!(
            crate::webrtc::ControlRequestHandler::initial_capabilities(&handler, session_id)
                .is_some()
        );
    }
}
