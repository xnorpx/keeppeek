//! Generic `plan_config_patch` and `apply_config_patch` MCP tools.
//!
//! Accepts RFC 6902 JSON Patch operations or RFC 7396 JSON Merge Patch documents targeting
//! `config.toml`, enforces `MCP_PROTECTED_FIELDS`, strict `{secret:KEY}` rules, Tapo/notification
//! policies, Bearer `[access]` restrictions, storage removal guards, and loopback anti-lockout.

use super::{
    configuration_revision,
    mcp::{McpContext, ToolError, validate_rtsp_url_secret_policy},
    mcp_config_domains::activate_live_sections,
    mcp_config_policy::{
        forbid_bearer_access_mutation, is_protected_config_segments, is_rtsp_url_config_segments,
        is_secret_bearing_config_segments, load_config_table_and_revisions,
        protected_descendant_of_segments, structured_field_error, validate_access_anti_lockout,
        validate_secret_reference_exists, validate_tapo_mcp_config, verify_locked_revision,
    },
    storage_archive, storage_volumes, unix_time_ms,
};
use crate::{
    config::{self, Config},
    mcp::protocol::ToolCallResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
    sync::Mutex,
    time::Duration,
};

const MAX_RETAINED_CONFIG_PATCH_PLANS: usize = 64;
const CONFIG_PATCH_PLAN_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_PATCH_OPERATIONS: usize = 128;
const MAX_PATCH_DEPTH: usize = 16;
const MAX_MERGE_NODES: usize = 256;
const MAX_DIFF_ENTRIES: usize = 256;

const _: () = {
    assert!(MAX_RETAINED_CONFIG_PATCH_PLANS > 0);
    assert!(MAX_PATCH_OPERATIONS > 0);
    assert!(MAX_PATCH_DEPTH > 0);
    assert!(MAX_MERGE_NODES > 0);
    assert!(MAX_DIFF_ENTRIES > 0);
};

#[derive(Clone)]
pub(super) struct StoredConfigPatchPlan {
    pub(super) plan_id: String,
    pub(super) expected_runtime_revision: String,
    pub(super) candidate_table: toml::Table,
    pub(super) changed_paths: Vec<Vec<String>>,
    pub(super) restart_required: bool,
    pub(super) expires_at_ms: i64,
}

#[derive(Default)]
pub(super) struct ConfigPatchPlanRegistry {
    plans: Mutex<HashMap<String, StoredConfigPatchPlan>>,
}

impl ConfigPatchPlanRegistry {
    pub(super) fn insert(&self, plan: StoredConfigPatchPlan) {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let mut guard = self
            .plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, p| p.expires_at_ms > now_ms);
        if guard.len() >= MAX_RETAINED_CONFIG_PATCH_PLANS
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, p)| p.expires_at_ms)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(plan.plan_id.clone(), plan);
    }

    pub(super) fn get(&self, plan_id: &str) -> Option<StoredConfigPatchPlan> {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let mut guard = self
            .plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|id, p| id == plan_id || p.expires_at_ms > now_ms);
        guard.get(plan_id).cloned()
    }

    pub(super) fn remove(&self, plan_id: &str) {
        self.plans
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(plan_id);
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanConfigPatchArgs {
    expected_configuration_revision: String,
    #[serde(default)]
    operations: Option<Vec<JsonPatchOp>>,
    #[serde(default)]
    merge_patch: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPatchOp {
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
    #[serde(skip)]
    segments: Vec<String>,
    before: Value,
    after: Value,
}

/// Dry-runs a patch against `config.toml`, enforces security policy, and stores a short-lived plan.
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
    let (current_table, secrets, runtime_rev, snapshot_rev) =
        load_config_table_and_revisions(config_path)?;
    verify_locked_revision(expected, &runtime_rev, snapshot_rev.as_deref())?;

    let before_json = serde_json::to_value(&current_table).map_err(|error| {
        ToolError::internal(format!("failed to convert config.toml to JSON: {error}"))
    })?;
    let (after_json, touched_paths) =
        apply_patch_input(&before_json, args.operations, args.merge_patch)?;
    let diffs =
        collect_and_verify_diffs(ctx, config_path, &before_json, &after_json, &touched_paths)?;
    let candidate_table = json_to_toml_table(&after_json)?;
    let validated = validate_patch_candidate(
        ctx,
        config_path,
        &current_table,
        &candidate_table,
        &secrets,
        &touched_paths,
        &diffs,
    )?;

    let changed_paths: Vec<Vec<String>> = diffs.iter().map(|d| d.segments.clone()).collect();
    let changed_display: Vec<String> = diffs.iter().map(|d| d.path.clone()).collect();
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
            expected_runtime_revision: runtime_rev.clone(),
            candidate_table,
            changed_paths,
            restart_required,
            expires_at_ms,
        });
    ctx.audit("mcp_plan_config_patch", Some(&plan_id), "success");
    Ok(ToolCallResult::json(json!({
        "plan_id": plan_id,
        "expected_configuration_revision": runtime_rev,
        "candidate_configuration_revision": candidate_revision,
        "changed_paths": changed_display,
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
    let plan_id = args.plan_id.trim();
    let Some(plan) = ctx.state.mcp.config_patch_plans.get(plan_id) else {
        return Err(ToolError::invalid_params(
            "config patch plan_id was not found or expired",
        ));
    };
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    if plan.expires_at_ms <= now_ms {
        ctx.state.mcp.config_patch_plans.remove(plan_id);
        return Err(ToolError::invalid_params(
            "config patch plan_id has expired",
        ));
    }
    if plan
        .changed_paths
        .iter()
        .any(|segs| segs.first().map(String::as_str) == Some("access"))
    {
        forbid_bearer_access_mutation(ctx)?;
    }

    let _guard = ctx
        .state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (current_table, secrets, runtime_rev, snapshot_rev) =
        load_config_table_and_revisions(config_path)?;
    verify_locked_revision(
        args.expected_configuration_revision.trim(),
        &runtime_rev,
        snapshot_rev.as_deref(),
    )?;
    if plan.expected_runtime_revision != runtime_rev {
        return Err(ToolError::invalid_params_with_data(
            format!(
                "configuration revision conflict: planned against {}, current is {runtime_rev}",
                plan.expected_runtime_revision
            ),
            json!({
                "expected_configuration_revision": plan.expected_runtime_revision,
                "current_configuration_revision": runtime_rev,
            }),
        ));
    }

    let validated = revalidate_and_commit_patch(
        ctx,
        config_path,
        &current_table,
        &plan.candidate_table,
        &secrets,
    )?;
    ctx.state.mcp.config_patch_plans.remove(plan_id);
    let changed_sections: BTreeSet<&str> = plan
        .changed_paths
        .iter()
        .filter_map(|segs| segs.first().map(String::as_str))
        .collect();
    let restart_required = activate_live_sections(ctx, config_path, &validated, &changed_sections)
        || plan.restart_required;
    let next_revision = configuration_revision(&validated);
    let changed_display: Vec<String> = plan
        .changed_paths
        .iter()
        .map(|segs| format_segments(segs))
        .collect();
    ctx.audit("mcp_apply_config_patch", Some(&plan.plan_id), "success");
    Ok(ToolCallResult::json(json!({
        "applied": true,
        "plan_id": plan.plan_id,
        "configuration_revision": next_revision,
        "changed_paths": changed_display,
        "restart_required": restart_required,
    })))
}

fn apply_patch_input(
    before_json: &Value,
    operations: Option<Vec<JsonPatchOp>>,
    merge_patch: Option<Value>,
) -> Result<(Value, BTreeSet<Vec<String>>), ToolError> {
    let mut after_json = before_json.clone();
    let mut touched_paths = BTreeSet::new();
    match (operations, merge_patch) {
        (Some(ops), None) => {
            if ops.is_empty() || ops.len() > MAX_PATCH_OPERATIONS {
                return Err(ToolError::invalid_params(format!(
                    "operations must contain between 1 and {MAX_PATCH_OPERATIONS} entries"
                )));
            }
            for op in ops {
                apply_rfc6902_op(&mut after_json, &op, &mut touched_paths)?;
            }
        }
        (None, Some(patch)) => {
            if !patch.is_object() {
                return Err(structured_field_error(
                    "merge_patch",
                    "merge_patch must be a JSON object",
                ));
            }
            let mut visited = 0usize;
            apply_merge_patch(
                &mut after_json,
                &patch,
                &mut Vec::new(),
                0,
                &mut visited,
                &mut touched_paths,
            )?;
        }
        _ => {
            return Err(ToolError::invalid_params(
                "plan_config_patch requires exactly one of operations or merge_patch",
            ));
        }
    }
    Ok((after_json, touched_paths))
}

fn collect_and_verify_diffs(
    ctx: &McpContext<'_>,
    config_path: &Path,
    before_json: &Value,
    after_json: &Value,
    touched_paths: &BTreeSet<Vec<String>>,
) -> Result<Vec<DiffEntry>, ToolError> {
    let mut diffs = Vec::new();
    collect_json_diffs(before_json, after_json, &mut Vec::new(), &mut diffs)?;
    let mut checked_paths = touched_paths.clone();
    for diff in &diffs {
        record_nested_segments(&diff.segments, &diff.before, 0, &mut checked_paths)?;
        record_nested_segments(&diff.segments, &diff.after, 0, &mut checked_paths)?;
    }
    for segs in &checked_paths {
        if segs.first().map(String::as_str) == Some("access") {
            forbid_bearer_access_mutation(ctx)?;
        }
        enforce_segments_security_and_secrets(config_path, segs, after_json)?;
    }
    Ok(diffs)
}

fn validate_patch_candidate(
    ctx: &McpContext<'_>,
    config_path: &Path,
    current_table: &toml::Table,
    candidate_table: &toml::Table,
    secrets: &config::Secrets,
    touched_paths: &BTreeSet<Vec<String>>,
    diffs: &[DiffEntry],
) -> Result<Config, ToolError> {
    let validated =
        config::validated_configuration_table_with_secrets(config_path, candidate_table, secrets)
            .map_err(|error| {
            let redactor = crate::mcp::redaction::SecretRedactor::new(secrets, [], None);
            ToolError::invalid_params(format!(
                "patched configuration failed validation: {}",
                redactor.redact_str(&error.to_string())
            ))
        })?;
    validate_access_anti_lockout(&validated.access)?;
    let all_segs: BTreeSet<Vec<String>> = touched_paths
        .iter()
        .cloned()
        .chain(diffs.iter().map(|d| d.segments.clone()))
        .collect();
    validate_patched_tapo_sections(config_path, candidate_table, &all_segs)?;
    validate_patched_notification_rules(config_path, candidate_table, &all_segs)?;
    validate_storage_safety_guards(ctx, config_path, current_table, &validated, secrets)?;
    Ok(validated)
}

fn revalidate_and_commit_patch(
    ctx: &McpContext<'_>,
    config_path: &Path,
    current_table: &toml::Table,
    candidate_table: &toml::Table,
    secrets: &config::Secrets,
) -> Result<Config, ToolError> {
    let validated =
        config::validated_configuration_table_with_secrets(config_path, candidate_table, secrets)
            .map_err(|error| {
            let redactor = crate::mcp::redaction::SecretRedactor::new(secrets, [], None);
            ToolError::invalid_params(format!(
                "configuration validation failed on apply: {}",
                redactor.redact_str(&error.to_string())
            ))
        })?;
    validate_access_anti_lockout(&validated.access)?;
    validate_storage_safety_guards(ctx, config_path, current_table, &validated, secrets)?;
    let serialized = toml::to_string_pretty(candidate_table).map_err(|error| {
        ToolError::internal(format!("failed to serialize config.toml: {error}"))
    })?;
    config::write_private_file_atomically(config_path, serialized.as_bytes()).map_err(|error| {
        ToolError::internal(format!("failed to persist config.toml atomically: {error}"))
    })?;
    ctx.state.mcp.refresh_secrets(config_path, secrets.clone());
    Ok(validated)
}

pub(super) fn validate_storage_safety_guards(
    ctx: &McpContext<'_>,
    config_path: &Path,
    current_table: &toml::Table,
    next: &Config,
    secrets: &config::Secrets,
) -> Result<(), ToolError> {
    let before =
        config::validated_configuration_table_with_secrets(config_path, current_table, secrets)
            .map_err(|error| ToolError::internal(format!("current config invalid: {error}")))?;
    if before.storage.archive != next.storage.archive {
        storage_archive::validate_saved_binding_change(
            ctx.state,
            before.storage.archive.as_ref(),
            next.storage.archive.as_ref(),
        )
        .map_err(ToolError::from_control)?;
        if let Some(archive) = next.storage.archive.as_ref() {
            let resolved = config::validate_archive_configuration(config_path, archive)
                .map_err(|e| structured_field_error("storage.archive", &e.to_string()))?;
            storage_archive::validate_claim_recovery(ctx.state, Some(&resolved))
                .map_err(ToolError::from_control)?;
        }
    }
    if before.storage.named_volumes != next.storage.named_volumes {
        let draft_volumes: Option<crate::storage::volumes::VolumeConfiguration<String>> = next
            .storage
            .named_volumes
            .as_ref()
            .and_then(|v| toml::Value::try_from(v).ok())
            .and_then(|v| v.try_into().ok());
        storage_volumes::settings::validate_removals(
            ctx.state,
            config_path,
            draft_volumes.as_ref(),
        )
        .map_err(ToolError::from_control)?;
    }
    Ok(())
}

fn decode_pointer_segments(pointer: &str) -> Result<Vec<String>, ToolError> {
    if !pointer.starts_with('/') || pointer == "/" {
        return Err(structured_field_error(
            "path",
            "JSON Pointer path must start with '/' and name a field",
        ));
    }
    let segments: Vec<String> = pointer[1..]
        .split('/')
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    if segments.len() > MAX_PATCH_DEPTH {
        return Err(structured_field_error(
            "path",
            &format!("path exceeds maximum nesting depth of {MAX_PATCH_DEPTH}"),
        ));
    }
    if segments.iter().any(String::is_empty) {
        return Err(structured_field_error(
            "path",
            "JSON Pointer path contains an empty segment",
        ));
    }
    Ok(segments)
}

fn apply_rfc6902_op(
    root: &mut Value,
    op: &JsonPatchOp,
    touched: &mut BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    let segments = decode_pointer_segments(&op.path)?;
    check_segments_not_protected(&segments)?;
    let (parent_segs, leaf) = segments.split_at(segments.len() - 1);
    let leaf_key = &leaf[0];

    match op.op.as_str() {
        "add" | "replace" => {
            let value = op.value.clone().ok_or_else(|| {
                structured_field_error("value", &format!("op '{}' requires value", op.op))
            })?;
            if is_clear_sentinel(&value) {
                remove_key_or_index(root, parent_segs, leaf_key, &segments, touched)?;
                return Ok(());
            }
            if op.op == "replace" {
                let existing = navigate_mut(root, parent_segs, false)?;
                let has_key = match existing {
                    Value::Object(map) => map.contains_key(leaf_key),
                    Value::Array(arr) => leaf_key.parse::<usize>().is_ok_and(|i| i < arr.len()),
                    _ => false,
                };
                if !has_key {
                    return Err(structured_field_error(
                        &op.path,
                        "replace target path does not exist",
                    ));
                }
            }
            let parent = navigate_mut(root, parent_segs, op.op == "add")?;
            set_key_or_index(parent, leaf_key, value.clone(), op.op == "add")?;
            record_nested_segments(&segments, &value, 0, touched)?;
        }
        "remove" => {
            remove_key_or_index(root, parent_segs, leaf_key, &segments, touched)?;
        }
        other => {
            return Err(structured_field_error(
                "op",
                &format!("unsupported JSON Patch op '{other}'. Expected add, replace, or remove"),
            ));
        }
    }
    Ok(())
}

fn navigate_mut<'a>(
    root: &'a mut Value,
    segments: &[String],
    create_objects: bool,
) -> Result<&'a mut Value, ToolError> {
    let mut cur = root;
    for seg in segments {
        match cur {
            Value::Object(map) => {
                if !map.contains_key(seg) {
                    if create_objects {
                        map.insert(seg.clone(), Value::Object(serde_json::Map::new()));
                    } else {
                        return Err(structured_field_error(
                            seg,
                            "parent path segment does not exist",
                        ));
                    }
                }
                cur = map
                    .get_mut(seg)
                    .ok_or_else(|| ToolError::internal("missing inserted object key"))?;
            }
            Value::Array(arr) => {
                let idx: usize = seg.parse().map_err(|_| {
                    structured_field_error(seg, "array path segment must be a non-negative index")
                })?;
                cur = arr
                    .get_mut(idx)
                    .ok_or_else(|| structured_field_error(seg, "array index out of bounds"))?;
            }
            _ => {
                return Err(structured_field_error(
                    seg,
                    "cannot traverse through scalar configuration value",
                ));
            }
        }
    }
    Ok(cur)
}

fn set_key_or_index(
    parent: &mut Value,
    leaf: &str,
    value: Value,
    is_add: bool,
) -> Result<(), ToolError> {
    match parent {
        Value::Object(map) => {
            map.insert(leaf.to_owned(), value);
            Ok(())
        }
        Value::Array(arr) => {
            if is_add && leaf == "-" {
                arr.push(value);
                return Ok(());
            }
            let idx: usize = leaf.parse().map_err(|_| {
                structured_field_error(leaf, "array index must be a non-negative integer or '-'")
            })?;
            if is_add && idx == arr.len() {
                arr.push(value);
            } else if idx < arr.len() {
                arr[idx] = value;
            } else {
                return Err(structured_field_error(leaf, "array index out of bounds"));
            }
            Ok(())
        }
        _ => Err(structured_field_error(
            leaf,
            "parent target is neither an object nor an array",
        )),
    }
}

fn remove_key_or_index(
    root: &mut Value,
    parent_segs: &[String],
    leaf: &str,
    full_segments: &[String],
    touched: &mut BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    check_segments_not_protected_descendant(full_segments)?;
    let parent = navigate_mut(root, parent_segs, false)?;
    let removed = match parent {
        Value::Object(map) => map.remove(leaf),
        Value::Array(arr) => {
            let idx: usize = leaf
                .parse()
                .map_err(|_| structured_field_error(leaf, "array index must be numeric"))?;
            if idx >= arr.len() {
                return Err(structured_field_error(leaf, "array index out of bounds"));
            }
            Some(arr.remove(idx))
        }
        _ => None,
    };
    touched.insert(full_segments.to_vec());
    if let Some(old_val) = removed {
        record_nested_segments(full_segments, &old_val, 0, touched)?;
    }
    Ok(())
}

fn apply_merge_patch(
    target: &mut Value,
    patch: &Value,
    prefix: &mut Vec<String>,
    depth: usize,
    visited: &mut usize,
    touched: &mut BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    if depth > MAX_PATCH_DEPTH {
        return Err(structured_field_error(
            "merge_patch",
            &format!("merge_patch exceeds maximum depth of {MAX_PATCH_DEPTH}"),
        ));
    }
    let Value::Object(patch_map) = patch else {
        *target = patch.clone();
        return Ok(());
    };
    if !target.is_object() {
        *target = Value::Object(serde_json::Map::new());
    }
    let Some(target_map) = target.as_object_mut() else {
        return Ok(());
    };
    for (key, value) in patch_map {
        *visited = visited.saturating_add(1);
        if *visited > MAX_MERGE_NODES {
            return Err(structured_field_error(
                "merge_patch",
                &format!("merge_patch exceeds maximum of {MAX_MERGE_NODES} fields"),
            ));
        }
        prefix.push(key.clone());
        check_segments_not_protected(prefix)?;
        if value.is_null() || is_clear_sentinel(value) {
            check_segments_not_protected_descendant(prefix)?;
            touched.insert(prefix.clone());
            if let Some(old_val) = target_map.remove(key) {
                record_nested_segments(prefix, &old_val, depth + 1, touched)?;
            }
        } else if value.is_object() {
            let entry = target_map
                .entry(key.clone())
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            apply_merge_patch(entry, value, prefix, depth + 1, visited, touched)?;
        } else {
            target_map.insert(key.clone(), value.clone());
            record_nested_segments(prefix, value, depth + 1, touched)?;
        }
        prefix.pop();
    }
    Ok(())
}

fn is_clear_sentinel(value: &Value) -> bool {
    value.as_object().is_some_and(|map| {
        map.len() == 1 && map.get("clear").and_then(Value::as_bool) == Some(true)
    })
}

fn check_segments_not_protected(segments: &[String]) -> Result<(), ToolError> {
    let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
    if let Some(spec) = is_protected_config_segments(&refs) {
        return Err(ToolError::forbidden(format!(
            "field '{}' is protected from MCP modification: {}",
            format_segments(segments),
            spec.reason
        )));
    }
    Ok(())
}

fn check_segments_not_protected_descendant(segments: &[String]) -> Result<(), ToolError> {
    let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
    if let Some(spec) = protected_descendant_of_segments(&refs) {
        return Err(ToolError::forbidden(format!(
            "removing '{}' would affect protected field '{}': {}",
            format_segments(segments),
            spec.path,
            spec.reason
        )));
    }
    Ok(())
}

fn record_nested_segments(
    prefix: &[String],
    value: &Value,
    depth: usize,
    touched: &mut BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    if depth > MAX_PATCH_DEPTH {
        return Err(structured_field_error(
            &format_segments(prefix),
            &format!("configuration nesting exceeds {MAX_PATCH_DEPTH} levels"),
        ));
    }
    check_segments_not_protected(prefix)?;
    touched.insert(prefix.to_vec());
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let mut child = prefix.to_vec();
                child.push(k.clone());
                record_nested_segments(&child, v, depth + 1, touched)?;
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let mut child = prefix.to_vec();
                child.push(idx.to_string());
                record_nested_segments(&child, item, depth + 1, touched)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn lookup_path<'a>(root: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in segments {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

fn enforce_segments_security_and_secrets(
    config_path: &Path,
    segments: &[String],
    after_json: &Value,
) -> Result<(), ToolError> {
    check_segments_not_protected(segments)?;
    let Some(val) = lookup_path(after_json, segments) else {
        return Ok(());
    };
    let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
    let display = format_segments(segments);
    if is_secret_bearing_config_segments(&refs) {
        if let Some(s) = val.as_str()
            && !s.is_empty()
        {
            validate_secret_reference_exists(config_path, s, &display)?;
        }
    } else if is_rtsp_url_config_segments(&refs)
        && let Some(url) = val.as_str()
        && !url.trim().is_empty()
    {
        validate_rtsp_url_secret_policy(url, &display)?;
    }
    Ok(())
}

fn validate_patched_tapo_sections(
    config_path: &Path,
    candidate: &toml::Table,
    touched: &BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    for segs in touched {
        if segs.len() >= 3
            && !config::is_reserved_section(&segs[0])
            && segs[2] == "tapo"
            && let Some(tapo_val) = candidate
                .get(&segs[0])
                .and_then(toml::Value::as_table)
                .and_then(|ns| ns.get(&segs[1]))
                .and_then(toml::Value::as_table)
                .and_then(|cam| cam.get("tapo"))
        {
            let tapo: crate::cameras::tapo::TapoCameraConfig =
                tapo_val.clone().try_into().map_err(|error| {
                    structured_field_error(&format_segments(segs), &error.to_string())
                })?;
            validate_tapo_mcp_config(config_path, &tapo)?;
        }
    }
    Ok(())
}

fn validate_patched_notification_rules(
    config_path: &Path,
    candidate: &toml::Table,
    touched: &BTreeSet<Vec<String>>,
) -> Result<(), ToolError> {
    if !touched
        .iter()
        .any(|segs| segs.first().map(String::as_str) == Some("notifications"))
    {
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
                    .unwrap_or_default();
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
                    structured_field_error(path, "integer exceeds TOML 64-bit signed range")
                })?;
                Ok(Some(toml::Value::Integer(i)))
            } else if let Some(f) = n.as_f64() {
                Ok(Some(toml::Value::Float(f)))
            } else {
                Err(structured_field_error(path, "unsupported JSON number"))
            }
        }
        Value::String(s) => Ok(Some(toml::Value::String(s.clone()))),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                if let Some(converted) = json_to_toml_value(item, &format!("{path}.{idx}"))? {
                    out.push(converted);
                }
            }
            Ok(Some(toml::Value::Array(out)))
        }
        Value::Object(map) => {
            let mut tbl = toml::Table::new();
            for (k, v) in map {
                if let Some(converted) = json_to_toml_value(v, &format!("{path}.{k}"))? {
                    tbl.insert(k.clone(), converted);
                }
            }
            Ok(Some(toml::Value::Table(tbl)))
        }
    }
}

fn collect_json_diffs(
    before: &Value,
    after: &Value,
    prefix: &mut Vec<String>,
    out: &mut Vec<DiffEntry>,
) -> Result<(), ToolError> {
    if before == after {
        return Ok(());
    }
    if let (Value::Object(b_map), Value::Object(a_map)) = (before, after) {
        let mut keys: BTreeSet<&str> = BTreeSet::new();
        keys.extend(b_map.keys().map(String::as_str));
        keys.extend(a_map.keys().map(String::as_str));
        for key in keys {
            prefix.push(key.to_owned());
            let bv = b_map.get(key).unwrap_or(&Value::Null);
            let av = a_map.get(key).unwrap_or(&Value::Null);
            collect_json_diffs(bv, av, prefix, out)?;
            prefix.pop();
        }
        return Ok(());
    }
    if out.len() >= MAX_DIFF_ENTRIES {
        return Err(ToolError::invalid_params(format!(
            "patch exceeds maximum of {MAX_DIFF_ENTRIES} distinct changes"
        )));
    }
    out.push(DiffEntry {
        path: format_segments(prefix),
        segments: prefix.clone(),
        before: before.clone(),
        after: after.clone(),
    });
    Ok(())
}

fn format_segments(segments: &[String]) -> String {
    segments.join(".")
}

fn patch_requires_restart(changed_paths: &[Vec<String>]) -> bool {
    const LIVE_TOP_LEVEL_SECTIONS: &[&str] = &[
        "direct_card",
        "updates",
        "privacy",
        "peek_layouts",
        "homekit",
        "configuration_templates",
        "saved_event_searches",
        "cloud_notifications",
        "event_forwarder",
        "sharing",
        "usage_reporting",
        "mcp",
    ];
    changed_paths.iter().any(|segs| {
        let top = segs.first().map(String::as_str).unwrap_or("");
        !LIVE_TOP_LEVEL_SECTIONS.contains(&top)
    })
}
