//! Typed domain MCP configuration tools covering every non-secret section in `config.toml`.
//!
//! Includes `restart_server`, `manage_storage_volumes`, `manage_notification_rule`,
//! `manage_mqtt_forwarder`, `manage_camera_ingest`, `manage_privacy`, `manage_peek_layouts`,
//! `manage_configuration_template`, and `update_system_settings`.

use super::{
    configuration,
    mcp::{McpContext, ToolError},
    mcp_config_patch::validate_storage_safety_guards,
    mcp_config_policy::{
        commit_config_table_update, forbid_bearer_access_mutation, is_supervised_restart_available,
        load_config_table_and_revisions, structured_field_error, validate_secret_reference_exists,
        verify_locked_revision,
    },
    peek_layouts, sharing, sync_catalog_volume_limits, unix_time_ms,
};
use crate::{
    api::proto,
    camera_ingest,
    config::{
        self, Config, OperationalEventOverride, ServiceLogDestination, UpdatesChannel, UpdatesMode,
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
    collections::{BTreeMap, BTreeSet},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

const REMOTE_RELAY_MIN_KEEPALIVE_SECS: u64 = 30;
const REMOTE_RELAY_MAX_KEEPALIVE_SECS: u64 = 45;

/// Synchronizes live in-memory subsystem handles for any changed sections in `sections`.
///
/// Returns `true` when at least one changed section could not be applied live and still requires a
/// process restart to take effect.
pub(super) fn activate_live_sections(
    ctx: &McpContext<'_>,
    config_path: &Path,
    saved: &Config,
    sections: &BTreeSet<&str>,
) -> bool {
    let mut needs_restart = false;
    if sections.contains("privacy") {
        if ctx
            .state
            .reload_privacy_from_configuration(&saved.source)
            .is_ok()
        {
            ctx.state.enforce_privacy_transitions();
        } else {
            needs_restart = true;
        }
    }
    if sections.contains("storage") {
        sync_catalog_volume_limits(ctx.state, saved.storage.named_volumes.as_ref());
    }
    if sections.contains("homekit") {
        if let Some(handle) = ctx.state.homekit.as_ref() {
            if handle.apply_config(saved.homekit.clone(), None).is_err() {
                needs_restart = true;
            }
        } else {
            needs_restart = true;
        }
    }
    if sections.contains("updates") {
        ctx.state
            .supervisor_runtime
            .set_policy(saved.updates.clone(), unix_time_ms());
        ctx.state.supervisor_runtime.signal_reload_policy();
    }
    if sections.contains("usage_reporting")
        && ctx
            .state
            .usage_reporting
            .apply_live_config(
                ctx.state,
                ctx.router_tx,
                config_path,
                &saved.usage_reporting,
            )
            .is_err()
    {
        needs_restart = true;
    }
    if sections.contains("cloud_notifications") {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        if let Some(cloud) = ctx.state.cloud_notifications.as_ref() {
            if cloud
                .apply_settings(saved.cloud_notifications.clone(), now_ms)
                .is_err()
            {
                needs_restart = true;
            }
        } else {
            needs_restart = true;
        }
    }
    if sections.contains("event_forwarder") {
        if let Some(handle) = ctx.state.event_forwarder.as_ref() {
            if handle
                .update_config(saved.event_forwarder.mqtt.clone())
                .is_err()
            {
                needs_restart = true;
            }
        } else {
            needs_restart = true;
        }
    }
    if sections.contains("sharing") && sharing::activate(ctx.state, saved).is_err() {
        needs_restart = true;
    }
    if sections.contains("mcp") {
        ctx.state.mcp.apply_live_config(saved.mcp.clone());
    }
    if !sections.is_empty() {
        ctx.state.bump_capabilities_revision();
    }
    needs_restart
}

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
        let _guard = ctx
            .state
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, _, runtime_rev, snapshot_rev) = load_config_table_and_revisions(config_path)?;
        verify_locked_revision(expected, &runtime_rev, snapshot_rev.as_deref())?;
    }
    let Some(control) = ctx.state.restart_control.clone() else {
        return Err(ToolError::internal("server restart control is unavailable"));
    };
    ctx.audit("mcp_restart_server", None, "success");
    if !control.restart.is_requested() {
        // Delay shutdown briefly so the JSON-RPC HTTP response flushes cleanly to the MCP client.
        let _ = std::thread::Builder::new()
            .name("mcp-supervised-restart".to_owned())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                control.restart.request();
                control.shutdown.cancel();
            });
    }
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
        |root, path, secrets| {
            let before = root.clone();
            apply_storage_volumes_patch(root, path, &args)?;
            let next_cfg = config::validated_configuration_table_with_secrets(path, root, secrets)
                .map_err(|error| structured_field_error("storage", &error.to_string()))?;
            validate_storage_safety_guards(ctx, path, &before, &next_cfg, secrets)?;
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

fn apply_storage_volumes_patch(
    root: &mut toml::Table,
    path: &Path,
    args: &ManageStorageVolumesArgs,
) -> Result<(), ToolError> {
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
        config::validate_volume_configuration(path, &current)
            .map_err(|error| structured_field_error("storage.named_volumes", &error.to_string()))?;
        let encoded = toml::Value::try_from(&current).map_err(|error| {
            ToolError::internal(format!("failed to serialize named_volumes: {error}"))
        })?;
        storage.insert("named_volumes".to_owned(), encoded);
    }
    if args.clear_archive {
        storage.remove("archive");
    } else if let Some(archive) = args.archive.as_ref() {
        config::validate_archive_configuration(path, archive)
            .map_err(|error| structured_field_error("storage.archive", &error.to_string()))?;
        let encoded = toml::Value::try_from(archive).map_err(|error| {
            ToolError::internal(format!("failed to serialize storage.archive: {error}"))
        })?;
        storage.insert("archive".to_owned(), encoded);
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

/// Manages `[[notifications.rules]]` (list, upsert_draft, publish, set_enabled, delete).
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
        return list_notification_rules(ctx, config_path);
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

    if let Some(handle) = ctx.state.notifications.as_ref() {
        return mutate_notification_rule_live(
            ctx,
            config_path,
            handle,
            expected_rev,
            &owner_id,
            now_ms,
            &args,
            &mut target_id,
        );
    }

    let (_, next_rev) = commit_config_table_update(ctx, expected_rev, |root, _, _| {
        mutate_notification_rule_in_table(root, &owner_id, now_ms, &args, &mut target_id)
    })?;
    ctx.audit("mcp_manage_notification_rule", Some(&target_id), "success");
    Ok(ToolCallResult::json(json!({
        "action": args.action,
        "rule_id": target_id,
        "configuration_revision": next_rev,
        "restart_required": true,
    })))
}

fn list_notification_rules(
    ctx: &McpContext<'_>,
    config_path: &Path,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_admin()?;
    let (root, _, rev, _) = load_config_table_and_revisions(config_path)?;
    let rules = root
        .get("notifications")
        .and_then(|n| n.get("rules"))
        .cloned()
        .unwrap_or_else(|| toml::Value::Array(Vec::new()));
    let rules_json = serde_json::to_value(rules).unwrap_or_else(|_| json!([]));
    ctx.audit("mcp_manage_notification_rule", Some("list"), "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": rev,
        "rules": rules_json,
    })))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Live notification mutation forwards context, handle, revision, owner, timestamp, and parsed args."
)]
fn mutate_notification_rule_live(
    ctx: &McpContext<'_>,
    config_path: &Path,
    handle: &crate::notifications::Handle,
    expected_rev: &str,
    owner_id: &str,
    now_ms: i64,
    args: &ManageNotificationRuleArgs,
    target_id: &mut String,
) -> Result<ToolCallResult, ToolError> {
    {
        let _guard = ctx
            .state
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_, _, runtime_rev, snapshot_rev) = load_config_table_and_revisions(config_path)?;
        verify_locked_revision(expected_rev, &runtime_rev, snapshot_rev.as_deref())?;
    }
    let existing = handle
        .rules(owner_id)
        .map_err(|e| ToolError::internal(format!("failed to list live rules: {e}")))?
        .into_iter()
        .find(|r| r.id == *target_id);
    match args.action.as_str() {
        "upsert_draft" => {
            let mut rule = args.rule.clone().ok_or_else(|| {
                structured_field_error("rule", "upsert_draft requires rule object")
            })?;
            if target_id.trim().is_empty() {
                *target_id = if rule.id.trim().is_empty() {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    rule.id.clone()
                };
            }
            let expected_draft = args
                .expected_revision
                .unwrap_or_else(|| existing.as_ref().map_or(0, |r| r.draft_revision));
            rule.id.clone_from(target_id);
            rule.owner_id = owner_id.to_owned();
            rule.revision = expected_draft.saturating_add(1);
            handle
                .save_draft(rule, expected_draft, now_ms)
                .map_err(|e| structured_field_error("rule", &e.to_string()))?;
        }
        "publish" => {
            let record = existing
                .ok_or_else(|| structured_field_error("rule_id", "notification rule not found"))?;
            handle
                .activate(
                    target_id.as_str(),
                    owner_id,
                    record.active_revision,
                    record.draft_revision,
                    now_ms,
                )
                .map_err(|e| structured_field_error("rule_id", &e.to_string()))?;
        }
        "set_enabled" => {
            let enabled = args.enabled.ok_or_else(|| {
                structured_field_error("enabled", "set_enabled requires enabled boolean")
            })?;
            let record = existing
                .ok_or_else(|| structured_field_error("rule_id", "notification rule not found"))?;
            let mut draft = record.draft;
            draft.enabled = enabled;
            draft.revision = record.draft_revision.saturating_add(1);
            let saved = handle
                .save_draft(draft, record.draft_revision, now_ms)
                .map_err(|e| structured_field_error("rule_id", &e.to_string()))?;
            if record.active.is_some() {
                handle
                    .activate(
                        target_id.as_str(),
                        owner_id,
                        record.active_revision,
                        saved.draft_revision,
                        now_ms,
                    )
                    .map_err(|e| structured_field_error("rule_id", &e.to_string()))?;
            }
        }
        "delete" => {
            let record = existing
                .ok_or_else(|| structured_field_error("rule_id", "notification rule not found"))?;
            handle
                .delete(
                    target_id.as_str(),
                    owner_id,
                    record.active_revision,
                    record.draft_revision,
                    now_ms,
                )
                .map_err(|e| structured_field_error("rule_id", &e.to_string()))?;
        }
        other => {
            return Err(structured_field_error(
                "action",
                &format!(
                    "unsupported action '{other}'. Expected list, upsert_draft, publish, set_enabled, or delete"
                ),
            ));
        }
    }
    let (_, _, next_rev, _) = load_config_table_and_revisions(config_path)?;
    ctx.audit("mcp_manage_notification_rule", Some(target_id), "success");
    Ok(ToolCallResult::json(json!({
        "action": args.action,
        "rule_id": target_id,
        "configuration_revision": next_rev,
        "restart_required": false,
    })))
}

fn mutate_notification_rule_in_table(
    root: &mut toml::Table,
    owner_id: &str,
    now_ms: i64,
    args: &ManageNotificationRuleArgs,
    target_id: &mut String,
) -> Result<(), ToolError> {
    let notifications = ensure_subtable(root, "notifications")?;
    let rules_arr = notifications
        .entry("rules".to_owned())
        .or_insert_with(|| toml::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| ToolError::internal("notifications.rules is not an array"))?;
    match args.action.as_str() {
        "upsert_draft" => {
            upsert_notification_draft_in_table(rules_arr, owner_id, now_ms, args, target_id)
        }
        "publish" => publish_notification_rule_in_table(rules_arr, now_ms, target_id),
        "set_enabled" => set_notification_enabled_in_table(rules_arr, now_ms, args, target_id),
        "delete" => {
            let before = rules_arr.len();
            rules_arr
                .retain(|v| v.get("id").and_then(toml::Value::as_str) != Some(target_id.as_str()));
            if rules_arr.len() == before {
                return Err(structured_field_error(
                    "rule_id",
                    "notification rule not found",
                ));
            }
            Ok(())
        }
        other => Err(structured_field_error(
            "action",
            &format!(
                "unsupported action '{other}'. Expected list, upsert_draft, publish, set_enabled, or delete"
            ),
        )),
    }
}

fn upsert_notification_draft_in_table(
    rules_arr: &mut Vec<toml::Value>,
    owner_id: &str,
    now_ms: i64,
    args: &ManageNotificationRuleArgs,
    target_id: &mut String,
) -> Result<(), ToolError> {
    let mut rule = args
        .rule
        .clone()
        .ok_or_else(|| structured_field_error("rule", "upsert_draft requires rule object"))?;
    if target_id.trim().is_empty() {
        *target_id = if rule.id.trim().is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            rule.id.clone()
        };
    }
    if let Some(existing) = find_rule_mut(rules_arr, target_id) {
        let current_draft_rev = existing
            .get("draft_revision")
            .and_then(toml::Value::as_integer)
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(0);
        if let Some(expected) = args.expected_revision
            && current_draft_rev != expected
        {
            return Err(structured_field_error(
                "expected_revision",
                &format!(
                    "notification rule draft_revision conflict: expected {expected}, current is {current_draft_rev}"
                ),
            ));
        }
        let next_draft_rev = current_draft_rev.saturating_add(1);
        let persisted_owner = existing
            .get("owner_id")
            .and_then(toml::Value::as_str)
            .unwrap_or(owner_id)
            .to_owned();
        rule.id.clone_from(target_id);
        rule.owner_id = persisted_owner;
        rule.revision = next_draft_rev;
        let encoded_rule = toml::Value::try_from(&rule).map_err(|error| {
            structured_field_error("rule", &format!("invalid notification rule: {error}"))
        })?;
        existing.insert("draft".to_owned(), encoded_rule);
        existing.insert(
            "draft_revision".to_owned(),
            toml::Value::Integer(i64::try_from(next_draft_rev).unwrap_or(i64::MAX)),
        );
        existing.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
    } else {
        rule.id.clone_from(target_id);
        rule.owner_id = owner_id.to_owned();
        rule.revision = 1;
        let encoded_rule = toml::Value::try_from(&rule).map_err(|error| {
            structured_field_error("rule", &format!("invalid notification rule: {error}"))
        })?;
        let mut entry = toml::Table::new();
        entry.insert("id".to_owned(), toml::Value::String(target_id.clone()));
        entry.insert(
            "owner_id".to_owned(),
            toml::Value::String(owner_id.to_owned()),
        );
        entry.insert("active_revision".to_owned(), toml::Value::Integer(0));
        entry.insert("draft".to_owned(), encoded_rule);
        entry.insert("draft_revision".to_owned(), toml::Value::Integer(1));
        entry.insert("created_at_ms".to_owned(), toml::Value::Integer(now_ms));
        entry.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
        rules_arr.push(toml::Value::Table(entry));
    }
    Ok(())
}

fn publish_notification_rule_in_table(
    rules_arr: &mut [toml::Value],
    now_ms: i64,
    target_id: &str,
) -> Result<(), ToolError> {
    let existing = find_rule_mut(rules_arr, target_id)
        .ok_or_else(|| structured_field_error("rule_id", "notification rule not found"))?;
    let mut active = existing
        .get("draft")
        .cloned()
        .ok_or_else(|| structured_field_error("rule_id", "rule has no draft"))?;
    let next_active_rev = existing
        .get("active_revision")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0)
        .saturating_add(1);
    if let Some(tbl) = active.as_table_mut() {
        tbl.insert("revision".to_owned(), toml::Value::Integer(next_active_rev));
    }
    existing.insert("active".to_owned(), active);
    existing.insert(
        "active_revision".to_owned(),
        toml::Value::Integer(next_active_rev),
    );
    existing.insert("updated_at_ms".to_owned(), toml::Value::Integer(now_ms));
    Ok(())
}

fn set_notification_enabled_in_table(
    rules_arr: &mut [toml::Value],
    now_ms: i64,
    args: &ManageNotificationRuleArgs,
    target_id: &str,
) -> Result<(), ToolError> {
    let enabled = args
        .enabled
        .ok_or_else(|| structured_field_error("enabled", "set_enabled requires enabled boolean"))?;
    let existing = find_rule_mut(rules_arr, target_id)
        .ok_or_else(|| structured_field_error("rule_id", "notification rule not found"))?;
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
    Ok(())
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
        let dest = action.destination.as_str();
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

/// Configures `[event_forwarder.mqtt]` with `{secret:KEY}` password validation and live reload.
pub(super) fn tool_manage_mqtt_forwarder(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManageMqttForwarderArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_mqtt_forwarder params: {error}"))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    let (saved, next_rev) = commit_config_table_update(
        ctx,
        &args.expected_configuration_revision,
        |root, path, _| apply_mqtt_forwarder_patch(root, path, &args),
    )?;
    let sections = BTreeSet::from(["event_forwarder"]);
    let restart_required = activate_live_sections(ctx, config_path, &saved, &sections);
    ctx.audit("mcp_manage_mqtt_forwarder", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "enabled": saved.event_forwarder.mqtt.enabled,
        "broker_url": saved.event_forwarder.mqtt.broker_url,
        "revision": saved.event_forwarder.mqtt.revision,
        "restart_required": restart_required,
    })))
}

fn apply_mqtt_forwarder_patch(
    root: &mut toml::Table,
    path: &Path,
    args: &ManageMqttForwarderArgs,
) -> Result<(), ToolError> {
    if let Some(password) = args.password.as_deref() {
        validate_secret_reference_exists(path, password, "event_forwarder.mqtt.password")?;
    }
    let ef = ensure_subtable(root, "event_forwarder")?;
    let mut mqtt: crate::event_forwarder::config::MqttForwarderConfig = ef
        .get("mqtt")
        .cloned()
        .map(toml::Value::try_into)
        .transpose()
        .map_err(|error| ToolError::internal(format!("failed to decode MQTT config: {error}")))?
        .unwrap_or_default();
    apply_mqtt_fields(&mut mqtt, args);
    mqtt.revision = mqtt.revision.saturating_add(1);
    mqtt.validate()
        .map_err(|error| structured_field_error("event_forwarder.mqtt", &error.to_string()))?;
    let encoded = toml::Value::try_from(&mqtt).map_err(|error| {
        ToolError::internal(format!("failed to serialize MQTT config: {error}"))
    })?;
    ef.insert("mqtt".to_owned(), encoded);
    Ok(())
}

fn apply_mqtt_fields(
    mqtt: &mut crate::event_forwarder::config::MqttForwarderConfig,
    args: &ManageMqttForwarderArgs,
) {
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

/// Configures `[privacy]` default and per-camera recurring schedules and reloads live policy.
pub(super) fn tool_manage_privacy(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ManagePrivacyArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_privacy params: {error}"))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    let (saved, next_rev) =
        commit_config_table_update(ctx, &args.expected_configuration_revision, |root, _, _| {
            let mut privacy: config::PrivacyConfig = decode_section(root, "privacy")?;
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
    let sections = BTreeSet::from(["privacy"]);
    let restart_required = activate_live_sections(ctx, config_path, &saved, &sections);
    ctx.audit("mcp_manage_privacy", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "privacy": saved.privacy,
        "restart_required": restart_required,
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

/// Manages `[peek_layouts]` shared and per-user dashboard layouts.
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
    match args.action.as_str() {
        "get" => {
            ctx.require_admin()?;
            let (root, _, rev, _) = load_config_table_and_revisions(config_path)?;
            let layouts = root
                .get("peek_layouts")
                .cloned()
                .and_then(|v| serde_json::to_value(v).ok())
                .unwrap_or_else(|| json!({}));
            ctx.audit("mcp_manage_peek_layouts", Some("get"), "success");
            Ok(ToolCallResult::json(json!({
                "configuration_revision": rev,
                "peek_layouts": layouts,
            })))
        }
        "replace" => {
            ctx.require_write()?;
            let expected = args
                .expected_configuration_revision
                .as_deref()
                .ok_or_else(|| {
                    structured_field_error(
                        "expected_configuration_revision",
                        "replace requires expected_configuration_revision",
                    )
                })?;
            let raw = args.peek_layouts.ok_or_else(|| {
                structured_field_error("peek_layouts", "replace requires peek_layouts object")
            })?;
            let encoded: toml::Value = serde_json::from_value(raw).map_err(|error| {
                structured_field_error("peek_layouts", &format!("invalid layout document: {error}"))
            })?;
            let (_, next_rev) = commit_config_table_update(ctx, expected, |root, _, _| {
                root.insert("peek_layouts".to_owned(), encoded.clone());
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
        other => Err(structured_field_error(
            "action",
            &format!("unsupported action '{other}'. Expected get or replace"),
        )),
    }
}

#[derive(Debug, Default, Deserialize)]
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
        let (root, _, rev, _) = load_config_table_and_revisions(config_path)?;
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
    let expected = args
        .expected_configuration_revision
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            structured_field_error(
                "expected_configuration_revision",
                "expected_configuration_revision is required for template mutations",
            )
        })?;
    let command = build_template_command(&args, expected)?;
    let result = configuration::dispatch_as(
        ctx.state,
        SessionId::from_u64(0),
        &ctx.identity.principal,
        command,
    )
    .map_err(ToolError::from_control)?;
    let (_, _, next_rev, _) = load_config_table_and_revisions(config_path)?;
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

fn build_template_command(
    args: &ManageConfigurationTemplateArgs,
    expected_revision: &str,
) -> Result<proto::ConfigurationCommand, ToolError> {
    let action = match args.action.as_str() {
        "create" => {
            proto::configuration_command::Action::SaveTemplate(proto::SaveConfigurationTemplate {
                expected_configuration_revision: expected_revision.to_owned(),
                template: Some(proto::ConfigurationTemplate {
                    template_id: String::new(),
                    version: 0,
                    name: args.name.clone().unwrap_or_default(),
                    description: args.description.clone().unwrap_or_default(),
                    values: Some(build_template_values(args)?),
                    created_at_ms: 0,
                    updated_at_ms: 0,
                }),
                expected_template_version: None,
            })
        }
        "update" => {
            proto::configuration_command::Action::SaveTemplate(proto::SaveConfigurationTemplate {
                expected_configuration_revision: expected_revision.to_owned(),
                template: Some(proto::ConfigurationTemplate {
                    template_id: args.template_id.clone().unwrap_or_default(),
                    version: 0,
                    name: args.name.clone().unwrap_or_default(),
                    description: args.description.clone().unwrap_or_default(),
                    values: Some(build_template_values(args)?),
                    created_at_ms: 0,
                    updated_at_ms: 0,
                }),
                expected_template_version: args.expected_revision,
            })
        }
        "delete" => proto::configuration_command::Action::DeleteTemplate(
            proto::DeleteConfigurationTemplate {
                template_id: args.template_id.clone().unwrap_or_default(),
                expected_configuration_revision: expected_revision.to_owned(),
            },
        ),
        other => {
            return Err(structured_field_error(
                "action",
                &format!("unsupported action '{other}'. Expected list, create, update, or delete"),
            ));
        }
    };
    Ok(proto::ConfigurationCommand {
        action: Some(action),
    })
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
    server: Option<ServerSettingsPatch>,
    #[serde(default)]
    webrtc: Option<WebRtcSettingsPatch>,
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
    remote_relay: Option<RemoteRelaySafePatch>,
    #[serde(default)]
    sharing: Option<SharingPatch>,
    #[serde(default)]
    updates: Option<UpdatesPatch>,
    #[serde(default)]
    usage_reporting: Option<UsageReportingPatch>,
    #[serde(default)]
    access: Option<AccessPolicyPatch>,
    #[serde(default)]
    mcp: Option<McpNonPrivilegePatch>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerSettingsPatch {
    site_timezone: Option<String>,
    #[serde(default)]
    clear_site_timezone: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WebRtcSettingsPatch {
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
    #[serde(default)]
    clear_timezone: bool,
    week_start: Option<crate::storage::analytics::WeekStart>,
    max_rollup_rows: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatteryWakePatch {
    enabled: Option<bool>,
    register_port: Option<u16>,
    middleman_port: Option<u16>,
    heartbeat_secs: Option<u64>,
    stale_after_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CloudNotificationsBooleansPatch {
    enabled: Option<bool>,
    image_previews_enabled: Option<bool>,
    encrypted_details_enabled: Option<bool>,
    encrypted_snapshots_enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectCardPatch {
    allowed_origins: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LoggingPatch {
    service: Option<ServiceLogDestination>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct OperationalEventsPatch {
    outage_hold_down_secs: Option<u64>,
    warning_hold_down_secs: Option<u64>,
    recovery_debounce_secs: Option<u64>,
    record_short_flaps: Option<bool>,
    cameras: Option<BTreeMap<String, OperationalEventOverride>>,
    #[serde(default)]
    clear_cameras: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteRelaySafePatch {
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
struct AccessPolicyPatch {
    local_networks: Option<Vec<IpNet>>,
    trusted_proxies: Option<Vec<IpNet>>,
    require_secure_remote: Option<bool>,
    session_idle_timeout_secs: Option<u64>,
    session_absolute_timeout_secs: Option<u64>,
    max_sessions_per_principal: Option<u32>,
    max_sessions_per_address: Option<u32>,
    failed_authentication_limit: Option<u32>,
    failed_authentication_window_secs: Option<u64>,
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
    max_debug_capture_bytes: Option<usize>,
    max_debug_storage_bytes: Option<u64>,
}

/// Updates non-secret system sections and activates live-reloadable subsystems immediately.
pub(super) fn tool_update_system_settings(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: UpdateSystemSettingsArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid update_system_settings params: {error}"))
    })?;
    if args.access.is_some() {
        forbid_bearer_access_mutation(ctx)?;
    }
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    let mut updated_sections: Vec<&'static str> = Vec::new();
    let mut restart_required = false;

    let (saved, next_rev) =
        commit_config_table_update(ctx, &args.expected_configuration_revision, |root, _, _| {
            apply_all_system_patches(root, &args, &mut updated_sections, &mut restart_required)
        })?;
    let live_set: BTreeSet<&str> = updated_sections.iter().copied().collect();
    let live_needs_restart = activate_live_sections(ctx, config_path, &saved, &live_set);
    restart_required |= live_needs_restart;
    ctx.audit("mcp_update_system_settings", None, "success");
    Ok(ToolCallResult::json(json!({
        "configuration_revision": next_rev,
        "updated_sections": updated_sections,
        "restart_required": restart_required,
    })))
}

fn apply_all_system_patches(
    root: &mut toml::Table,
    args: &UpdateSystemSettingsArgs,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    patch_server(root, args.server.as_ref(), updated, restart_required)?;
    patch_webrtc(root, args.webrtc.as_ref(), updated, restart_required)?;
    patch_analytics(root, args.analytics.as_ref(), updated, restart_required)?;
    patch_battery_wake(root, args.battery_wake.as_ref(), updated, restart_required)?;
    patch_cloud_notifications(root, args.cloud_notifications.as_ref(), updated)?;
    patch_direct_card(root, args.direct_card.as_ref(), updated)?;
    patch_logging(root, args.logging.as_ref(), updated, restart_required)?;
    patch_operational_events(
        root,
        args.operational_events.as_ref(),
        updated,
        restart_required,
    )?;
    patch_remote_relay(root, args.remote_relay.as_ref(), updated, restart_required)?;
    patch_sharing(root, args.sharing.as_ref(), updated)?;
    patch_updates(root, args.updates.as_ref(), updated)?;
    patch_usage_reporting(root, args.usage_reporting.as_ref(), updated)?;
    patch_access(root, args.access.as_ref(), updated, restart_required)?;
    patch_mcp_limits(root, args.mcp.as_ref(), updated)?;
    if updated.is_empty() {
        return Err(ToolError::invalid_params(
            "update_system_settings requires at least one section to update",
        ));
    }
    Ok(())
}

fn patch_server(
    root: &mut toml::Table,
    patch: Option<&ServerSettingsPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::ServerConfig = decode_section(root, "server")?;
    if patch.clear_site_timezone {
        cfg.site_timezone = None;
    } else if let Some(tz) = patch.site_timezone.clone() {
        cfg.site_timezone = Some(tz);
    }
    cfg.validate()
        .map_err(|e| structured_field_error("server", &e.to_string()))?;
    write_section(root, "server", &cfg)?;
    updated.push("server");
    *restart_required = true;
    Ok(())
}

fn patch_webrtc(
    root: &mut toml::Table,
    patch: Option<&WebRtcSettingsPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::WebRtcConfig = decode_section(root, "webrtc")?;
    if let Some(p) = patch.udp_port {
        cfg.udp_port = p;
    }
    if let Some(m) = patch.nat_mapping {
        cfg.nat_mapping = m;
    }
    if patch.clear_public_ip {
        cfg.public_ip = None;
    } else if let Some(ip) = patch.public_ip {
        cfg.public_ip = Some(ip);
    }
    cfg.validate()
        .map_err(|e| structured_field_error("webrtc", &e.to_string()))?;
    write_section(root, "webrtc", &cfg)?;
    updated.push("webrtc");
    *restart_required = true;
    Ok(())
}

fn patch_analytics(
    root: &mut toml::Table,
    patch: Option<&AnalyticsPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::AnalyticsConfig = decode_section(root, "analytics")?;
    if let Some(v) = patch.enabled {
        cfg.enabled = v;
    }
    if patch.clear_timezone {
        cfg.timezone = "UTC".to_owned();
    } else if let Some(v) = patch.timezone.clone() {
        cfg.timezone = v;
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
    Ok(())
}

fn patch_battery_wake(
    root: &mut toml::Table,
    patch: Option<&BatteryWakePatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::BatteryWakeConfig = decode_section(root, "battery_wake")?;
    if let Some(v) = patch.enabled {
        cfg.enabled = v;
    }
    if let Some(v) = patch.register_port {
        cfg.register_port = v;
    }
    if let Some(v) = patch.middleman_port {
        cfg.middleman_port = v;
    }
    if let Some(v) = patch.heartbeat_secs {
        cfg.heartbeat_secs = v;
    }
    if let Some(v) = patch.stale_after_secs {
        cfg.stale_after_secs = v;
    }
    cfg.validate()
        .map_err(|e| structured_field_error("battery_wake", &e.to_string()))?;
    write_section(root, "battery_wake", &cfg)?;
    updated.push("battery_wake");
    *restart_required = true;
    Ok(())
}

fn patch_cloud_notifications(
    root: &mut toml::Table,
    patch: Option<&CloudNotificationsBooleansPatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let tbl = ensure_subtable(root, "cloud_notifications")?;
    if let Some(v) = patch.enabled {
        tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
        if !v {
            tbl.insert(
                "encrypted_details_enabled".to_owned(),
                toml::Value::Boolean(false),
            );
            tbl.insert(
                "encrypted_snapshots_enabled".to_owned(),
                toml::Value::Boolean(false),
            );
            tbl.insert(
                "image_previews_enabled".to_owned(),
                toml::Value::Boolean(false),
            );
        }
    }
    if let Some(v) = patch.image_previews_enabled {
        tbl.insert("image_previews_enabled".to_owned(), toml::Value::Boolean(v));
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
    let next_rev = tbl
        .get("revision")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0)
        .saturating_add(1);
    tbl.insert("revision".to_owned(), toml::Value::Integer(next_rev));
    updated.push("cloud_notifications");
    Ok(())
}

fn patch_direct_card(
    root: &mut toml::Table,
    patch: Option<&DirectCardPatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::DirectCardConfig = decode_section(root, "direct_card")?;
    if let Some(origins) = patch.allowed_origins.clone() {
        cfg.allowed_origins = origins;
    }
    cfg.validate()
        .map_err(|e| structured_field_error("direct_card", &e.to_string()))?;
    write_section(root, "direct_card", &cfg)?;
    updated.push("direct_card");
    Ok(())
}

fn patch_logging(
    root: &mut toml::Table,
    patch: Option<&LoggingPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::LoggingConfig = decode_section(root, "logging")?;
    if let Some(service) = patch.service {
        cfg.service = service;
    }
    write_section(root, "logging", &cfg)?;
    updated.push("logging");
    *restart_required = true;
    Ok(())
}

fn patch_operational_events(
    root: &mut toml::Table,
    patch: Option<&OperationalEventsPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::OperationalEventsConfig = decode_section(root, "operational_events")?;
    if let Some(v) = patch.outage_hold_down_secs {
        cfg.outage_hold_down_secs = v;
    }
    if let Some(v) = patch.warning_hold_down_secs {
        cfg.warning_hold_down_secs = v;
    }
    if let Some(v) = patch.recovery_debounce_secs {
        cfg.recovery_debounce_secs = v;
    }
    if let Some(v) = patch.record_short_flaps {
        cfg.record_short_flaps = v;
    }
    for cam in &patch.clear_cameras {
        cfg.cameras.remove(cam);
    }
    if let Some(cameras) = patch.cameras.clone() {
        for (cam, ov) in cameras {
            cfg.cameras.insert(cam, ov);
        }
    }
    write_section(root, "operational_events", &cfg)?;
    updated.push("operational_events");
    *restart_required = true;
    Ok(())
}

fn patch_remote_relay(
    root: &mut toml::Table,
    patch: Option<&RemoteRelaySafePatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let tbl = ensure_subtable(root, "remote_relay")?;
    if let Some(v) = patch.enabled {
        tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
    }
    if let Some(secs) = patch.keepalive_secs {
        if !(REMOTE_RELAY_MIN_KEEPALIVE_SECS..=REMOTE_RELAY_MAX_KEEPALIVE_SECS).contains(&secs) {
            return Err(structured_field_error(
                "remote_relay.keepalive_secs",
                &format!(
                    "keepalive_secs must be between {REMOTE_RELAY_MIN_KEEPALIVE_SECS} and {REMOTE_RELAY_MAX_KEEPALIVE_SECS}"
                ),
            ));
        }
        tbl.insert(
            "keepalive_secs".to_owned(),
            toml::Value::Integer(i64::try_from(secs).unwrap_or(45)),
        );
    }
    let next_rev = tbl
        .get("revision")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0)
        .saturating_add(1);
    tbl.insert("revision".to_owned(), toml::Value::Integer(next_rev));
    updated.push("remote_relay");
    *restart_required = true;
    Ok(())
}

fn patch_sharing(
    root: &mut toml::Table,
    patch: Option<&SharingPatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let tbl = ensure_subtable(root, "sharing")?;
    if let Some(v) = patch.enabled {
        tbl.insert("enabled".to_owned(), toml::Value::Boolean(v));
    }
    if patch.clear_public_origin {
        tbl.remove("public_origin");
    } else if let Some(origin) = patch.public_origin.clone() {
        tbl.insert("public_origin".to_owned(), toml::Value::String(origin));
    }
    let next_rev = tbl
        .get("revision")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0)
        .saturating_add(1);
    tbl.insert("revision".to_owned(), toml::Value::Integer(next_rev));
    updated.push("sharing");
    Ok(())
}

fn patch_updates(
    root: &mut toml::Table,
    patch: Option<&UpdatesPatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::UpdatesConfig = decode_section(root, "updates")?;
    if patch.clear_channel {
        cfg.channel = None;
    } else if let Some(ch) = patch.channel {
        cfg.channel = Some(ch);
    }
    if let Some(mode) = patch.mode {
        cfg.mode = mode;
    }
    write_section(root, "updates", &cfg)?;
    updated.push("updates");
    Ok(())
}

fn patch_usage_reporting(
    root: &mut toml::Table,
    patch: Option<&UsageReportingPatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: crate::config::usage_reporting::UsageReportingConfig =
        decode_section(root, "usage_reporting")?;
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
    write_section(root, "usage_reporting", &cfg)?;
    updated.push("usage_reporting");
    Ok(())
}

fn patch_access(
    root: &mut toml::Table,
    patch: Option<&AccessPolicyPatch>,
    updated: &mut Vec<&'static str>,
    restart_required: &mut bool,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: config::AccessConfig = decode_section(root, "access")?;
    if let Some(v) = patch.local_networks.clone() {
        cfg.local_networks = v;
    }
    if let Some(v) = patch.trusted_proxies.clone() {
        cfg.trusted_proxies = v;
    }
    if let Some(v) = patch.require_secure_remote {
        cfg.require_secure_remote = v;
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
    if let Some(v) = patch.failed_authentication_limit {
        cfg.failed_authentication_limit = v;
    }
    if let Some(v) = patch.failed_authentication_window_secs {
        cfg.failed_authentication_window_secs = v;
    }
    cfg.validate()
        .map_err(|e| structured_field_error("access", &e.to_string()))?;
    write_section(root, "access", &cfg)?;
    updated.push("access");
    *restart_required = true;
    Ok(())
}

fn patch_mcp_limits(
    root: &mut toml::Table,
    patch: Option<&McpNonPrivilegePatch>,
    updated: &mut Vec<&'static str>,
) -> Result<(), ToolError> {
    let Some(patch) = patch else { return Ok(()) };
    let mut cfg: crate::config::mcp::McpConfig = decode_section(root, "mcp")?;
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
    Ok(())
}

fn ensure_subtable<'a>(
    root: &'a mut toml::Table,
    key: &str,
) -> Result<&'a mut toml::Table, ToolError> {
    root.entry(key.to_owned())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| ToolError::internal(format!("[{key}] is not a TOML table")))
}

fn decode_section<T: serde::de::DeserializeOwned + Default>(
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
