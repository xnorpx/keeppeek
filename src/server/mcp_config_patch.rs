//! Generic dry-run `plan_config_patch` and revision-guarded `apply_config_patch` MCP tools.
//!
//! Accepts RFC 6902 JSON Patch operations or RFC 7396 JSON Merge Patch documents targeting
//! `config.toml`, enforces `MCP_PROTECTED_FIELDS` and `{secret:KEY}` policies, validates through
//! the real `Config` deserializer, and commits atomically on compare-and-set revision match.

use super::{
    configuration_revision,
    mcp::{McpContext, ToolError, validate_rtsp_url_secret_policy},
    mcp_config_policy::{
        is_protected_config_path, is_rtsp_url_config_path, is_secret_bearing_config_path,
        load_config_table_and_revision, structured_field_error, validate_access_anti_lockout,
        validate_secret_reference_exists, validate_tapo_mcp_config,
    },
    unix_time_ms,
};
use crate::{config, mcp::protocol::ToolCallResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::Mutex,
    time::Duration,
};

const MAX_CONFIG_PATCH_PLANS: usize = 64;
const MAX_PATCH_OPERATIONS: usize = 128;
const MAX_DIFF_ENTRIES: usize = 256;
const CONFIG_PATCH_PLAN_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
struct StoredConfigPatchPlan {
    plan_id: String,
    expected_revision: String,
    candidate_table: toml::Table,
    changed_paths: Vec<String>,
    restart_required: bool,
    expires_at_ms: i64,
}

/// Bounded in-memory registry of pending `plan_config_patch` dry-run plans.
#[derive(Default)]
pub(super) struct ConfigPatchPlanRegistry {
    plans: Mutex<HashMap<String, StoredConfigPatchPlan>>,
}

impl ConfigPatchPlanRegistry {
    fn insert(&self, plan: StoredConfigPatchPlan) {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let mut guard = self
            .plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, entry| entry.expires_at_ms > now_ms);
        if guard.len() >= MAX_CONFIG_PATCH_PLANS
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at_ms)
                .map(|(id, _)| id.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(plan.plan_id.clone(), plan);
    }

    fn take(&self, plan_id: &str) -> Option<StoredConfigPatchPlan> {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let mut guard = self
            .plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|id, entry| id == plan_id || entry.expires_at_ms > now_ms);
        guard.remove(plan_id)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanConfigPatchArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    operations: Option<Vec<JsonPatchOperation>>,
    #[serde(default)]
    merge_patch: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPatchOperation {
    op: String,
    path: String,
    #[serde(default)]
    value: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyConfigPatchArgs {
    plan_id: String,
    expected_configuration_revision: String,
}

#[derive(Debug, Serialize)]
struct DiffEntry {
    path: String,
    before: Value,
    after: Value,
}

/// Validates a dry-run JSON Patch or Merge Patch against `config.toml` and returns a `plan_id`.
pub(super) fn tool_plan_config_patch(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_admin()?;
    let args: PlanConfigPatchArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid plan_config_patch params: {error}"))
    })?;
    let expected = args.expected_configuration_revision.trim();
    if expected.is_empty() {
        return Err(ToolError::invalid_params(
            "plan_config_patch requires expected_configuration_revision",
        ));
    }
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    let (current_table, secrets, current_rev) = load_config_table_and_revision(config_path)?;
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

    let before_json = serde_json::to_value(&current_table).map_err(|error| {
        ToolError::internal(format!("failed to convert config.toml to JSON: {error}"))
    })?;
    let mut after_json = before_json.clone();
    let mut touched_paths = BTreeSet::new();

    match (args.operations, args.merge_patch) {
        (Some(ops), None) => {
            if ops.is_empty() || ops.len() > MAX_PATCH_OPERATIONS {
                return Err(ToolError::invalid_params(format!(
                    "operations must contain between 1 and {MAX_PATCH_OPERATIONS} entries"
                )));
            }
            for op in ops {
                apply_rfc6902_op(&mut after_json, op, &mut touched_paths)?;
            }
        }
        (None, Some(merge)) => {
            if !merge.is_object() {
                return Err(ToolError::invalid_params(
                    "merge_patch must be a JSON object",
                ));
            }
            apply_merge_patch(&mut after_json, &merge, "", &mut touched_paths)?;
        }
        _ => {
            return Err(ToolError::invalid_params(
                "plan_config_patch requires exactly one of operations or merge_patch",
            ));
        }
    }

    let mut diffs = Vec::new();
    collect_json_diffs(&before_json, &after_json, "", &mut diffs);
    let mut checked_paths = touched_paths.clone();
    for diff in &diffs {
        // Recursively inspect both old and new subtrees so removing or replacing a parent
        // section (e.g. `remove /mcp` or `remove /storage`) can never drop protected child keys.
        record_nested_paths(&diff.path, &diff.before, &mut checked_paths)?;
        record_nested_paths(&diff.path, &diff.after, &mut checked_paths)?;
    }
    for path in &checked_paths {
        enforce_path_security_and_secrets(config_path, path, &after_json)?;
    }
    let candidate_table = json_to_toml_table(&after_json)?;
    let validated = config::validate_config_table(&candidate_table, &secrets).map_err(|error| {
        let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
        ToolError::invalid_params(format!(
            "patched configuration failed validation: {}",
            redactor.redact_str(&error.to_string())
        ))
    })?;
    validate_access_anti_lockout(&validated.access)?;
    validate_patched_tapo_sections(config_path, &candidate_table, &touched_paths)?;
    validate_patched_notification_rules(config_path, &candidate_table, &touched_paths)?;

    let changed_paths: Vec<String> = diffs.iter().map(|d| d.path.clone()).collect();
    let restart_required = patch_requires_restart(&changed_paths);
    let candidate_revision = configuration_revision(&validated);
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let expires_at_ms =
        now_ms.saturating_add(i64::try_from(CONFIG_PATCH_PLAN_TTL.as_millis()).unwrap_or(600_000));
    let plan_id = format!("cfgpatch-{}", uuid::Uuid::new_v4());

    ctx.state
        .mcp
        .config_patch_plans
        .insert(StoredConfigPatchPlan {
            plan_id: plan_id.clone(),
            expected_revision: current_rev.clone(),
            candidate_table,
            changed_paths: changed_paths.clone(),
            restart_required,
            expires_at_ms,
        });
    ctx.audit("mcp_plan_config_patch", Some(&plan_id), "success");
    Ok(ToolCallResult::json(json!({
        "plan_id": plan_id,
        "expected_configuration_revision": current_rev,
        "candidate_configuration_revision": candidate_revision,
        "changed_paths": changed_paths,
        "diff": diffs,
        "restart_required": restart_required,
        "expires_at_ms": expires_at_ms,
    })))
}

/// Atomically applies a previously planned `plan_config_patch` if the revision still matches.
pub(super) fn tool_apply_config_patch(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let args: ApplyConfigPatchArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid apply_config_patch params: {error}"))
    })?;
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal("configuration path is unavailable"));
    };
    let Some(plan) = ctx.state.mcp.config_patch_plans.take(args.plan_id.trim()) else {
        return Err(ToolError::invalid_params(
            "config patch plan_id was not found or expired",
        ));
    };
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    if plan.expires_at_ms <= now_ms {
        return Err(ToolError::invalid_params(
            "config patch plan_id has expired",
        ));
    }
    let expected = args.expected_configuration_revision.trim();
    if expected != plan.expected_revision
        && super::configuration::current_snapshot_revision(ctx.state).as_deref() != Some(expected)
    {
        return Err(ToolError::invalid_params(
            "expected_configuration_revision does not match the planned revision",
        ));
    }

    let _guard = ctx
        .state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_, secrets, current_rev) = load_config_table_and_revision(config_path)?;
    if !super::mcp_config_policy::revision_matches_current(ctx.state, expected, &current_rev)
        || plan.expected_revision != current_rev
    {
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
    let validated =
        config::validate_config_table(&plan.candidate_table, &secrets).map_err(|error| {
            let redactor = crate::mcp::redaction::SecretRedactor::new(&secrets, [], None);
            ToolError::invalid_params(format!(
                "configuration validation failed on apply: {}",
                redactor.redact_str(&error.to_string())
            ))
        })?;
    validate_access_anti_lockout(&validated.access)?;
    let serialized = toml::to_string_pretty(&plan.candidate_table).map_err(|error| {
        ToolError::internal(format!("failed to serialize config.toml: {error}"))
    })?;
    config::write_private_file_atomically(config_path, serialized.as_bytes()).map_err(|error| {
        ToolError::internal(format!("failed to persist config.toml atomically: {error}"))
    })?;
    ctx.state.mcp.refresh_secrets(config_path, secrets);
    if plan.changed_paths.iter().any(|p| p.starts_with("privacy"))
        && ctx
            .state
            .reload_privacy_from_configuration(&validated.source)
            .is_ok()
    {
        ctx.state.enforce_privacy_transitions();
    }
    if plan.changed_paths.iter().any(|p| p.starts_with("storage")) {
        super::sync_catalog_volume_limits(ctx.state, validated.storage.named_volumes.as_ref());
    }
    let next_revision = configuration_revision(&validated);
    ctx.audit("mcp_apply_config_patch", Some(&plan.plan_id), "success");
    Ok(ToolCallResult::json(json!({
        "applied": true,
        "plan_id": plan.plan_id,
        "configuration_revision": next_revision,
        "changed_paths": plan.changed_paths,
        "restart_required": plan.restart_required,
    })))
}

fn parse_json_pointer(pointer: &str) -> Result<Vec<String>, ToolError> {
    if !pointer.starts_with('/') {
        return Err(structured_field_error(
            "path",
            "JSON Pointer path must start with '/'",
        ));
    }
    let segments = pointer[1..]
        .split('/')
        .map(|seg| seg.replace("~1", "/").replace("~0", "~"))
        .collect::<Vec<_>>();
    if segments.iter().any(String::is_empty) {
        return Err(structured_field_error(
            "path",
            "JSON Pointer path must not contain empty segments",
        ));
    }
    Ok(segments)
}

fn apply_rfc6902_op(
    root: &mut Value,
    op: JsonPatchOperation,
    touched: &mut BTreeSet<String>,
) -> Result<(), ToolError> {
    let segments = parse_json_pointer(&op.path)?;
    let dot_path = segments.join(".");
    check_not_protected(&dot_path)?;
    touched.insert(dot_path.clone());

    let (parent_segs, leaf) = segments.split_at(segments.len() - 1);
    let leaf_key = &leaf[0];
    let create_missing = op.op == "add";
    let parent = navigate_mut(root, parent_segs, create_missing)?;

    match op.op.as_str() {
        "add" | "replace" => {
            let val = op.value.ok_or_else(|| {
                structured_field_error(&dot_path, "add/replace operation requires a value")
            })?;
            if is_clear_sentinel(&val) {
                remove_key_or_index(parent, leaf_key, &dot_path)?;
                return Ok(());
            }
            record_nested_paths(&dot_path, &val, touched)?;
            match parent {
                Value::Object(map) => {
                    if op.op == "replace" && !map.contains_key(leaf_key) {
                        return Err(structured_field_error(
                            &dot_path,
                            "replace target does not exist",
                        ));
                    }
                    map.insert(leaf_key.clone(), val);
                }
                Value::Array(arr) => {
                    if leaf_key == "-" && op.op == "add" {
                        arr.push(val);
                    } else {
                        let idx: usize = leaf_key.parse().map_err(|_| {
                            structured_field_error(&dot_path, "invalid array index")
                        })?;
                        if op.op == "add" {
                            if idx > arr.len() {
                                return Err(structured_field_error(
                                    &dot_path,
                                    "array index out of bounds",
                                ));
                            }
                            arr.insert(idx, val);
                        } else {
                            let slot = arr.get_mut(idx).ok_or_else(|| {
                                structured_field_error(&dot_path, "array index out of bounds")
                            })?;
                            *slot = val;
                        }
                    }
                }
                _ => {
                    return Err(structured_field_error(
                        &dot_path,
                        "parent container is not an object or array",
                    ));
                }
            }
        }
        "remove" => {
            remove_key_or_index(parent, leaf_key, &dot_path)?;
        }
        other => {
            return Err(structured_field_error(
                "op",
                &format!("unsupported JSON Patch op '{other}'; expected add, replace, or remove"),
            ));
        }
    }
    Ok(())
}

fn remove_key_or_index(
    parent: &mut Value,
    leaf_key: &str,
    dot_path: &str,
) -> Result<(), ToolError> {
    match parent {
        Value::Object(map) => {
            map.remove(leaf_key);
            Ok(())
        }
        Value::Array(arr) => {
            let idx: usize = leaf_key
                .parse()
                .map_err(|_| structured_field_error(dot_path, "invalid array index"))?;
            if idx >= arr.len() {
                return Err(structured_field_error(
                    dot_path,
                    "array index out of bounds",
                ));
            }
            arr.remove(idx);
            Ok(())
        }
        _ => Err(structured_field_error(
            dot_path,
            "cannot remove from non-container parent",
        )),
    }
}

fn navigate_mut<'a>(
    mut cur: &'a mut Value,
    segments: &[String],
    create_missing: bool,
) -> Result<&'a mut Value, ToolError> {
    for seg in segments {
        match cur {
            Value::Object(map) => {
                if !map.contains_key(seg) {
                    if create_missing {
                        map.insert(seg.clone(), Value::Object(Map::new()));
                    } else {
                        return Err(structured_field_error(seg, "parent path does not exist"));
                    }
                }
                cur = map
                    .get_mut(seg)
                    .expect("inserted or existing key must be present");
            }
            Value::Array(arr) => {
                let idx: usize = seg
                    .parse()
                    .map_err(|_| structured_field_error(seg, "invalid array index in path"))?;
                cur = arr
                    .get_mut(idx)
                    .ok_or_else(|| structured_field_error(seg, "array index out of bounds"))?;
            }
            _ => {
                return Err(structured_field_error(
                    seg,
                    "cannot traverse through scalar value",
                ));
            }
        }
    }
    Ok(cur)
}

fn apply_merge_patch(
    target: &mut Value,
    patch: &Value,
    prefix: &str,
    touched: &mut BTreeSet<String>,
) -> Result<(), ToolError> {
    let Some(patch_obj) = patch.as_object() else {
        return Ok(());
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let target_obj = target
        .as_object_mut()
        .expect("target initialized as object");
    for (key, value) in patch_obj {
        let dot_path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        check_not_protected(&dot_path)?;
        touched.insert(dot_path.clone());
        if value.is_null() || is_clear_sentinel(value) {
            target_obj.remove(key);
        } else if value.is_object() {
            let entry = target_obj
                .entry(key.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            apply_merge_patch(entry, value, &dot_path, touched)?;
        } else {
            record_nested_paths(&dot_path, value, touched)?;
            target_obj.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn is_clear_sentinel(val: &Value) -> bool {
    val.as_object()
        .is_some_and(|map| map.len() == 1 && map.get("clear") == Some(&Value::Bool(true)))
}

fn check_not_protected(dot_path: &str) -> Result<(), ToolError> {
    if let Some(spec) = is_protected_config_path(dot_path) {
        return Err(structured_field_error(dot_path, spec.reason));
    }
    Ok(())
}

fn record_nested_paths(
    prefix: &str,
    value: &Value,
    touched: &mut BTreeSet<String>,
) -> Result<(), ToolError> {
    check_not_protected(prefix)?;
    touched.insert(prefix.to_owned());
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let child = format!("{prefix}.{k}");
                record_nested_paths(&child, v, touched)?;
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child = format!("{prefix}.{idx}");
                record_nested_paths(&child, item, touched)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn lookup_dot_path<'a>(root: &'a Value, dot_path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for seg in dot_path.split('.') {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn enforce_path_security_and_secrets(
    config_path: &Path,
    dot_path: &str,
    after_json: &Value,
) -> Result<(), ToolError> {
    check_not_protected(dot_path)?;
    let Some(val) = lookup_dot_path(after_json, dot_path) else {
        return Ok(());
    };
    if is_secret_bearing_config_path(dot_path) {
        if let Some(s) = val.as_str()
            && !s.trim().is_empty()
        {
            validate_secret_reference_exists(config_path, s, dot_path)?;
        }
    } else if is_rtsp_url_config_path(dot_path)
        && let Some(url) = val.as_str()
        && !url.trim().is_empty()
    {
        validate_rtsp_url_secret_policy(url, dot_path)?;
    }
    Ok(())
}

fn validate_patched_tapo_sections(
    config_path: &Path,
    candidate: &toml::Table,
    touched: &BTreeSet<String>,
) -> Result<(), ToolError> {
    for path in touched {
        let segs: Vec<&str> = path.split('.').collect();
        if segs.len() >= 3 && !config::is_reserved_section(segs[0]) && segs[2] == "tapo" {
            let Some(tapo_val) = candidate
                .get(segs[0])
                .and_then(toml::Value::as_table)
                .and_then(|ns| ns.get(segs[1]))
                .and_then(toml::Value::as_table)
                .and_then(|cam| cam.get("tapo"))
            else {
                continue;
            };
            let tapo: crate::cameras::tapo::TapoCameraConfig = tapo_val
                .clone()
                .try_into()
                .map_err(|error| structured_field_error(path, &error.to_string()))?;
            validate_tapo_mcp_config(config_path, &tapo)?;
        }
    }
    Ok(())
}

fn validate_patched_notification_rules(
    config_path: &Path,
    candidate: &toml::Table,
    touched: &BTreeSet<String>,
) -> Result<(), ToolError> {
    if !touched.iter().any(|p| p.starts_with("notifications")) {
        return Ok(());
    }
    let Some(rules) = candidate
        .get("notifications")
        .and_then(toml::Value::as_table)
        .and_then(|n| n.get("rules"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(());
    };
    for (rule_idx, entry) in rules.iter().enumerate() {
        let Some(tbl) = entry.as_table() else {
            continue;
        };
        for slot in ["draft", "active"] {
            let Some(actions) = tbl
                .get(slot)
                .and_then(toml::Value::as_table)
                .and_then(|s| s.get("actions"))
                .and_then(toml::Value::as_array)
            else {
                continue;
            };
            for (action_idx, action) in actions.iter().enumerate() {
                let Some(act_tbl) = action.as_table() else {
                    continue;
                };
                let channel = act_tbl
                    .get("channel")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default();
                let dest = act_tbl
                    .get("destination")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if !dest.is_empty() && !channel.eq_ignore_ascii_case("browser") {
                    validate_secret_reference_exists(
                        config_path,
                        dest,
                        &format!(
                            "notifications.rules.{rule_idx}.{slot}.actions.{action_idx}.destination"
                        ),
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn json_to_toml_table(value: &Value) -> Result<toml::Table, ToolError> {
    let Value::Object(map) = value else {
        return Err(ToolError::internal("config root must remain a JSON object"));
    };
    let mut table = toml::Table::new();
    for (k, v) in map {
        if let Some(converted) = json_to_toml_value(v, k)? {
            table.insert(k.clone(), converted);
        }
    }
    Ok(table)
}

fn json_to_toml_value(value: &Value, path: &str) -> Result<Option<toml::Value>, ToolError> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(toml::Value::Boolean(*b))),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Some(toml::Value::Integer(i)))
            } else if let Some(u) = n.as_u64() {
                let i = i64::try_from(u).map_err(|_| {
                    structured_field_error(path, "integer exceeds TOML signed 64-bit limit")
                })?;
                Ok(Some(toml::Value::Integer(i)))
            } else if let Some(f) = n.as_f64() {
                Ok(Some(toml::Value::Float(f)))
            } else {
                Err(structured_field_error(path, "unsupported JSON number"))
            }
        }
        Value::String(s) => Ok(Some(toml::Value::String(s.clone()))),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                let child = format!("{path}.{idx}");
                let Some(val) = json_to_toml_value(item, &child)? else {
                    return Err(structured_field_error(
                        &child,
                        "TOML arrays cannot contain null elements",
                    ));
                };
                out.push(val);
            }
            Ok(Some(toml::Value::Array(out)))
        }
        Value::Object(map) => {
            let mut tbl = toml::Table::new();
            for (k, v) in map {
                let child = format!("{path}.{k}");
                if let Some(val) = json_to_toml_value(v, &child)? {
                    tbl.insert(k.clone(), val);
                }
            }
            Ok(Some(toml::Value::Table(tbl)))
        }
    }
}

fn collect_json_diffs(before: &Value, after: &Value, prefix: &str, out: &mut Vec<DiffEntry>) {
    if before == after || out.len() >= MAX_DIFF_ENTRIES {
        return;
    }
    if let (Value::Object(b_map), Value::Object(a_map)) = (before, after) {
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        keys.extend(b_map.keys().map(String::as_str));
        keys.extend(a_map.keys().map(String::as_str));
        for key in keys {
            if out.len() >= MAX_DIFF_ENTRIES {
                break;
            }
            let child = if prefix.is_empty() {
                key.to_owned()
            } else {
                format!("{prefix}.{key}")
            };
            let bv = b_map.get(key).unwrap_or(&Value::Null);
            let av = a_map.get(key).unwrap_or(&Value::Null);
            collect_json_diffs(bv, av, &child, out);
        }
        return;
    }
    out.push(DiffEntry {
        path: prefix.to_owned(),
        before: before.clone(),
        after: after.clone(),
    });
}

fn patch_requires_restart(changed_paths: &[String]) -> bool {
    const LIVE_TOP_LEVEL_SECTIONS: &[&str] = &[
        "direct_card",
        "updates",
        "privacy",
        "peek_layouts",
        "notifications",
        "homekit",
        "configuration_templates",
        "saved_event_searches",
    ];
    changed_paths.iter().any(|path| {
        let top = path.split('.').next().unwrap_or("");
        !LIVE_TOP_LEVEL_SECTIONS.contains(&top)
    })
}
