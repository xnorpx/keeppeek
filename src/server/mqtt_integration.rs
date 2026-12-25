use super::{ControlCommandError, ServerState};
use crate::{
    api::proto::{self, mqtt_integration_command, mqtt_integration_result, ok as control_ok},
    config::{self, MqttPasswordUpdate},
    event_forwarder::{BrokerFailureKind, MqttStatus, config::MqttForwarderConfig},
};
use prost_types::Timestamp;
use std::{path::PathBuf, time::SystemTime};

pub(super) fn dispatch(
    state: &ServerState,
    command: proto::MqttIntegrationCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    let result = match command.action {
        Some(mqtt_integration_command::Action::Get(_)) => get(state)?,
        Some(mqtt_integration_command::Action::Update(request)) => update(state, request)?,
        Some(mqtt_integration_command::Action::Test(request)) => test(state, request)?,
        None => {
            return Err(invalid("MQTT integration command has no action"));
        }
    };
    Ok(control_ok::Result::MqttIntegrationResult(result))
}

fn get(state: &ServerState) -> Result<proto::MqttIntegrationResult, ControlCommandError> {
    let handle = state.event_forwarder.as_ref().ok_or_else(unavailable)?;
    Ok(settings_result(
        handle.revision(),
        handle.config(),
        handle.status(),
    ))
}

fn update(
    state: &ServerState,
    request: proto::UpdateMqttSettings,
) -> Result<proto::MqttIntegrationResult, ControlCommandError> {
    let submitted = request
        .settings
        .ok_or_else(|| invalid("MQTT settings input is required"))?;
    let handle = state.event_forwarder.as_ref().ok_or_else(unavailable)?;
    let Some(config_path) = &state.camera_config_path else {
        return Err(unavailable());
    };
    let _update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if request
        .expected_revision
        .is_some_and(|expected| expected != handle.revision())
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "MQTT configuration changed after this editor was opened; reload before applying the draft",
        ));
    }
    let mut current_config = handle.config();
    if let Ok(disk_config) = config::load_config(config_path) {
        current_config.home_assistant = disk_config.event_forwarder.mqtt.home_assistant;
    }
    let (next, password_update) = requested_config(submitted, &current_config)?;
    let saved = config::update_mqtt_forwarder(config_path, next, password_update)
        .map_err(|error| invalid(&error.to_string()))?;
    handle
        .update_config(saved.event_forwarder.mqtt.clone())
        .map_err(|error| internal(&error.to_string()))?;
    state.bump_capabilities_revision();
    Ok(settings_result(
        handle.revision(),
        saved.event_forwarder.mqtt,
        handle.status(),
    ))
}

fn test(
    state: &ServerState,
    request: proto::TestMqttSettings,
) -> Result<proto::MqttIntegrationResult, ControlCommandError> {
    let submitted = request
        .settings
        .ok_or_else(|| invalid("MQTT settings input is required"))?;
    let handle = state.event_forwarder.as_ref().ok_or_else(unavailable)?;
    let (candidate, _) = requested_config(submitted, &handle.config())?;
    let test_result = match handle.test_config(&candidate) {
        Ok(()) => proto::MqttTestResult {
            ok: true,
            kind: None,
            detail: "Connected and published a test status to the MQTT 5 broker.".to_owned(),
        },
        Err(error) => proto::MqttTestResult {
            ok: false,
            kind: Some(failure_kind_str(error.kind).to_owned()),
            detail: error.detail,
        },
    };
    Ok(proto::MqttIntegrationResult {
        result: Some(mqtt_integration_result::Result::TestResult(test_result)),
    })
}

const fn failure_kind_str(kind: BrokerFailureKind) -> &'static str {
    match kind {
        BrokerFailureKind::Authentication => "authentication",
        BrokerFailureKind::Tls => "tls",
        BrokerFailureKind::Network => "network",
        BrokerFailureKind::Protocol => "protocol",
        BrokerFailureKind::Timeout => "timeout",
    }
}

const fn status_state_str(state: crate::event_forwarder::MqttConnectionState) -> &'static str {
    match state {
        crate::event_forwarder::MqttConnectionState::Disabled => "disabled",
        crate::event_forwarder::MqttConnectionState::Connecting => "connecting",
        crate::event_forwarder::MqttConnectionState::Connected => "connected",
        crate::event_forwarder::MqttConnectionState::Degraded => "degraded",
        crate::event_forwarder::MqttConnectionState::OutboxFull => "outbox_full",
    }
}

fn requested_config(
    request: proto::MqttSettingsInput,
    current: &MqttForwarderConfig,
) -> Result<(MqttForwarderConfig, MqttPasswordUpdate), ControlCommandError> {
    if request.clear_password && request.password.is_some() {
        return Err(invalid(
            "MQTT password cannot be replaced and cleared in the same request",
        ));
    }
    let username = request
        .username
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut password_update = match request.password {
        Some(password) => MqttPasswordUpdate::Set(password),
        None if request.clear_password => MqttPasswordUpdate::Clear,
        None => MqttPasswordUpdate::Preserve,
    };
    let password = if username.is_none() {
        password_update = MqttPasswordUpdate::Clear;
        None
    } else {
        match &password_update {
            MqttPasswordUpdate::Set(password) => Some(password.clone()),
            MqttPasswordUpdate::Clear => None,
            MqttPasswordUpdate::Preserve => current.password.clone(),
        }
    };
    let config = MqttForwarderConfig {
        revision: current.revision,
        enabled: request.enabled,
        broker_url: request.broker_url.trim().to_owned(),
        client_id: request.client_id.trim().to_owned(),
        instance_id: request.instance_id.trim().to_owned(),
        forwarder_id: request.forwarder_id.trim().to_owned(),
        topic_prefix: request.topic_prefix.trim().to_owned(),
        username,
        password,
        tls_ca_path: request
            .tls_ca_path
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from),
        qos: u8::try_from(request.qos).map_err(|_| invalid("MQTT QoS is too large"))?,
        retain_events: request.retain_events,
        retain_health: request.retain_health,
        outbox_max_mb: request.outbox_max_mb,
        retry_min_ms: request.retry_min_ms,
        retry_max_ms: request.retry_max_ms,
        home_assistant: current.home_assistant.clone(),
    };
    config
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;
    Ok((config, password_update))
}

fn settings_result(
    revision: u64,
    config: MqttForwarderConfig,
    status: MqttStatus,
) -> proto::MqttIntegrationResult {
    proto::MqttIntegrationResult {
        result: Some(mqtt_integration_result::Result::Settings(
            proto::MqttSettingsSnapshot {
                revision,
                configuration: Some(proto::MqttConfigurationView {
                    enabled: config.enabled,
                    broker_url: config.broker_url,
                    client_id: config.client_id,
                    instance_id: config.instance_id,
                    forwarder_id: config.forwarder_id,
                    topic_prefix: config.topic_prefix,
                    username: config.username,
                    password_configured: config.password.is_some(),
                    tls_ca_path: config
                        .tls_ca_path
                        .map(|path| path.to_string_lossy().into_owned()),
                    qos: u32::from(config.qos),
                    retain_events: config.retain_events,
                    retain_health: config.retain_health,
                    outbox_max_mb: config.outbox_max_mb,
                    retry_min_ms: config.retry_min_ms,
                    retry_max_ms: config.retry_max_ms,
                }),
                status: Some(proto::MqttRuntimeStatus {
                    state: status_state_str(status.state).to_owned(),
                    enabled: status.enabled,
                    detail: status.detail,
                    connected_at_ms: status.connected_at_ms,
                    last_received_at_ms: status.last_received_at_ms,
                    last_delivered_at_ms: status.last_delivered_at_ms,
                    pending_items: status.pending_items,
                    pending_bytes: status.pending_bytes,
                    oldest_unacknowledged_timestamp_ms: status.oldest_unacknowledged_timestamp_ms,
                    retry_count: status.retry_count,
                    duplicate_count: status.duplicate_count,
                    outbox_limit_bytes: status.outbox_limit_bytes,
                }),
                updated_at: Some(now_timestamp()),
            },
        )),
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

fn unavailable() -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        "MQTT 5 event forwarder is unavailable",
    )
}

fn internal(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::Internal, 500, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{event_forwarder::Runtime, shutdown::Shutdown};

    #[test]
    fn state_response_contains_no_password() {
        let config = MqttForwarderConfig {
            username: Some("operator".to_owned()),
            password: Some("super-secret".to_owned()),
            ..MqttForwarderConfig::default()
        };
        let status = MqttStatus {
            enabled: false,
            state: crate::event_forwarder::MqttConnectionState::Disabled,
            detail: "MQTT 5 event forwarding is disabled.".to_owned(),
            connected_at_ms: None,
            last_received_at_ms: None,
            last_delivered_at_ms: None,
            pending_items: 0,
            pending_bytes: 0,
            oldest_unacknowledged_timestamp_ms: None,
            retry_count: 0,
            duplicate_count: 0,
            outbox_limit_bytes: 64 * 1_024 * 1_024,
        };
        let result = settings_result(1, config, status);
        let debug_text = format!("{result:?}");
        assert!(debug_text.contains("password_configured: true"));
        assert!(!debug_text.contains("super-secret"));
    }

    #[test]
    fn mqtt_update_persists_revision_and_hot_disables_runtime() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-mqtt-state-store-{}",
            uuid::Uuid::new_v4()
        ));
        let config_path = directory.join("config.toml");
        config::write_private_file(&config_path, b"host = \"127.0.0.1\"\n").unwrap();
        let shutdown = Shutdown::new();
        let runtime = Runtime::open(MqttForwarderConfig::default(), shutdown.clone()).unwrap();
        let handle = runtime.handle();
        let state = ServerState::empty()
            .with_camera_config_path(config_path.clone())
            .with_event_forwarder(handle.clone());
        let request = proto::UpdateMqttSettings {
            expected_revision: Some(1),
            settings: Some(proto::MqttSettingsInput {
                enabled: false,
                broker_url: "mqtt://127.0.0.1:1883".to_owned(),
                client_id: "keeppeek".to_owned(),
                instance_id: "home-nvr".to_owned(),
                forwarder_id: "mqtt".to_owned(),
                topic_prefix: "keeppeek".to_owned(),
                username: Some("operator".to_owned()),
                password: Some("state-store-secret".to_owned()),
                clear_password: false,
                tls_ca_path: None,
                qos: 1,
                retain_events: false,
                retain_health: true,
                outbox_max_mb: 64,
                retry_min_ms: 250,
                retry_max_ms: 30_000,
            }),
        };

        let result = update(&state, request.clone()).unwrap();
        let Some(mqtt_integration_result::Result::Settings(snapshot)) = &result.result else {
            panic!("MQTT update must return MqttSettingsSnapshot");
        };
        assert_eq!(snapshot.revision, 2);
        assert_eq!(handle.revision(), 2);
        assert_eq!(
            handle.status().state,
            crate::event_forwarder::MqttConnectionState::Disabled
        );
        assert_eq!(
            config::load_config(&config_path)
                .unwrap()
                .event_forwarder
                .mqtt
                .revision,
            2
        );
        assert!(!format!("{snapshot:?}").contains("state-store-secret"));

        let error = update(&state, request).unwrap_err();
        assert_eq!(error.code, proto::ErrorCode::Rejected);
        assert_eq!(error._http_status, 409);

        shutdown.cancel();
        runtime.join();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn concurrent_updates_with_same_expected_revision_reject_second_writer() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-mqtt-concurrent-rev-{}",
            uuid::Uuid::new_v4()
        ));
        let config_path = directory.join("config.toml");
        config::write_private_file(&config_path, b"host = \"127.0.0.1\"\n").unwrap();
        let shutdown = Shutdown::new();
        let runtime = Runtime::open(MqttForwarderConfig::default(), shutdown.clone()).unwrap();
        let state = std::sync::Arc::new(
            ServerState::empty()
                .with_camera_config_path(config_path)
                .with_event_forwarder(runtime.handle()),
        );
        let request = proto::UpdateMqttSettings {
            expected_revision: Some(1),
            settings: Some(proto::MqttSettingsInput {
                enabled: false,
                broker_url: "mqtt://127.0.0.1:1883".to_owned(),
                client_id: "keeppeek".to_owned(),
                instance_id: "home-nvr".to_owned(),
                forwarder_id: "mqtt".to_owned(),
                topic_prefix: "keeppeek".to_owned(),
                username: Some("operator".to_owned()),
                password: None,
                clear_password: false,
                tls_ca_path: None,
                qos: 1,
                retain_events: false,
                retain_health: true,
                outbox_max_mb: 64,
                retry_min_ms: 250,
                retry_max_ms: 30_000,
            }),
        };
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let state = std::sync::Arc::clone(&state);
            let request = request.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                update(&state, request)
            }));
        }
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let ok_count = results.iter().filter(|result| result.is_ok()).count();
        let conflict_count = results
            .iter()
            .filter(|result| {
                matches!(
                    result,
                    Err(error) if error.code == proto::ErrorCode::Rejected && error._http_status == 409
                )
            })
            .count();
        assert_eq!(ok_count, 1);
        assert_eq!(conflict_count, 1);

        shutdown.cancel();
        runtime.join();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn mqtt_update_preserves_home_assistant_discovery_settings() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-mqtt-preserve-ha-{}",
            uuid::Uuid::new_v4()
        ));
        let config_path = directory.join("config.toml");
        config::write_private_file(
            &config_path,
            br#"host = "127.0.0.1"

[event_forwarder.mqtt.home_assistant]
enabled = true
discovery_prefix = "custom_ha"
event_expiry_secs = 45
"#,
        )
        .unwrap();
        let loaded = config::load_config(&config_path).unwrap();
        let shutdown = Shutdown::new();
        let runtime = Runtime::open(loaded.event_forwarder.mqtt, shutdown.clone()).unwrap();
        let handle = runtime.handle();
        let state = ServerState::empty()
            .with_camera_config_path(config_path.clone())
            .with_event_forwarder(handle.clone());
        let request = proto::UpdateMqttSettings {
            expected_revision: Some(1),
            settings: Some(proto::MqttSettingsInput {
                enabled: false,
                broker_url: "mqtt://127.0.0.1:1883".to_owned(),
                client_id: "keeppeek-updated".to_owned(),
                instance_id: "home-nvr".to_owned(),
                forwarder_id: "mqtt".to_owned(),
                topic_prefix: "keeppeek".to_owned(),
                username: None,
                password: None,
                clear_password: false,
                tls_ca_path: None,
                qos: 1,
                retain_events: false,
                retain_health: true,
                outbox_max_mb: 64,
                retry_min_ms: 250,
                retry_max_ms: 30_000,
            }),
        };

        update(&state, request).unwrap();
        let persisted = config::load_config(&config_path).unwrap();
        assert!(persisted.event_forwarder.mqtt.home_assistant.enabled);
        assert_eq!(
            persisted
                .event_forwarder
                .mqtt
                .home_assistant
                .discovery_prefix,
            "custom_ha"
        );
        assert_eq!(
            persisted
                .event_forwarder
                .mqtt
                .home_assistant
                .event_expiry_secs,
            45
        );
        assert_eq!(
            handle.config().home_assistant,
            persisted.event_forwarder.mqtt.home_assistant
        );

        shutdown.cancel();
        runtime.join();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
