use super::{ControlCommandError, ServerState};
use crate::{
    api::proto::{self, ok as control_ok, state_store_command, state_store_result},
    config::{self, UpdateHomeKitError},
    homekit::{
        HomeKitStatus,
        config::{CameraHomeKitConfig, HomeKitConfig, HomeKitProfile, HomeKitStreamPreference},
    },
};
use prost::Message as _;
use prost_types::{ListValue, Struct, Timestamp, Value, value::Kind};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::SystemTime};

pub(super) const CAPABILITY_ID: &str = "keeppeek.homekit.v1";
pub(super) const NAMESPACE: &str = "keeppeek.integrations.homekit";
const CONFIGURATION_KEY: &str = "configuration";
const REVEAL_SETUP_KEY: &str = "reveal-setup";
const RESET_PAIRINGS_KEY: &str = "reset-pairings";
const CONFIGURATION_SCHEMA: &str = "keeppeek.homekit-configuration.v1";
const REVEAL_SETUP_SCHEMA: &str = "keeppeek.homekit-reveal-setup.v1";
const RESET_PAIRINGS_SCHEMA: &str = "keeppeek.homekit-reset-pairings.v1";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CameraHomeKitRequest {
    enabled: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    port: Option<f64>,
    #[serde(default)]
    stream_preference: HomeKitStreamPreference,
    #[serde(default = "default_true")]
    audio_enabled: bool,
    #[serde(default = "default_true")]
    motion_enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HomeKitSettingsRequest {
    enabled: bool,
    bind: String,
    port_start: f64,
    port_end: f64,
    #[serde(default)]
    profile: HomeKitProfile,
    #[serde(default)]
    cameras: BTreeMap<String, CameraHomeKitRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileIdentityRequest {
    profile_identity: String,
}

#[derive(Debug, Serialize)]
struct SanitizedCameraHomeKitConfiguration {
    enabled: bool,
    name: Option<String>,
    port: Option<u16>,
    stream_preference: HomeKitStreamPreference,
    audio_enabled: bool,
    motion_enabled: bool,
}

#[derive(Debug, Serialize)]
struct SanitizedHomeKitConfiguration {
    enabled: bool,
    bind: String,
    port_start: u16,
    port_end: u16,
    profile: HomeKitProfile,
    cameras: BTreeMap<String, SanitizedCameraHomeKitConfiguration>,
}

#[derive(Debug, Serialize)]
struct HomeKitSettingsResponse {
    configuration: SanitizedHomeKitConfiguration,
    status: HomeKitStatus,
}

const fn default_true() -> bool {
    true
}

pub(super) fn handles(command: &proto::StateStoreCommand) -> bool {
    match &command.action {
        Some(state_store_command::Action::Get(request)) => request.namespace == NAMESPACE,
        Some(state_store_command::Action::Put(request)) => request.namespace == NAMESPACE,
        Some(state_store_command::Action::Delete(request)) => request.namespace == NAMESPACE,
        Some(state_store_command::Action::Watch(request)) => request.namespace == NAMESPACE,
        Some(state_store_command::Action::Unwatch(_))
        | Some(state_store_command::Action::WatchAck(_))
        | None => false,
    }
}

pub(super) fn dispatch(
    state: &ServerState,
    command: proto::StateStoreCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    let result = match command.action {
        Some(state_store_command::Action::Get(request)) => get(state, request)?,
        Some(state_store_command::Action::Put(request)) => put(state, request)?,
        Some(
            state_store_command::Action::Delete(_)
            | state_store_command::Action::Watch(_)
            | state_store_command::Action::Unwatch(_)
            | state_store_command::Action::WatchAck(_),
        ) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::UnsupportedRequest,
                501,
                "this StateStore operation is not implemented by the server",
            ));
        }
        None => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "state store command has no action",
            ));
        }
    };
    Ok(control_ok::Result::StateStoreResult(result))
}

fn get(
    state: &ServerState,
    request: proto::GetState,
) -> Result<proto::StateStoreResult, ControlCommandError> {
    if request.namespace != NAMESPACE || request.key != CONFIGURATION_KEY {
        return Err(invalid("HomeKit state key or namespace is invalid"));
    }
    let handle = state.homekit.as_ref().ok_or_else(unavailable)?;
    state_entry(
        CONFIGURATION_KEY,
        CONFIGURATION_SCHEMA,
        handle.revision(),
        &settings_response(handle.config(), handle.status()),
    )
}

fn put(
    state: &ServerState,
    request: proto::PutState,
) -> Result<proto::StateStoreResult, ControlCommandError> {
    if request.namespace != NAMESPACE {
        return Err(invalid("HomeKit integration namespace is invalid"));
    }
    if request.ttl.is_some() {
        return Err(invalid("HomeKit integration state does not expire"));
    }
    let value = request
        .value
        .ok_or_else(|| invalid("HomeKit state value is required"))?;
    let json_value = struct_to_json(value);
    let handle = state.homekit.as_ref().ok_or_else(unavailable)?;

    match (request.key.as_str(), request.schema.as_str()) {
        (CONFIGURATION_KEY, CONFIGURATION_SCHEMA) => {
            put_configuration(state, handle, json_value, request.expected_revision)
        }
        (REVEAL_SETUP_KEY, REVEAL_SETUP_SCHEMA) => {
            let submitted: ProfileIdentityRequest = serde_json::from_value(json_value)
                .map_err(|_| invalid("HomeKit reveal-setup request is invalid"))?;
            let revealed = handle
                .reveal_setup_payload(submitted.profile_identity.trim())
                .map_err(|error| invalid(&error.to_string()))?;
            state_entry(
                REVEAL_SETUP_KEY,
                REVEAL_SETUP_SCHEMA,
                handle.revision(),
                &revealed,
            )
        }
        (RESET_PAIRINGS_KEY, RESET_PAIRINGS_SCHEMA) => {
            let submitted: ProfileIdentityRequest = serde_json::from_value(json_value)
                .map_err(|_| invalid("HomeKit reset-pairings request is invalid"))?;
            handle
                .reset_pairings(submitted.profile_identity.trim())
                .map_err(|error| invalid(&error.to_string()))?;
            state_entry(
                CONFIGURATION_KEY,
                CONFIGURATION_SCHEMA,
                handle.revision(),
                &settings_response(handle.config(), handle.status()),
            )
        }
        _ => Err(invalid("HomeKit state key or schema is invalid")),
    }
}

fn put_configuration(
    state: &ServerState,
    handle: &crate::homekit::HomeKitHandle,
    json_value: serde_json::Value,
    expected_revision: Option<u64>,
) -> Result<proto::StateStoreResult, ControlCommandError> {
    let submitted: HomeKitSettingsRequest = serde_json::from_value(json_value)
        .map_err(|_| invalid("HomeKit configuration value is invalid"))?;
    let Some(config_path) = &state.camera_config_path else {
        return Err(unavailable());
    };
    let _update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if expected_revision.is_some_and(|expected| expected != handle.revision()) {
        return Err(conflict(handle.revision()));
    }
    let next = requested_config(submitted, handle.revision())?;
    let saved =
        config::update_homekit(config_path, next, expected_revision).map_err(
            |error| match error {
                UpdateHomeKitError::RevisionConflict { current, .. } => conflict(current),
                UpdateHomeKitError::Other(other) => invalid(&other.to_string()),
            },
        )?;
    handle
        .apply_config(saved.homekit.clone(), None)
        .map_err(|error| internal(&error.to_string()))?;
    state_entry(
        CONFIGURATION_KEY,
        CONFIGURATION_SCHEMA,
        handle.revision(),
        &settings_response(saved.homekit, handle.status()),
    )
}

fn requested_config(
    request: HomeKitSettingsRequest,
    current_revision: u64,
) -> Result<HomeKitConfig, ControlCommandError> {
    let port_start = whole_u16(request.port_start, "HomeKit port_start")?;
    let port_end = whole_u16(request.port_end, "HomeKit port_end")?;
    let mut cameras = BTreeMap::new();
    for (profile_identity, cam) in request.cameras {
        let port = cam
            .port
            .map(|value| whole_u16(value, "HomeKit camera port"))
            .transpose()?;
        let name = cam
            .name
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        cameras.insert(
            profile_identity,
            CameraHomeKitConfig {
                enabled: cam.enabled,
                name,
                port,
                stream_preference: cam.stream_preference,
                audio_enabled: cam.audio_enabled,
                motion_enabled: cam.motion_enabled,
            },
        );
    }
    let config = HomeKitConfig {
        enabled: request.enabled,
        bind: request.bind.trim().to_owned(),
        port_start,
        port_end,
        profile: request.profile,
        revision: current_revision,
        cameras,
    };
    config
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;
    Ok(config)
}

fn whole_u16(value: f64, label: &str) -> Result<u16, ControlCommandError> {
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 || value > f64::from(u16::MAX) {
        return Err(invalid(&format!(
            "{label} must be an integer between 0 and {}",
            u16::MAX
        )));
    }
    Ok(value as u16)
}

fn settings_response(config: HomeKitConfig, status: HomeKitStatus) -> HomeKitSettingsResponse {
    let cameras = config
        .cameras
        .into_iter()
        .map(|(key, cam)| {
            (
                key,
                SanitizedCameraHomeKitConfiguration {
                    enabled: cam.enabled,
                    name: cam.name,
                    port: cam.port,
                    stream_preference: cam.stream_preference,
                    audio_enabled: cam.audio_enabled,
                    motion_enabled: cam.motion_enabled,
                },
            )
        })
        .collect();
    HomeKitSettingsResponse {
        configuration: SanitizedHomeKitConfiguration {
            enabled: config.enabled,
            bind: config.bind,
            port_start: config.port_start,
            port_end: config.port_end,
            profile: config.profile,
            cameras,
        },
        status,
    }
}

fn state_entry(
    key: &str,
    schema: &str,
    revision: u64,
    value: &impl Serialize,
) -> Result<proto::StateStoreResult, ControlCommandError> {
    let value =
        serde_json::to_value(value).map_err(|_| internal("HomeKit state could not be encoded"))?;
    let value =
        json_to_struct(value).map_err(|_| internal("HomeKit state could not be encoded"))?;
    Ok(proto::StateStoreResult {
        result: Some(state_store_result::Result::Entry(proto::StateEntry {
            namespace: NAMESPACE.to_owned(),
            key: key.to_owned(),
            schema: schema.to_owned(),
            value: Some(value),
            revision,
            updated_at: Some(now_timestamp()),
            expires_at: None,
            owner_id: "server".to_owned(),
        })),
    })
}

fn json_to_struct(value: serde_json::Value) -> anyhow::Result<Struct> {
    let serde_json::Value::Object(fields) = value else {
        anyhow::bail!("state value is not an object");
    };
    Ok(Struct {
        fields: fields
            .into_iter()
            .map(|(key, value)| (key, json_to_value(value)))
            .collect(),
    })
}

fn json_to_value(value: serde_json::Value) -> Value {
    let kind = match value {
        serde_json::Value::Null => Kind::NullValue(0),
        serde_json::Value::Bool(value) => Kind::BoolValue(value),
        serde_json::Value::Number(value) => Kind::NumberValue(value.as_f64().unwrap_or_default()),
        serde_json::Value::String(value) => Kind::StringValue(value),
        serde_json::Value::Array(values) => Kind::ListValue(ListValue {
            values: values.into_iter().map(json_to_value).collect(),
        }),
        serde_json::Value::Object(fields) => Kind::StructValue(Struct {
            fields: fields
                .into_iter()
                .map(|(key, value)| (key, json_to_value(value)))
                .collect(),
        }),
    };
    Value { kind: Some(kind) }
}

fn struct_to_json(value: Struct) -> serde_json::Value {
    serde_json::Value::Object(
        value
            .fields
            .into_iter()
            .map(|(key, value)| (key, value_to_json(value)))
            .collect(),
    )
}

fn value_to_json(value: Value) -> serde_json::Value {
    match value.kind {
        Some(Kind::NullValue(_)) | None => serde_json::Value::Null,
        Some(Kind::NumberValue(value)) => serde_json::Number::from_f64(value)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        Some(Kind::StringValue(value)) => serde_json::Value::String(value),
        Some(Kind::BoolValue(value)) => serde_json::Value::Bool(value),
        Some(Kind::StructValue(value)) => struct_to_json(value),
        Some(Kind::ListValue(value)) => {
            serde_json::Value::Array(value.values.into_iter().map(value_to_json).collect())
        }
    }
}

fn now_timestamp() -> Timestamp {
    let elapsed = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp {
        seconds: i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX),
        nanos: i32::try_from(elapsed.subsec_nanos()).unwrap_or_default(),
    }
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

fn conflict(current: u64) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Rejected,
        409,
        "HomeKit configuration changed after this editor was opened; reload before applying the draft",
    )
    .with_detail(prost_types::Any {
        type_url: "type.googleapis.com/keeppeek.webrtc.v1.StateStoreError".to_owned(),
        value: proto::StateStoreError {
            namespace: NAMESPACE.to_owned(),
            key: CONFIGURATION_KEY.to_owned(),
            code: proto::StateStoreErrorCode::Conflict as i32,
            current_revision: Some(current),
        }
        .encode_to_vec(),
    })
}

fn unavailable() -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        "HomeKit integration runtime is unavailable",
    )
}

fn internal(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::Internal, 500, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::AccessRole,
        homekit::{HomeKitCameraTarget, HomeKitService, connection::SnapshotError},
        privacy::PrivacyRegistry,
        server::{required_access_role, server_capabilities},
        shutdown::Shutdown,
        webrtc::WebRtc,
    };
    use std::sync::Arc;

    fn allocate_free_homekit_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(port >= 1024, "ephemeral port {port} below MIN_HOMEKIT_PORT");
        port
    }

    fn test_target(profile_identity: &str) -> HomeKitCameraTarget {
        HomeKitCameraTarget {
            profile_identity: profile_identity.to_owned(),
            camera_id: "192.0.2.90".to_owned(),
            camera_ip: "192.0.2.90".parse().unwrap(),
            camera_name: "Front Porch".to_owned(),
            manufacturer: "KeepPeek".to_owned(),
            model: "TestCam".to_owned(),
            serial_number: "SN-90".to_owned(),
            firmware_revision: "1.0.0".to_owned(),
        }
    }

    #[test]
    fn homekit_state_store_roundtrip_redacts_secrets_enforces_revision_and_admin_role() {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-homekit-integration-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let db_path = dir.join("homekit.db");
        config::write_private_file(&config_path, b"host = \"127.0.0.1\"\n").unwrap();

        let profile_id = "00000000-0000-4000-8000-000000000091";
        let shutdown = Shutdown::new();
        let service = HomeKitService::start_with_offline_mdns(
            &db_path,
            HomeKitConfig::default(),
            vec![test_target(profile_id)],
            WebRtc::default(),
            Arc::new(PrivacyRegistry::default()),
            Arc::new(|_, _, _| Err(SnapshotError::Unavailable)),
            shutdown.clone(),
        )
        .unwrap();
        let handle = service.handle();
        let state = ServerState::empty()
            .with_camera_config_path(config_path)
            .with_homekit(handle.clone());

        assert!(
            server_capabilities(&state, &[])
                .capability_ids
                .iter()
                .any(|cap| cap == CAPABILITY_ID)
        );

        let get_cmd = proto::StateStoreCommand {
            action: Some(state_store_command::Action::Get(proto::GetState {
                namespace: NAMESPACE.to_owned(),
                key: CONFIGURATION_KEY.to_owned(),
            })),
        };
        assert_eq!(
            required_access_role(Some(&proto::request::Command::StateStoreCommand(get_cmd))),
            AccessRole::Administrator
        );

        let initial = get(
            &state,
            proto::GetState {
                namespace: NAMESPACE.to_owned(),
                key: CONFIGURATION_KEY.to_owned(),
            },
        )
        .unwrap();
        let Some(state_store_result::Result::Entry(initial_entry)) = initial.result else {
            panic!("expected HomeKit StateEntry");
        };
        assert_eq!(initial_entry.revision, 0);
        assert_eq!(initial_entry.schema, CONFIGURATION_SCHEMA);
        let initial_json = struct_to_json(initial_entry.value.unwrap()).to_string();
        assert!(!initial_json.contains("setup_code"));
        assert!(!initial_json.contains("setup_uri"));
        assert!(!initial_json.contains("qr_svg"));

        let homekit_port = allocate_free_homekit_port();
        let enable_req = proto::PutState {
            namespace: NAMESPACE.to_owned(),
            key: CONFIGURATION_KEY.to_owned(),
            schema: CONFIGURATION_SCHEMA.to_owned(),
            value: Some(
                json_to_struct(serde_json::json!({
                    "enabled": true,
                    "bind": "127.0.0.1",
                    "port_start": homekit_port,
                    "port_end": homekit_port,
                    "profile": "legacy",
                    "cameras": {
                        profile_id: {
                            "enabled": true,
                            "name": "Porch Cam",
                            "port": null,
                            "stream_preference": "auto",
                            "audio_enabled": true,
                            "motion_enabled": true
                        }
                    }
                }))
                .unwrap(),
            ),
            expected_revision: Some(0),
            ttl: None,
        };
        let saved = put(&state, enable_req.clone()).unwrap();
        let Some(state_store_result::Result::Entry(saved_entry)) = saved.result else {
            panic!("expected saved HomeKit StateEntry");
        };
        assert_eq!(saved_entry.revision, 1);
        let saved_json = struct_to_json(saved_entry.value.unwrap()).to_string();
        assert!(!saved_json.contains("setup_code"));
        assert!(!saved_json.contains("X-HM://"));

        // Stale expected_revision must return 409 Conflict with StateStoreError detail.
        let conflict_err = put(&state, enable_req).unwrap_err();
        assert_eq!(conflict_err.code, proto::ErrorCode::Rejected);
        assert_eq!(conflict_err._http_status, 409);
        assert_eq!(conflict_err.details.len(), 1);
        assert_eq!(
            conflict_err.details[0].type_url,
            "type.googleapis.com/keeppeek.webrtc.v1.StateStoreError"
        );
        let detail = proto::StateStoreError::decode(conflict_err.details[0].value.as_slice())
            .expect("conflict detail must decode as StateStoreError");
        assert_eq!(detail.namespace, NAMESPACE);
        assert_eq!(detail.key, CONFIGURATION_KEY);
        assert_eq!(detail.code, proto::StateStoreErrorCode::Conflict as i32);
        assert_eq!(detail.current_revision, Some(1));

        // Explicit reveal-setup returns setup code, URI, and QR SVG.
        let revealed = put(
            &state,
            proto::PutState {
                namespace: NAMESPACE.to_owned(),
                key: REVEAL_SETUP_KEY.to_owned(),
                schema: REVEAL_SETUP_SCHEMA.to_owned(),
                value: Some(
                    json_to_struct(serde_json::json!({ "profile_identity": profile_id })).unwrap(),
                ),
                expected_revision: None,
                ttl: None,
            },
        )
        .unwrap();
        let Some(state_store_result::Result::Entry(reveal_entry)) = revealed.result else {
            panic!("expected reveal StateEntry");
        };
        assert_eq!(reveal_entry.key, REVEAL_SETUP_KEY);
        assert_eq!(reveal_entry.schema, REVEAL_SETUP_SCHEMA);
        let reveal_val = struct_to_json(reveal_entry.value.unwrap());
        let old_code = reveal_val["setup_code"].as_str().unwrap().to_owned();
        assert!(
            reveal_val["setup_uri"]
                .as_str()
                .unwrap()
                .starts_with("X-HM://")
        );
        assert!(reveal_val["qr_svg"].as_str().unwrap().starts_with("<svg "));

        // Explicit reset-pairings rotates setup code and returns updated state.
        let reset = put(
            &state,
            proto::PutState {
                namespace: NAMESPACE.to_owned(),
                key: RESET_PAIRINGS_KEY.to_owned(),
                schema: RESET_PAIRINGS_SCHEMA.to_owned(),
                value: Some(
                    json_to_struct(serde_json::json!({ "profile_identity": profile_id })).unwrap(),
                ),
                expected_revision: None,
                ttl: None,
            },
        )
        .unwrap();
        assert!(matches!(
            reset.result,
            Some(state_store_result::Result::Entry(_))
        ));
        let after_reset = handle.reveal_setup_payload(profile_id).unwrap();
        assert_ne!(after_reset.setup_code, old_code);

        service.shutdown();
        shutdown.cancel();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
