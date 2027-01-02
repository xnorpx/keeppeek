//! Typed domain MCP configuration tools covering every non-secret section in `config.toml`.
//!
//! Includes `restart_server`, `manage_storage_volumes`, `manage_notification_rule`,
//! `manage_mqtt_forwarder`, `manage_camera_ingest`, `manage_privacy`, `manage_peek_layouts`,
//! `manage_configuration_template`, and `update_system_settings`.

use super::{
    configuration,
    mcp::{McpContext, ToolError},
    mcp_config_policy::{
        commit_config_table_update, is_supervised_restart_available,
        load_config_table_and_revision, structured_field_error, validate_access_anti_lockout,
        validate_secret_reference_exists,
    },
    peek_layouts, sync_catalog_volume_limits, unix_time_ms,
};
use crate::{
    api::proto,
    camera_ingest,
    config::{
        self, OperationalEventOverride, ServiceLogDestination, UpdatesChannel, UpdatesMode,
        WebRtcNatMappingMode,
    },
    event_forwarder::config::HomeAssistantDiscoveryConfig,
    mcp::protocol::ToolCallResult,
    notifications::model::Rule as NotificationRule,
    privacy::PrivacySchedule,
    webrtc::SessionId,
};
use ipnet::IpNet;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartServerArgs {
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    expected_configuration_revision: Option<String>,
}

/// Requests a clean supervised server restart when running under `keeppeek-supervisor`.
pub(super) fn tool_restart_server(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: RestartServerArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid restart_server params: {error}"))
    })?;
    if !args.confirm {
        return Err(structured_field_error(
            "confirm",
            "restart_server requires confirm: true",
        ));
    }
    if !is_supervised_restart_available(ctx.state) {
        ctx.audit("mcp_restart_server", None, "unavailable");
        return Err(ToolError::invalid_params(
            "restart_server requires a supervised KeepPeek process with restart control enabled",
        ));
    }
    if let Some(expected) = args
        .expected_configuration_revision
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && let Some(config_path) = ctx.state.camera_config_path.as_deref()
    {
        let (_, _, current_rev) = load_config_table_and_revision(config_path)?;
        if !super::mcp_config_policy::revision_matches_current(ctx.state, expected, &current_rev) {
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
    }
    let Some(control) = ctx.state.restart_control.clone() else {
        return Err(ToolError::internal("server restart control is unavailable"));
    };
    ctx.audit("mcp_restart_server", None, "success");
    // Delay shutdown briefly so the JSON-RPC HTTP response flushes cleanly to the MCP client.
    let _ = std::thread::Builder::new()
        .name("mcp-supervised-restart".to_owned())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            control.restart.request();
            control.shutdown.cancel();
        });
    Ok(ToolCallResult::json(json!({
        "restarting": true,
        "supervised": true,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageStorageVolumesArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    volumes: Option<Vec<crate::storage::volumes::Volume<String>>>,
    #[serde(default)]
    placement: Option<Vec<crate::storage::volumes::PlacementRule<String>>>,
    #[serde(default)]
    archive: Option<crate::storage::archive::settings::Settings>,
    #[serde(default)]
    clear_archive: bool,
    #[serde(default)]
    clear_named_volumes: bool,
}

/// Manages `[[storage.named_volumes.volumes]]`, placement rules, and `[storage.archive]`.
pub(super) fn tool_manage_storage_volumes(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManageStorageVolumesArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_storage_volumes params: {error}"))
    })?;
    if args.archive.is_some() && args.clear_archive {
        return Err(structured_field_error(
            "archive",
            "cannot specify both archive and clear_archive",
        ));
    }
    if args.clear_named_volumes && (args.volumes.is_some() || args.placement.is_some()) {
        return Err(structured_field_error(
            "clear_named_volumes",
            "cannot combine clear_named_volumes with volumes or placement",
        ));
    }
    let (saved, next_rev) = commit_config_table_update(
        ctx,
        &args.expected_configuration_revision,
        |root, path, _| {
            let storage = ensure_subtable(root, "storage")?;
            if args.clear_named_volumes {
                storage.remove("named_volumes");
            } else if args.volumes.is_some() || args.placement.is_some() {
                let mut current: crate::storage::volumes::VolumeConfiguration<String> = storage
                    .get("named_volumes")
                    .cloned()
                    .map(toml::Value::try_into)
                    .transpose()
                    .map_err(|error| {
                        ToolError::internal(format!("failed to decode named_volumes: {error}"))
                    })?
                    .unwrap_or_default();
                if let Some(volumes) = args.volumes.clone() {
                    current.volumes = volumes;
                }
                if let Some(placement) = args.placement.clone() {
                    current.placement = placement;
                }
                config::validate_volume_configuration(path, &current).map_err(|error| {
                    structured_field_error("storage.named_volumes", &error.to_string())
                })?;
                let encoded = toml::Value::try_from(&current).map_err(|error| {
                    ToolError::internal(format!("failed to serialize named_volumes: {error}"))
                })?;
                storage.insert("named_volumes".to_owned(), encoded);
            }
            if args.clear_archive {
                storage.remove("archive");
            } else if let Some(archive) = args.archive.as_ref() {
                validate_archive_secret_references(path, archive)?;
                config::validate_archive_configuration(path, archive).map_err(|error| {
                    structured_field_error("storage.archive", &error.to_string())
                })?;
                let encoded = toml::Value::try_from(archive).map_err(|error| {
                    ToolError::internal(format!("failed to serialize storage.archive: {error}"))
                })?;
                storage.insert("archive".to_owned(), encoded);
            }
            Ok(())
        },
    )?;
    sync_catalog_volume_limits(ctx.state, saved.storage.named_volumes.as_ref());
    ctx.audit("mcp_manage_storage_volumes", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "named_volumes": saved.storage.named_volumes,
        "archive_configured": saved.storage.archive.is_some(),
        "restart_required": true,
    })))
}

fn validate_archive_secret_references(
    config_path: &Path,
    archive: &crate::storage::archive::settings::Settings,
) -> Result<(), ToolError> {
    let encoded = serde_json::to_value(archive).unwrap_or(Value::Null);
    validate_nested_secret_keys(config_path, &encoded, "storage.archive")
}

fn validate_nested_secret_keys(
    config_path: &Path,
    value: &Value,
    prefix: &str,
) -> Result<(), ToolError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let path = format!("{prefix}.{key}");
                let lower = key.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "password" | "secret" | "secret_access_key" | "access_key_id" | "token"
                ) {
                    if let Some(raw) = child.as_str()
                        && !raw.trim().is_empty()
                    {
                        validate_secret_reference_exists(config_path, raw, &path)?;
                    }
                } else {
                    validate_nested_secret_keys(config_path, child, &path)?;
                }
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                validate_nested_secret_keys(config_path, item, &format!("{prefix}.{idx}"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageNotificationRuleArgs {
    action: String,
    #[serde(default)]
    expected_configuration_revision: Option<String>,
    #[serde(default)]
    rule_id: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    rule: Option<NotificationRule>,
    #[serde(default)]
    enabled: Option<bool>,
}

/// Manages `[[notifications.rules]]` (list, upsert_draft, publish, delete, set_enabled).
pub(super) fn tool_manage_notification_rule(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let args: ManageNotificationRuleArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_notification_rule params: {error}"))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    if args.action == "list" {
        ctx.require_admin()?;
        let (root, _, rev) = load_config_table_and_revision(config_path)?;
        let rules = root
            .get("notifications")
            .and_then(|n| n.get("rules"))
            .cloned()
            .unwrap_or_else(|| toml::Value::Array(Vec::new()));
        let rules_json = serde_json::to_value(rules).unwrap_or_else(|_| json!([]));
        ctx.audit("mcp_manage_notification_rule", Some("list"), "success");
        return Ok(ToolCallResult::json(json!({
            "configuration_revision": rev,
            "rules": rules_json,
        })));
    }
    ctx.require_write()?;
    let expected_rev = args
        .expected_configuration_revision
        .as_deref()
        .ok_or_else(|| {
            structured_field_error(
                "expected_configuration_revision",
                "expected_configuration_revision is required for notification rule mutations",
            )
        })?;
    if let Some(rule) = args.rule.as_ref() {
        validate_notification_rule_secrets(config_path, rule)?;
        validate_resolved_notification_rule(config_path, rule)?;
    }
    let owner_id = ctx.identity.principal.id();
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let mut target_id = args.rule_id.clone().unwrap_or_default();

    let (_, next_rev) = commit_config_table_update(ctx, expected_rev, |root, _, _| {
        let notifications = ensure_subtable(root, "notifications")?;
        let rules_arr = notifications
            .entry("rules".to_owned())
            .or_insert_with(|| toml::Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| ToolError::internal("notifications.rules is not an array"))?;
        match args.action.as_str() {
            "upsert_draft" => {
                let rule = args.rule.clone().ok_or_else(|| {
                    structured_field_error("rule", "upsert_draft requires rule object")
                })?;
                if target_id.trim().is_empty() {
                    target_id = uuid::Uuid::new_v4().to_string();
                }
                let encoded_rule = toml::Value::try_from(&rule).map_err(|error| {
                    structured_field_error("rule", &format!("invalid notification rule: {error}"))
                })?;
                if let Some(existing) = find_rule_mut(rules_arr, &target_id) {
                    if let Some(expected_rule_rev) = args.expected_revision {
                        let actual = existing
                            .get("draft_revision")
                            .and_then(toml::Value::as_integer)
                            .and_then(|v| u64::try_from(v).ok())
                            .unwrap_or(0);
                        if actual != expected_rule_rev {
                            return Err(structured_field_error(
                                "expected_revision",
                                &format!(
                                    "notification rule draft_revision conflict: expected {expected_rule_rev}, current is {actual}"
                                ),
                            ));
                        }
                    }
                    let next_draft_rev = existing
                        .get("draft_revision")
                        .and_then(toml::Value::as_integer)
                        .unwrap_or(0)
                        + 1;
                    existing.insert("draft".to_owned(), encoded_rule);
                    existing.insert(
                        "draft_revision".to_owned(),
                        toml::Value::Integer(next_draft_rev),
                    );
                    existing.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
                } else {
                    let mut entry = toml::Table::new();
                    entry.insert("id".to_owned(), toml::Value::String(target_id.clone()));
                    entry.insert("owner_id".to_owned(), toml::Value::String(owner_id.clone()));
                    entry.insert("active_revision".to_owned(), toml::Value::Integer(0));
                    entry.insert("draft".to_owned(), encoded_rule);
                    entry.insert("draft_revision".to_owned(), toml::Value::Integer(1));
                    entry.insert("created_at_ms".to_owned(), toml::Value::Integer(now_ms));
                    entry.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
                    rules_arr.push(toml::Value::Table(entry));
                }
            }
            "publish" => {
                let existing = find_rule_mut(rules_arr, &target_id).ok_or_else(|| {
                    structured_field_error("rule_id", "notification rule not found")
                })?;
                let draft = existing
                    .get("draft")
                    .cloned()
                    .ok_or_else(|| structured_field_error("rule_id", "rule has no draft"))?;
                let next_active_rev = existing
                    .get("active_revision")
                    .and_then(toml::Value::as_integer)
                    .unwrap_or(0)
                    + 1;
                existing.insert("active".to_owned(), draft);
                existing.insert(
                    "active_revision".to_owned(),
                    toml::Value::Integer(next_active_rev),
                );
                existing.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
            }
            "set_enabled" => {
                let enabled = args.enabled.ok_or_else(|| {
                    structured_field_error("enabled", "set_enabled requires enabled boolean")
                })?;
                let existing = find_rule_mut(rules_arr, &target_id).ok_or_else(|| {
                    structured_field_error("rule_id", "notification rule not found")
                })?;
                if let Some(draft) = existing
                    .get_mut("draft")
                    .and_then(toml::Value::as_table_mut)
                {
                    draft.insert("enabled".to_owned(), toml::Value::Boolean(enabled));
                }
                if let Some(active) = existing
                    .get_mut("active")
                    .and_then(toml::Value::as_table_mut)
                {
                    active.insert("enabled".to_owned(), toml::Value::Boolean(enabled));
                }
                existing.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
            }
            "delete" => {
                let before = rules_arr.len();
                rules_arr.retain(|v| v.get("id").and_then(toml::Value::as_str) != Some(&target_id));
                if rules_arr.len() == before {
                    return Err(structured_field_error(
                        "rule_id",
                        "notification rule not found",
                    ));
                }
            }
            other => {
                return Err(structured_field_error(
                    "action",
                    &format!(
                        "unsupported action '{other}'; expected list, upsert_draft, publish, set_enabled, or delete"
                    ),
                ));
            }
        }
        Ok(())
    })?;
    ctx.audit("mcp_manage_notification_rule", Some(&target_id), "success");
    Ok(ToolCallResult::json(json!({
        "action": args.action,
        "rule_id": target_id,
        "configuration_revision": next_rev,
        "restart_required": false,
    })))
}

fn find_rule_mut<'a>(rules: &'a mut [toml::Value], rule_id: &str) -> Option<&'a mut toml::Table> {
    rules
        .iter_mut()
        .filter_map(toml::Value::as_table_mut)
        .find(|tbl| tbl.get("id").and_then(toml::Value::as_str) == Some(rule_id))
}

fn validate_resolved_notification_rule(
    config_path: &Path,
    rule: &NotificationRule,
) -> Result<(), ToolError> {
    let secrets = config::load_secrets(config_path).unwrap_or_default();
    let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
    let mut resolved = rule.clone();
    for action in &mut resolved.actions {
        if !action.destination.trim().is_empty() {
            action.destination =
                config::resolve_secret_references(config_path, &action.destination).map_err(
                    |error| {
                        structured_field_error("rule", &redactor.redact_str(&error.to_string()))
                    },
                )?;
        }
    }
    resolved
        .validate()
        .map_err(|error| structured_field_error("rule", &redactor.redact_str(&error.to_string())))
}

fn validate_notification_rule_secrets(
    config_path: &Path,
    rule: &NotificationRule,
) -> Result<(), ToolError> {
    use crate::notifications::model::Channel;
    for (idx, action) in rule.actions.iter().enumerate() {
        let dest = action.destination.trim();
        if dest.is_empty() {
            continue;
        }
        if !matches!(action.channel, Channel::Browser) {
            validate_secret_reference_exists(
                config_path,
                dest,
                &format!("rule.actions.{idx}.destination"),
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageMqttForwarderArgs {
    expected_configuration_revision: String,
    enabled: Option<bool>,
    broker_url: Option<String>,
    client_id: Option<String>,
    instance_id: Option<String>,
    forwarder_id: Option<String>,
    topic_prefix: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    clear_username: bool,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    clear_password: bool,
    #[serde(default)]
    tls_ca_path: Option<String>,
    #[serde(default)]
    clear_tls_ca_path: bool,
    qos: Option<u8>,
    retain_events: Option<bool>,
    retain_health: Option<bool>,
    outbox_max_mb: Option<u64>,
    retry_min_ms: Option<u64>,
    retry_max_ms: Option<u64>,
    home_assistant: Option<HomeAssistantDiscoveryConfig>,
}

/// Configures `[event_forwarder.mqtt]` with `{secret:KEY}` password validation.
pub(super) fn tool_manage_mqtt_forwarder(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManageMqttForwarderArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_mqtt_forwarder params: {error}"))
    })?;
    let (saved, next_rev) = commit_config_table_update(
        ctx,
        &args.expected_configuration_revision,
        |root, path, _| {
            if let Some(password) = args.password.as_deref() {
                validate_secret_reference_exists(path, password, "event_forwarder.mqtt.password")?;
            }
            let ef = ensure_subtable(root, "event_forwarder")?;
            let mut mqtt: crate::event_forwarder::config::MqttForwarderConfig = ef
                .get("mqtt")
                .cloned()
                .map(toml::Value::try_into)
                .transpose()
                .map_err(|error| {
                    ToolError::internal(format!("failed to decode MQTT config: {error}"))
                })?
                .unwrap_or_default();
            if let Some(v) = args.enabled {
                mqtt.enabled = v;
            }
            if let Some(v) = args.broker_url.clone() {
                mqtt.broker_url = v;
            }
            if let Some(v) = args.client_id.clone() {
                mqtt.client_id = v;
            }
            if let Some(v) = args.instance_id.clone() {
                mqtt.instance_id = v;
            }
            if let Some(v) = args.forwarder_id.clone() {
                mqtt.forwarder_id = v;
            }
            if let Some(v) = args.topic_prefix.clone() {
                mqtt.topic_prefix = v;
            }
            if args.clear_username {
                mqtt.username = None;
            } else if let Some(v) = args.username.clone() {
                mqtt.username = Some(v);
            }
            if args.clear_password {
                mqtt.password = None;
            } else if let Some(v) = args.password.clone() {
                mqtt.password = Some(v);
            }
            if args.clear_tls_ca_path {
                mqtt.tls_ca_path = None;
            } else if let Some(v) = args.tls_ca_path.as_deref() {
                mqtt.tls_ca_path = Some(PathBuf::from(v));
            }
            if let Some(v) = args.qos {
                mqtt.qos = v;
            }
            if let Some(v) = args.retain_events {
                mqtt.retain_events = v;
            }
            if let Some(v) = args.retain_health {
                mqtt.retain_health = v;
            }
            if let Some(v) = args.outbox_max_mb {
                mqtt.outbox_max_mb = v;
            }
            if let Some(v) = args.retry_min_ms {
                mqtt.retry_min_ms = v;
            }
            if let Some(v) = args.retry_max_ms {
                mqtt.retry_max_ms = v;
            }
            if let Some(ha) = args.home_assistant.clone() {
                mqtt.home_assistant = ha;
            }
            mqtt.revision = mqtt.revision.saturating_add(1);
            mqtt.validate().map_err(|error| {
                structured_field_error("event_forwarder.mqtt", &error.to_string())
            })?;
            let encoded = toml::Value::try_from(&mqtt).map_err(|error| {
                ToolError::internal(format!("failed to serialize MQTT config: {error}"))
            })?;
            ef.insert("mqtt".to_owned(), encoded);
            Ok(())
        },
    )?;
    ctx.audit("mcp_manage_mqtt_forwarder", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "enabled": saved.event_forwarder.mqtt.enabled,
        "broker_url": saved.event_forwarder.mqtt.broker_url,
        "revision": saved.event_forwarder.mqtt.revision,
        "restart_required": true,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageCameraIngestArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    ftp: Option<camera_ingest::FtpConfig>,
    #[serde(default)]
    smtp: Option<camera_ingest::SmtpConfig>,
    #[serde(default)]
    sources: Option<Vec<camera_ingest::SourceConfig>>,
    #[serde(default)]
    clear: bool,
}

/// Configures `[camera_ingest]` FTP, SMTP, and per-camera push ingest sources.
pub(super) fn tool_manage_camera_ingest(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManageCameraIngestArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_camera_ingest params: {error}"))
    })?;
    let (saved, next_rev) = commit_config_table_update(
        ctx,
        &args.expected_configuration_revision,
        |root, path, _| {
            if args.clear {
                root.remove("camera_ingest");
                return Ok(());
            }
            let mut ingest: camera_ingest::Config = root
                .get("camera_ingest")
                .cloned()
                .map(toml::Value::try_into)
                .transpose()
                .map_err(|error| {
                    ToolError::internal(format!("failed to decode camera_ingest: {error}"))
                })?
                .unwrap_or_default();
            if let Some(ftp) = args.ftp.clone() {
                ingest.ftp = ftp;
            }
            if let Some(smtp) = args.smtp.clone() {
                ingest.smtp = smtp;
            }
            if let Some(sources) = args.sources.clone() {
                for (idx, source) in sources.iter().enumerate() {
                    validate_secret_reference_exists(
                        path,
                        &source.password,
                        &format!("camera_ingest.sources.{idx}.password"),
                    )?;
                }
                ingest.sources = sources;
            }
            ingest
                .validate()
                .map_err(|error| structured_field_error("camera_ingest", &error.to_string()))?;
            let encoded = toml::Value::try_from(&ingest).map_err(|error| {
                ToolError::internal(format!("failed to serialize camera_ingest: {error}"))
            })?;
            root.insert("camera_ingest".to_owned(), encoded);
            Ok(())
        },
    )?;
    ctx.audit("mcp_manage_camera_ingest", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "configured": saved.camera_ingest.is_some(),
        "restart_required": true,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagePrivacyArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    default: Option<PrivacySchedule>,
    #[serde(default)]
    clear_default: bool,
    #[serde(default)]
    cameras: Option<BTreeMap<String, PrivacySchedule>>,
    #[serde(default)]
    clear_cameras: Vec<String>,
}

/// Configures `[privacy]` default and per-camera recurring schedules and updates live state.
pub(super) fn tool_manage_privacy(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManagePrivacyArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_privacy params: {error}"))
    })?;
    let (saved, next_rev) =
        commit_config_table_update(ctx, &args.expected_configuration_revision, |root, _, _| {
            let mut privacy: config::PrivacyConfig = root
                .get("privacy")
                .cloned()
                .map(toml::Value::try_into)
                .transpose()
                .map_err(|error| {
                    ToolError::internal(format!("failed to decode privacy config: {error}"))
                })?
                .unwrap_or_default();
            if args.clear_default {
                privacy.default = None;
            } else if let Some(default_schedule) = args.default.clone() {
                privacy.default = Some(default_schedule);
            }
            for cam in &args.clear_cameras {
                privacy.cameras.remove(cam);
            }
            if let Some(cameras) = args.cameras.clone() {
                for (cam, schedule) in cameras {
                    privacy.cameras.insert(cam, schedule);
                }
            }
            let encoded = toml::Value::try_from(&privacy).map_err(|error| {
                ToolError::internal(format!("failed to serialize privacy config: {error}"))
            })?;
            root.insert("privacy".to_owned(), encoded);
            Ok(())
        })?;
    if let Err(error) = ctx.state.reload_privacy_from_configuration(&saved.source) {
        tracing::warn!(%error, "failed to reload live privacy policy after manage_privacy");
    } else {
        ctx.state.enforce_privacy_transitions();
    }
    ctx.audit("mcp_manage_privacy", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "privacy": saved.privacy,
        "restart_required": false,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagePeekLayoutsArgs {
    action: String,
    #[serde(default)]
    expected_configuration_revision: Option<String>,
    #[serde(default)]
    peek_layouts: Option<Value>,
}

/// Reads or updates `[peek_layouts]` with schema validation and revision checking.
pub(super) fn tool_manage_peek_layouts(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let args: ManagePeekLayoutsArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_peek_layouts params: {error}"))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    if args.action == "get" {
        ctx.require_admin()?;
        let (root, _, rev) = load_config_table_and_revision(config_path)?;
        let value = root
            .get("peek_layouts")
            .cloned()
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or_else(|| json!({}));
        ctx.audit("mcp_manage_peek_layouts", Some("get"), "success");
        return Ok(ToolCallResult::json(json!({
            "configuration_revision": rev,
            "peek_layouts": value,
        })));
    }
    ctx.require_write()?;
    if args.action != "replace" {
        return Err(structured_field_error(
            "action",
            "manage_peek_layouts action must be 'get' or 'replace'",
        ));
    }
    let expected = args
        .expected_configuration_revision
        .as_deref()
        .ok_or_else(|| {
            structured_field_error(
                "expected_configuration_revision",
                "replace requires expected_configuration_revision",
            )
        })?;
    let next_value = args.peek_layouts.ok_or_else(|| {
        structured_field_error("peek_layouts", "replace requires peek_layouts object")
    })?;
    let (_, next_rev) = commit_config_table_update(ctx, expected, |root, _, _| {
        let encoded: toml::Value = serde_json::from_value(next_value.clone()).map_err(|error| {
            structured_field_error("peek_layouts", &format!("invalid TOML structure: {error}"))
        })?;
        root.insert("peek_layouts".to_owned(), encoded);
        peek_layouts::validate_configuration(root)
            .map_err(|error| structured_field_error("peek_layouts", &error.to_string()))?;
        Ok(())
    })?;
    ctx.audit("mcp_manage_peek_layouts", Some("replace"), "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "restart_required": false,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageConfigurationTemplateArgs {
    action: String,
    #[serde(default)]
    expected_configuration_revision: Option<String>,
    #[serde(default)]
    template_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, alias = "expected_template_version")]
    expected_revision: Option<u64>,
    #[serde(default)]
    username_secret_reference: Option<String>,
    #[serde(default)]
    password_secret_reference: Option<String>,
    #[serde(default)]
    onvif_port: Option<u16>,
    #[serde(default)]
    http_port: Option<u16>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    record_generic_motion_events: Option<bool>,
    #[serde(default)]
    recording_mode: Option<String>,
    #[serde(default)]
    event_recording_duration_secs: Option<u32>,
    #[serde(default)]
    event_pre_recording_duration_secs: Option<u32>,
    #[serde(default)]
    event_recording_stream: Option<String>,
}

/// Manages reusable camera `[configuration_templates]` via the configuration controller.
pub(super) fn tool_manage_configuration_template(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let args: ManageConfigurationTemplateArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!(
            "invalid manage_configuration_template params: {error}"
        ))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    if args.action == "list" {
        ctx.require_admin()?;
        let (root, _, rev) = load_config_table_and_revision(config_path)?;
        let templates = root
            .get("configuration_templates")
            .cloned()
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or_else(|| json!({}));
        ctx.audit("mcp_manage_configuration_template", Some("list"), "success");
        return Ok(ToolCallResult::json(json!({
            "configuration_revision": rev,
            "configuration_templates": templates,
        })));
    }
    ctx.require_write()?;
    if let Some(u) = args.username_secret_reference.as_deref() {
        validate_secret_reference_exists(config_path, u, "username_secret_reference")?;
    }
    if let Some(p) = args.password_secret_reference.as_deref() {
        validate_secret_reference_exists(config_path, p, "password_secret_reference")?;
    }
    let snapshot_rev = resolve_snapshot_revision_for_template(
        ctx,
        config_path,
        args.expected_configuration_revision.as_deref(),
    )?;
    let command = match args.action.as_str() {
        "create" => proto::ConfigurationCommand {
            action: Some(proto::configuration_command::Action::SaveTemplate(
                proto::SaveConfigurationTemplate {
                    expected_configuration_revision: snapshot_rev,
                    template: Some(proto::ConfigurationTemplate {
                        template_id: String::new(),
                        version: 0,
                        name: args.name.clone().unwrap_or_default(),
                        description: args.description.clone().unwrap_or_default(),
                        values: Some(build_template_values(&args)?),
                        created_at_ms: 0,
                        updated_at_ms: 0,
                    }),
                    expected_template_version: None,
                },
            )),
        },
        "update" => proto::ConfigurationCommand {
            action: Some(proto::configuration_command::Action::SaveTemplate(
                proto::SaveConfigurationTemplate {
                    expected_configuration_revision: snapshot_rev,
                    template: Some(proto::ConfigurationTemplate {
                        template_id: args.template_id.clone().unwrap_or_default(),
                        version: 0,
                        name: args.name.clone().unwrap_or_default(),
                        description: args.description.clone().unwrap_or_default(),
                        values: Some(build_template_values(&args)?),
                        created_at_ms: 0,
                        updated_at_ms: 0,
                    }),
                    expected_template_version: args.expected_revision,
                },
            )),
        },
        "delete" => proto::ConfigurationCommand {
            action: Some(proto::configuration_command::Action::DeleteTemplate(
                proto::DeleteConfigurationTemplate {
                    template_id: args.template_id.clone().unwrap_or_default(),
                    expected_configuration_revision: snapshot_rev,
                },
            )),
        },
        other => {
            return Err(structured_field_error(
                "action",
                &format!("unsupported action '{other}'; expected list, create, update, or delete"),
            ));
        }
    };
    let result = configuration::dispatch_as(
        ctx.state,
        SessionId::from_u64(0),
        &ctx.identity.principal,
        command,
    )
    .map_err(ToolError::from_control)?;
    let (_, _, next_rev) = load_config_table_and_revision(config_path)?;
    ctx.audit(
        "mcp_manage_configuration_template",
        args.template_id.as_deref(),
        "success",
    );
    Ok(ToolCallResult::json(json!({
        "action": args.action,
        "configuration_revision": next_rev,
        "result": format!("{result:?}"),
        "restart_required": false,
    })))
}

fn resolve_snapshot_revision_for_template(
    ctx: &McpContext<'_>,
    config_path: &Path,
    expected: Option<&str>,
) -> Result<String, ToolError> {
    let get = proto::ConfigurationCommand {
        action: Some(proto::configuration_command::Action::Get(
            proto::GetConfigurationSnapshot {
                page_size: Some(1),
                page_token: String::new(),
            },
        )),
    };
    let snapshot_rev = match configuration::dispatch_as(
        ctx.state,
        SessionId::from_u64(0),
        &ctx.identity.principal,
        get,
    )
    .map_err(ToolError::from_control)?
    {
        proto::ok::Result::ConfigurationResult(proto::ConfigurationResult {
            result: Some(proto::configuration_result::Result::Snapshot(snap)),
        }) => snap.configuration_revision,
        _ => return Err(ToolError::internal("failed to read configuration snapshot")),
    };
    let Some(expected) = expected.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(snapshot_rev);
    };
    let (_, _, runtime_rev) = load_config_table_and_revision(config_path)?;
    if expected == snapshot_rev || expected == runtime_rev {
        Ok(snapshot_rev)
    } else {
        Err(ToolError::invalid_params_with_data(
            format!(
                "configuration revision conflict: expected {expected}, current is {runtime_rev}"
            ),
            json!({
                "expected_configuration_revision": expected,
                "current_configuration_revision": runtime_rev,
            }),
        ))
    }
}

fn build_template_values(
    args: &ManageConfigurationTemplateArgs,
) -> Result<proto::CameraTemplateValues, ToolError> {
    let backend = args
        .backend
        .as_deref()
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "auto" => Ok(proto::CameraBackend::Auto as i32),
            "retina" => Ok(proto::CameraBackend::Retina as i32),
            "reo_proto" | "reo-proto" => Ok(proto::CameraBackend::ReoProto as i32),
            _ => Err(structured_field_error("backend", "unsupported backend")),
        })
        .transpose()?;
    let transport = args
        .transport
        .as_deref()
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "tcp" => Ok(proto::CameraTransport::Tcp as i32),
            "udp" => Ok(proto::CameraTransport::Udp as i32),
            _ => Err(structured_field_error("transport", "unsupported transport")),
        })
        .transpose()?;
    let recording_mode = args
        .recording_mode
        .as_deref()
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "sub" => Ok(proto::CameraRecordingMode::Sub as i32),
            "main" => Ok(proto::CameraRecordingMode::Main as i32),
            "both" => Ok(proto::CameraRecordingMode::Both as i32),
            "event_boost" | "event-boost" => Ok(proto::CameraRecordingMode::EventBoost as i32),
            "off" => Ok(proto::CameraRecordingMode::Off as i32),
            "event_only" | "event-only" => Ok(proto::CameraRecordingMode::EventOnly as i32),
            _ => Err(structured_field_error(
                "recording_mode",
                "unsupported recording_mode",
            )),
        })
        .transpose()?;
    let event_recording_stream = args
        .event_recording_stream
        .as_deref()
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "sub" => Ok(proto::EventRecordingStream::Sub as i32),
            "main" => Ok(proto::EventRecordingStream::Main as i32),
            _ => Err(structured_field_error(
                "event_recording_stream",
                "unsupported event_recording_stream",
            )),
        })
        .transpose()?;
    Ok(proto::CameraTemplateValues {
        username_secret_reference: args.username_secret_reference.clone(),
        password_secret_reference: args.password_secret_reference.clone(),
        onvif_port: args.onvif_port.map(u32::from),
        http_port: args.http_port.map(u32::from),
        backend,
        transport,
        record_generic_motion_events: args.record_generic_motion_events,
        recording_mode,
        event_recording_duration_secs: args.event_recording_duration_secs,
        event_pre_recording_duration_secs: args.event_pre_recording_duration_secs,
        event_recording_stream,
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateSystemSettingsArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    server: Option<ServerPatch>,
    #[serde(default)]
    webrtc: Option<WebRtcPatch>,
    #[serde(default)]
    analytics: Option<AnalyticsPatch>,
    #[serde(default)]
    battery_wake: Option<BatteryWakePatch>,
    #[serde(default)]
    cloud_notifications: Option<CloudNotificationsBooleansPatch>,
    #[serde(default)]
    direct_card: Option<DirectCardPatch>,
    #[serde(default)]
    logging: Option<LoggingPatch>,
    #[serde(default)]
    operational_events: Option<OperationalEventsPatch>,
    #[serde(default)]
    remote_relay: Option<RemoteRelayPatch>,
    #[serde(default)]
    sharing: Option<SharingPatch>,
    #[serde(default)]
    updates: Option<UpdatesPatch>,
    #[serde(default)]
    usage_reporting: Option<UsageReportingPatch>,
    #[serde(default)]
    access: Option<AccessPatch>,
    #[serde(default)]
    mcp: Option<McpNonPrivilegePatch>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerPatch {
    site_timezone: Option<String>,
    #[serde(default)]
    clear_site_timezone: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebRtcPatch {
    udp_port: Option<u16>,
    nat_mapping: Option<WebRtcNatMappingMode>,
    public_ip: Option<Ipv4Addr>,
    #[serde(default)]
    clear_public_ip: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalyticsPatch {
    enabled: Option<bool>,
    timezone: Option<String>,
    week_start: Option<crate::storage::analytics::WeekStart>,
    max_rollup_rows: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatteryWakePatch {
    enabled: Option<bool>,
    bind: Option<Ipv4Addr>,
    #[serde(default)]
    clear_bind: bool,
    middleman_port: Option<u16>,
    register_port: Option<u16>,
    heartbeat_secs: Option<u64>,
    stale_after_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudNotificationsBooleansPatch {
    enabled: Option<bool>,
    encrypted_details_enabled: Option<bool>,
    encrypted_snapshots_enabled: Option<bool>,
    image_previews_enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectCardPatch {
    allowed_origins: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoggingPatch {
    service: ServiceLogDestination,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationalEventsPatch {
    warning_hold_down_secs: Option<u64>,
    outage_hold_down_secs: Option<u64>,
    recovery_debounce_secs: Option<u64>,
    record_short_flaps: Option<bool>,
    cameras: Option<BTreeMap<String, OperationalEventOverride>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteRelayPatch {
    enabled: Option<bool>,
    keepalive_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharingPatch {
    enabled: Option<bool>,
    public_origin: Option<String>,
    #[serde(default)]
    clear_public_origin: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatesPatch {
    channel: Option<UpdatesChannel>,
    #[serde(default)]
    clear_channel: bool,
    mode: Option<UpdatesMode>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageReportingPatch {
    basic: Option<bool>,
    camera_compatibility: Option<bool>,
    feature_adoption: Option<bool>,
    consented_disclosure_revision: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessPatch {
    local_networks: Option<Vec<IpNet>>,
    trusted_proxies: Option<Vec<IpNet>>,
    require_secure_remote: Option<bool>,
    failed_authentication_limit: Option<u32>,
    failed_authentication_window_secs: Option<u64>,
    session_idle_timeout_secs: Option<u64>,
    session_absolute_timeout_secs: Option<u64>,
    max_sessions_per_principal: Option<u32>,
    max_sessions_per_address: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpNonPrivilegePatch {
    max_concurrent_requests: Option<usize>,
    max_response_bytes: Option<usize>,
    request_timeout_seconds: Option<u64>,
    max_snapshot_bytes: Option<usize>,
    max_snapshot_dimension: Option<u32>,
    snapshot_min_interval_seconds: Option<u64>,
    max_timeline_sample_frames: Option<u32>,
    max_debug_capture_bytes: Option<usize>,
    max_debug_storage_bytes: Option<u64>,
}

/// Updates non-secret system settings across `[server]`, `[webrtc]`, `[analytics]`, `[access]`,
/// `[battery_wake]`, `[cloud_notifications]` (booleans only), `[direct_card]`, `[logging]`,
/// `[operational_events]`, `[remote_relay]` (`enabled`/`keepalive_secs`), `[sharing]`, `[updates]`,
/// `[usage_reporting]`, and `[mcp]` (non-privilege limits/timers only).
pub(super) fn tool_update_system_settings(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: UpdateSystemSettingsArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid update_system_settings params: {error}"))
    })?;
    let mut updated_sections: Vec<&'static str> = Vec::new();
    let mut restart_required = false;

    let (saved, next_rev) =
        commit_config_table_update(ctx, &args.expected_configuration_revision, |root, _, _| {
            apply_system_patches(root, &args, &mut updated_sections, &mut restart_required)
        })?;

    if updated_sections.contains(&"remote_relay") {
        if let Some(handle) = &ctx.state.remote_relay {
            handle.notify_config_changed(&saved.remote_relay, None);
        }
        let should_map = saved
            .webrtc
            .network_config(saved.remote_relay.enabled)
            .nat_mapping;
        ctx.state.webrtc.set_nat_mapping_enabled(should_map);
    }
    ctx.audit("mcp_update_system_settings", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "updated_sections": updated_sections,
        "restart_required": restart_required,
    })))
}

fn apply_system_patches(
    root: &mut toml::Table,
    args: &UpdateSystemSettingsArgs,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    if let Some(patch) = &args.server {
        let mut cfg: config::ServerConfig = decode_section_or_default(root, "server")?;
        if patch.clear_site_timezone {
            cfg.site_timezone = None;
        } else if let Some(tz) = &patch.site_timezone {
            cfg.site_timezone = Some(tz.clone());
        }
        cfg.validate()
            .map_err(|e| structured_field_error("server.site_timezone", &e.to_string()))?;
        write_or_remove_default(root, "server", &cfg, cfg.is_default())?;
        updated.push("server");
        *restart_required = true;
    }
    if let Some(patch) = &args.webrtc {
        let mut cfg: config::WebRtcConfig = decode_section_or_default(root, "webrtc")?;
        if let Some(port) = patch.udp_port {
            cfg.udp_port = port;
        }
        if let Some(mode) = patch.nat_mapping {
            cfg.nat_mapping = mode;
        }
        if patch.clear_public_ip {
            cfg.public_ip = None;
        } else if let Some(ip) = patch.public_ip {
            cfg.public_ip = Some(ip);
        }
        cfg.validate()
            .map_err(|e| structured_field_error("webrtc", &e.to_string()))?;
        write_or_remove_default(root, "webrtc", &cfg, cfg.is_default())?;
        updated.push("webrtc");
        *restart_required = true;
    }
    if let Some(patch) = &args.analytics {
        let mut cfg: config::AnalyticsConfig = decode_section_or_default(root, "analytics")?;
        if let Some(v) = patch.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = &patch.timezone {
            cfg.timezone = v.clone();
        }
        if let Some(v) = patch.week_start {
            cfg.week_start = v;
        }
        if let Some(v) = patch.max_rollup_rows {
            cfg.max_rollup_rows = v;
        }
        cfg.validate()
            .map_err(|e| structured_field_error("analytics", &e.to_string()))?;
        write_section(root, "analytics", &cfg)?;
        updated.push("analytics");
        *restart_required = true;
    }
    if let Some(patch) = &args.battery_wake {
        let mut cfg: config::BatteryWakeConfig = decode_section_or_default(root, "battery_wake")?;
        if let Some(v) = patch.enabled {
            cfg.enabled = v;
        }
        if patch.clear_bind {
            cfg.bind = None;
        } else if let Some(v) = patch.bind {
            cfg.bind = Some(v);
        }
        if let Some(v) = patch.middleman_port {
            cfg.middleman_port = v;
        }
        if let Some(v) = patch.register_port {
            cfg.register_port = v;
        }
        if let Some(v) = patch.heartbeat_secs {
            cfg.heartbeat_secs = v;
        }
        if let Some(v) = patch.stale_after_secs {
            cfg.stale_after_secs = v;
        }
        write_section(root, "battery_wake", &cfg)?;
        updated.push("battery_wake");
        *restart_required = true;
    }
    if let Some(patch) = &args.cloud_notifications {
        let tbl = ensure_subtable(root, "cloud_notifications")?;
        if let Some(v) = patch.enabled {
            tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
        }
        if let Some(v) = patch.encrypted_details_enabled {
            tbl.insert(
                "encrypted_details_enabled".to_owned(),
                toml::Value::Boolean(v),
            );
        }
        if let Some(v) = patch.encrypted_snapshots_enabled {
            tbl.insert(
                "encrypted_snapshots_enabled".to_owned(),
                toml::Value::Boolean(v),
            );
        }
        if let Some(v) = patch.image_previews_enabled {
            tbl.insert("image_previews_enabled".to_owned(), toml::Value::Boolean(v));
        }
        let rev = tbl
            .get("revision")
            .and_then(toml::Value::as_integer)
            .unwrap_or(0)
            + 1;
        tbl.insert("revision".to_owned(), toml::Value::Integer(rev));
        updated.push("cloud_notifications");
        *restart_required = true;
    }
    if let Some(patch) = &args.direct_card {
        let cfg = config::DirectCardConfig {
            allowed_origins: patch.allowed_origins.clone(),
        };
        cfg.validate()
            .map_err(|e| structured_field_error("direct_card.allowed_origins", &e.to_string()))?;
        write_section(root, "direct_card", &cfg)?;
        updated.push("direct_card");
    }
    if let Some(patch) = &args.logging {
        let cfg = config::LoggingConfig {
            service: patch.service,
        };
        write_section(root, "logging", &cfg)?;
        updated.push("logging");
        *restart_required = true;
    }
    apply_remaining_system_patches(root, args, updated, restart_required)
}

fn apply_remaining_system_patches(
    root: &mut toml::Table,
    args: &UpdateSystemSettingsArgs,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    if let Some(patch) = &args.operational_events {
        let mut cfg: config::OperationalEventsConfig =
            decode_section_or_default(root, "operational_events")?;
        if let Some(v) = patch.warning_hold_down_secs {
            cfg.warning_hold_down_secs = v;
        }
        if let Some(v) = patch.outage_hold_down_secs {
            cfg.outage_hold_down_secs = v;
        }
        if let Some(v) = patch.recovery_debounce_secs {
            cfg.recovery_debounce_secs = v;
        }
        if let Some(v) = patch.record_short_flaps {
            cfg.record_short_flaps = v;
        }
        if let Some(cams) = &patch.cameras {
            cfg.cameras = cams.clone();
        }
        write_section(root, "operational_events", &cfg)?;
        updated.push("operational_events");
        *restart_required = true;
    }
    if let Some(patch) = &args.remote_relay {
        let tbl = ensure_subtable(root, "remote_relay")?;
        if let Some(v) = patch.enabled {
            tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
        }
        if let Some(v) = patch.keepalive_secs {
            let clamped = v.clamp(10, 120);
            tbl.insert(
                "keepalive_secs".to_owned(),
                toml::Value::Integer(i64::try_from(clamped).unwrap_or(25)),
            );
        }
        let rev = tbl
            .get("revision")
            .and_then(toml::Value::as_integer)
            .unwrap_or(0)
            + 1;
        tbl.insert("revision".to_owned(), toml::Value::Integer(rev));
        updated.push("remote_relay");
    }
    if let Some(patch) = &args.sharing {
        let tbl = ensure_subtable(root, "sharing")?;
        if let Some(v) = patch.enabled {
            tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
        }
        if patch.clear_public_origin {
            tbl.remove("public_origin");
        } else if let Some(origin) = &patch.public_origin {
            tbl.insert(
                "public_origin".to_owned(),
                toml::Value::String(origin.clone()),
            );
        }
        let rev = tbl
            .get("revision")
            .and_then(toml::Value::as_integer)
            .unwrap_or(0)
            + 1;
        tbl.insert("revision".to_owned(), toml::Value::Integer(rev));
        updated.push("sharing");
        *restart_required = true;
    }
    if let Some(patch) = &args.updates {
        let mut cfg: config::UpdatesConfig = decode_section_or_default(root, "updates")?;
        if patch.clear_channel {
            cfg.channel = None;
        } else if let Some(ch) = patch.channel {
            cfg.channel = Some(ch);
        }
        if let Some(mode) = patch.mode {
            cfg.mode = mode;
        }
        write_or_remove_default(root, "updates", &cfg, cfg.is_empty())?;
        updated.push("updates");
    }
    if let Some(patch) = &args.usage_reporting {
        let mut cfg: config::usage_reporting::UsageReportingConfig =
            decode_section_or_default(root, "usage_reporting")?;
        if let Some(v) = patch.basic {
            cfg.basic = v;
        }
        if let Some(v) = patch.camera_compatibility {
            cfg.camera_compatibility = v;
        }
        if let Some(v) = patch.feature_adoption {
            cfg.feature_adoption = v;
        }
        if let Some(v) = patch.consented_disclosure_revision {
            cfg.consented_disclosure_revision = v;
        }
        cfg.validate()
            .map_err(|e| structured_field_error("usage_reporting", &e.to_string()))?;
        write_section(root, "usage_reporting", &cfg)?;
        updated.push("usage_reporting");
    }
    if let Some(patch) = &args.access {
        let mut cfg: config::AccessConfig = decode_section_or_default(root, "access")?;
        if let Some(v) = &patch.local_networks {
            cfg.local_networks = v.clone();
        }
        if let Some(v) = &patch.trusted_proxies {
            cfg.trusted_proxies = v.clone();
        }
        if let Some(v) = patch.require_secure_remote {
            cfg.require_secure_remote = v;
        }
        if let Some(v) = patch.failed_authentication_limit {
            cfg.failed_authentication_limit = v;
        }
        if let Some(v) = patch.failed_authentication_window_secs {
            cfg.failed_authentication_window_secs = v;
        }
        if let Some(v) = patch.session_idle_timeout_secs {
            cfg.session_idle_timeout_secs = v;
        }
        if let Some(v) = patch.session_absolute_timeout_secs {
            cfg.session_absolute_timeout_secs = v;
        }
        if let Some(v) = patch.max_sessions_per_principal {
            cfg.max_sessions_per_principal = v;
        }
        if let Some(v) = patch.max_sessions_per_address {
            cfg.max_sessions_per_address = v;
        }
        validate_access_anti_lockout(&cfg)?;
        write_section(root, "access", &cfg)?;
        updated.push("access");
        *restart_required = true;
    }
    if let Some(patch) = &args.mcp {
        let mut cfg: config::mcp::McpConfig = decode_section_or_default(root, "mcp")?;
        if let Some(v) = patch.max_concurrent_requests {
            cfg.max_concurrent_requests = v;
        }
        if let Some(v) = patch.max_response_bytes {
            cfg.max_response_bytes = v;
        }
        if let Some(v) = patch.request_timeout_seconds {
            cfg.request_timeout_seconds = v;
        }
        if let Some(v) = patch.max_snapshot_bytes {
            cfg.max_snapshot_bytes = v;
        }
        if let Some(v) = patch.max_snapshot_dimension {
            cfg.max_snapshot_dimension = v;
        }
        if let Some(v) = patch.snapshot_min_interval_seconds {
            cfg.snapshot_min_interval_seconds = v;
        }
        if let Some(v) = patch.max_timeline_sample_frames {
            cfg.max_timeline_sample_frames = v;
        }
        if let Some(v) = patch.max_debug_capture_bytes {
            cfg.max_debug_capture_bytes = v;
        }
        if let Some(v) = patch.max_debug_storage_bytes {
            cfg.max_debug_storage_bytes = v;
        }
        cfg.validate()
            .map_err(|e| structured_field_error("mcp", &e.to_string()))?;
        write_section(root, "mcp", &cfg)?;
        updated.push("mcp");
        *restart_required = true;
    }
    if updated.is_empty() {
        return Err(ToolError::invalid_params(
            "update_system_settings requires at least one settings section",
        ));
    }
    Ok(())
}

fn ensure_subtable<'a>(
    root: &'a mut toml::Table,
    key: &str,
) -> Result<&'a mut toml::Table, ToolError> {
    root.entry(key.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| ToolError::internal(format!("{key} is not a TOML table")))
}

fn decode_section_or_default<T: Default + serde::de::DeserializeOwned>(
    root: &toml::Table,
    key: &str,
) -> Result<T, ToolError> {
    root.get(key).map_or_else(
        || Ok(T::default()),
        |value| {
            value.clone().try_into().map_err(|error| {
                ToolError::internal(format!("failed to decode [{key}] section: {error}"))
            })
        },
    )
}

fn write_section<T: serde::Serialize>(
    root: &mut toml::Table,
    key: &str,
    value: &T,
) -> Result<(), ToolError> {
    let encoded = toml::Value::try_from(value)
        .map_err(|error| ToolError::internal(format!("failed to serialize [{key}]: {error}")))?;
    root.insert(key.to_owned(), encoded);
    Ok(())
}

fn write_or_remove_default<T: serde::Serialize>(
    root: &mut toml::Table,
    key: &str,
    value: &T,
    is_default: bool,
) -> Result<(), ToolError> {
    if is_default {
        root.remove(key);
        Ok(())
    } else {
        write_section(root, key, value)
    }
}
