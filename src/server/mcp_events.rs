//! Bounded MCP handlers for event search, activity analytics, saved searches, triage, and bookmarks.
//!
//! Enforces strict argument validation, camera-access scoping, HMAC-sealed pagination,
//! live thumbnail availability checks, and opt-in `[mcp].allow_data_management` gates.

use super::{
    ApiPrincipal, ControlCommandError, ServerState, analytics, camera_access, event_search_catalog,
    event_search_error,
    event_search_proto::{self, SavedExpressionDoc},
    event_workflow, matching_camera_source_ids,
    mcp::McpContext,
    mcp::ToolError,
    normalize_camera_query_text, open_event_page_token, refresh_event_search_image_availability,
    saved_searches, seal_event_page_token, unix_time_ms,
};
use crate::{
    access::{CameraAccess, MAX_CAMERA_ACCESS_IDS},
    api::proto,
    mcp::protocol::ToolCallResult,
    runtime::{FacadeSender, RouterMessage},
    storage::{
        DEFAULT_PREVIEW_AFTER_MS, DEFAULT_PREVIEW_BEFORE_MS, EventAdvancedSearchQuery,
        EventImageFilter, EventMetadataQuery, EventSearch, EventSearchField, EventSearchHit,
        EventSearchPage,
        analytics::{
            ActivityDimension, ActivitySummaryFilter, ActivitySummaryQuery, BucketGranularity,
            ComparisonMode, ConfidenceBand, MAX_BUCKETS, MAX_CAMERAS, MAX_FILTER_VALUES,
            MAX_RANGE_MS, MAX_RANKED_ROWS, MAX_SERIES, WeekStart,
        },
        catalog::workflow,
        metadata::{EventAttachment, EventSource},
        search::{
            MAX_ADVANCED_CANDIDATES,
            expression::{EXPRESSION_VERSION, Expression},
            predicate::{
                ConfidenceComparison, LabelField, PredicateInput, canonical_hash,
                summarize_expression, validate_expression,
            },
        },
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const EVENT_SEARCH_LIMIT_DEFAULT: usize = 25;
const EVENT_SEARCH_LIMIT_MAX: usize = 100;
const EVENT_SEARCH_PAYLOAD_LIMIT_MAX: usize = 10;
const EVENT_SEARCH_WINDOW_DEFAULT_MS: i64 = 86_400_000;
const EVENT_SEARCH_WINDOW_MAX_MS: i64 = 31 * 86_400_000;
const EVENT_SEARCH_QUERY_BYTES_MAX: usize = 256;
const EVENT_SEARCH_PAGE_TOKEN_BYTES_MAX: usize = 4_096;
const EVENT_SEARCH_IDS_MAX: usize = 64;
const EVENT_SEARCH_TYPES_MAX: usize = 64;
const EVENT_SEARCH_OBJECT_CLASSES_MAX: usize = 32;
const EVENT_SEARCH_ZONES_MAX: usize = 64;
const ANALYTICS_WINDOW_DEFAULT_MS: i64 = 86_400_000;
const ANALYTICS_MAX_BUCKETS_DEFAULT: usize = 96;
const ANALYTICS_MAX_SERIES_DEFAULT: usize = 16;
const ANALYTICS_TOP_LIMIT_DEFAULT: usize = 10;
const ANALYTICS_TOP_LIMIT_MAX: usize = 32;
const ANALYTICS_GROUP_BY_MAX: usize = 4;
const BOOKMARK_LIST_WINDOW_DEFAULT_MS: i64 = 30 * 86_400_000;
const BOOKMARK_PAGE_SIZE_DEFAULT: u32 = 16;
const BOOKMARK_PAGE_SIZE_MAX: u32 = 16;

const _: () = {
    assert!(EVENT_SEARCH_LIMIT_DEFAULT >= 1);
    assert!(EVENT_SEARCH_LIMIT_DEFAULT <= EVENT_SEARCH_LIMIT_MAX);
    assert!(EVENT_SEARCH_PAYLOAD_LIMIT_MAX <= EVENT_SEARCH_LIMIT_MAX);
    assert!(ANALYTICS_MAX_BUCKETS_DEFAULT <= MAX_BUCKETS);
    assert!(ANALYTICS_MAX_SERIES_DEFAULT <= MAX_SERIES);
    assert!(ANALYTICS_TOP_LIMIT_DEFAULT <= ANALYTICS_TOP_LIMIT_MAX);
    assert!(ANALYTICS_TOP_LIMIT_MAX <= MAX_RANKED_ROWS);
    assert!(BOOKMARK_LIST_WINDOW_DEFAULT_MS <= EVENT_SEARCH_WINDOW_MAX_MS);
    assert!(BOOKMARK_PAGE_SIZE_DEFAULT >= 1);
    assert!(BOOKMARK_PAGE_SIZE_DEFAULT <= BOOKMARK_PAGE_SIZE_MAX);
};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchEventsArgs {
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    camera_ids: Vec<String>,
    #[serde(default)]
    source_id: Option<String>,
    #[serde(default)]
    source_ids: Vec<String>,
    #[serde(default)]
    event_ids: Vec<String>,
    #[serde(default)]
    event_types: Vec<String>,
    #[serde(default)]
    object_classes: Vec<String>,
    #[serde(default)]
    origins: Vec<String>,
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    include_missing_zone: bool,
    #[serde(default)]
    min_confidence: Option<f64>,
    #[serde(default)]
    confidence_bands: Vec<String>,
    #[serde(default)]
    image_filter: Option<String>,
    #[serde(default)]
    workflow: Option<WorkflowFilterArgs>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    search_field: Option<String>,
    #[serde(default)]
    stream_id: Option<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    page_token: Option<String>,
    #[serde(default)]
    include_workflow_counts: bool,
    #[serde(default)]
    include_payload: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowFilterArgs {
    #[serde(default)]
    review: Option<String>,
    #[serde(default)]
    bookmarked: Option<bool>,
    #[serde(default)]
    bookmarked_by_me: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PageCursorMode {
    Metadata,
    Advanced,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEventPageCursor {
    v: u8,
    mode: PageCursorMode,
    start_ms: i64,
    end_ms: i64,
    cursor: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivitySummaryArgs {
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    granularity: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    week_start: Option<String>,
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    camera_ids: Vec<String>,
    #[serde(default)]
    group_ids: Vec<String>,
    #[serde(default)]
    event_types: Vec<String>,
    #[serde(default)]
    origins: Vec<String>,
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    include_missing_zone: bool,
    #[serde(default)]
    confidence_bands: Vec<String>,
    #[serde(default)]
    image_filter: Option<String>,
    #[serde(default)]
    workflow: Option<WorkflowFilterArgs>,
    #[serde(default)]
    group_by: Vec<String>,
    #[serde(default)]
    comparison: Option<String>,
    #[serde(default)]
    dense_buckets: bool,
    #[serde(default)]
    include_heatmap: bool,
    #[serde(default)]
    max_buckets: Option<usize>,
    #[serde(default)]
    max_series: Option<usize>,
    #[serde(default)]
    top_limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageSavedSearchesArgs {
    action: String,
    #[serde(default)]
    search_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    expression: Option<SavedExpressionDoc>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TriageEventsArgs {
    changes: Vec<TriageChangeArgs>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TriageChangeArgs {
    camera_id: String,
    event_id: String,
    #[serde(default)]
    expected_revision: u64,
    #[serde(default)]
    reviewed: bool,
    #[serde(default)]
    dismissed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageEventBookmarksArgs {
    action: String,
    #[serde(default)]
    camera_id: Option<String>,
    #[serde(default)]
    camera_ids: Vec<String>,
    #[serde(default)]
    event_id: Option<String>,
    #[serde(default)]
    expected_revision: u64,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    start_ms: Option<i64>,
    #[serde(default)]
    end_ms: Option<i64>,
    #[serde(default)]
    by_me: bool,
    #[serde(default)]
    page_size: Option<u32>,
    #[serde(default)]
    page_token: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpBookmarkPageCursor {
    v: u8,
    start_ms: i64,
    end_ms: i64,
    cursor: String,
}

/// Searches stored events with rich object/workflow filters and HMAC-sealed pagination.
pub(super) fn search_events(
    state: &ServerState,
    _router_tx: &FacadeSender<RouterMessage>,
    principal: &ApiPrincipal,
    args: &Value,
) -> Result<Value, ControlCommandError> {
    let parsed: SearchEventsArgs = parse_args(args, "search_events")?;
    let access = camera_access::for_principal(state, principal)?;
    let source_ids = resolve_sources(
        state,
        &access,
        parsed.camera_id.as_deref(),
        &parsed.camera_ids,
        parsed.source_id.as_deref(),
        &parsed.source_ids,
    )?;
    let limit = validate_event_search_limit(parsed.limit, parsed.include_payload)?;
    let use_advanced = !parsed.object_classes.is_empty()
        || parsed
            .search_field
            .as_deref()
            .is_some_and(|field| field != "all");
    let expected_mode = if use_advanced {
        PageCursorMode::Advanced
    } else {
        PageCursorMode::Metadata
    };
    let (start_ms, end_ms, inner_cursor) = resolve_event_window_and_cursor(
        state,
        parsed.start_ms,
        parsed.end_ms,
        parsed.page_token.as_deref(),
        expected_mode,
    )?;
    if source_ids.is_empty() && !access.all_cameras {
        return Ok(empty_event_search_response(start_ms, end_ms, limit));
    }
    let catalog = event_search_catalog(state)?;
    let mut page = execute_event_search(
        state,
        catalog,
        principal,
        &access,
        &parsed,
        source_ids,
        start_ms,
        end_ms,
        limit,
        inner_cursor,
        use_advanced,
    )?;
    refresh_event_search_image_availability(state, &mut page.hits);
    let sealed_next = seal_next_page_token(
        state,
        expected_mode,
        start_ms,
        end_ms,
        page.next_page_token.take(),
    )?;
    build_search_response(
        catalog,
        &access,
        start_ms,
        end_ms,
        limit,
        parsed.include_payload,
        page,
        sealed_next,
    )
}

fn validate_event_search_limit(
    raw: Option<usize>,
    include_payload: bool,
) -> Result<usize, ControlCommandError> {
    let limit = raw.unwrap_or(EVENT_SEARCH_LIMIT_DEFAULT);
    if !(1..=EVENT_SEARCH_LIMIT_MAX).contains(&limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    if include_payload && limit > EVENT_SEARCH_PAYLOAD_LIMIT_MAX {
        return Err(invalid("include_payload requires limit between 1 and 10"));
    }
    Ok(limit)
}

#[allow(clippy::too_many_arguments)]
fn execute_event_search(
    state: &ServerState,
    catalog: &crate::storage::RecordingCatalogHandle,
    principal: &ApiPrincipal,
    access: &CameraAccess,
    parsed: &SearchEventsArgs,
    source_ids: Vec<String>,
    start_ms: i64,
    end_ms: i64,
    limit: usize,
    inner_cursor: Option<String>,
    use_advanced: bool,
) -> Result<EventSearchPage, ControlCommandError> {
    if use_advanced {
        run_advanced_search(
            state,
            catalog,
            principal,
            access,
            parsed,
            source_ids,
            start_ms,
            end_ms,
            limit,
            inner_cursor,
        )
    } else {
        run_metadata_search(
            state,
            catalog,
            principal,
            access,
            parsed,
            source_ids,
            start_ms,
            end_ms,
            limit,
            inner_cursor,
        )
    }
}

/// Runs a bounded activity analytics summary over authorized cameras.
pub(super) fn tool_get_activity_summary(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ActivitySummaryArgs =
        parse_args(&args, "get_activity_summary").map_err(ToolError::from_control)?;
    let access = camera_access::for_principal(ctx.state, &ctx.identity.principal)
        .map_err(ToolError::from_control)?;
    let query = build_activity_query(ctx, &access, parsed).map_err(ToolError::from_control)?;
    ctx.check_deadline()?;
    let result =
        analytics::query_summary_for_mcp(ctx.state, query).map_err(ToolError::from_control)?;
    let encoded = serde_json::to_value(result).map_err(|error| {
        ToolError::internal(format!("failed to encode activity summary: {error}"))
    })?;
    ctx.audit("mcp_get_activity_summary", None, "success");
    Ok(ToolCallResult::json(encoded))
}

/// Lists saved event searches owned by the authenticated caller.
pub(super) fn tool_list_saved_searches(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let _: EmptyArgs = parse_args(&args, "list_saved_searches").map_err(ToolError::from_control)?;
    let result = saved_searches::list(
        ctx.state,
        &ctx.identity.principal,
        &proto::ListSavedEventSearches {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
        },
    )
    .map_err(ToolError::from_control)?;
    let searches = result
        .searches
        .iter()
        .map(saved_search_to_json)
        .collect::<Result<Vec<_>, _>>()
        .map_err(ToolError::from_control)?;
    ctx.audit("mcp_list_saved_searches", None, "success");
    Ok(ToolCallResult::json(json!({
        "owner_id": result.owner_id,
        "count": searches.len(),
        "searches": searches,
    })))
}

/// Creates, updates, or deletes an owner-scoped saved event search under `[mcp].allow_data_management`.
pub(super) fn tool_manage_saved_searches(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ManageSavedSearchesArgs =
        parse_args(&args, "manage_saved_searches").map_err(ToolError::from_control)?;
    match parsed.action.as_str() {
        "save" => save_saved_search(ctx, parsed),
        "delete" => delete_saved_search(ctx, parsed),
        _ => Err(ToolError::invalid_params(
            "manage_saved_searches action must be save or delete",
        )),
    }
}

fn save_saved_search(
    ctx: &McpContext<'_>,
    parsed: ManageSavedSearchesArgs,
) -> Result<ToolCallResult, ToolError> {
    let expression = parsed
        .expression
        .ok_or_else(|| ToolError::invalid_params("expression is required for save"))?;
    let mut referenced_cameras = Vec::new();
    let mut referenced_groups = Vec::new();
    event_search_proto::collect_references(
        &expression,
        &mut referenced_cameras,
        &mut referenced_groups,
    );
    if !referenced_groups.is_empty() {
        for entry in ctx.state.camera_entries() {
            if entry
                .groups
                .iter()
                .any(|group| referenced_groups.iter().any(|wanted| wanted == group))
            {
                referenced_cameras.push(entry.info.id);
            }
        }
    }
    ctx.require_data_management(&referenced_cameras)?;
    let name = parsed
        .name
        .ok_or_else(|| ToolError::invalid_params("name is required for save"))?;
    let proto_expr = event_search_proto::saved_doc_to_proto(&expression)
        .map_err(|error| ToolError::invalid_params(error.to_string()))?;
    let result = saved_searches::save(
        ctx.state,
        &ctx.identity.principal,
        &proto::SaveEventSearch {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
            search_id: parsed.search_id.unwrap_or_default(),
            name,
            expected_revision: parsed.expected_revision.unwrap_or(0),
            expression_version: EXPRESSION_VERSION,
            expression: Some(proto_expr),
            raw_draft_json: String::new(),
        },
    )
    .map_err(ToolError::from_control)?;
    let saved = result
        .search
        .as_ref()
        .ok_or_else(|| ToolError::internal("saved search response missing record"))?;
    let encoded = saved_search_to_json(saved).map_err(ToolError::from_control)?;
    ctx.audit(
        "mcp_manage_saved_searches",
        Some(&saved.search_id),
        "success",
    );
    Ok(ToolCallResult::json(json!({
        "owner_id": result.owner_id,
        "action": "save",
        "search": encoded,
    })))
}

fn delete_saved_search(
    ctx: &McpContext<'_>,
    parsed: ManageSavedSearchesArgs,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_data_management(&[])?;
    let search_id = parsed
        .search_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| ToolError::invalid_params("search_id is required for delete"))?;
    let expected_revision = parsed
        .expected_revision
        .ok_or_else(|| ToolError::invalid_params("expected_revision is required for delete"))?;
    let result = saved_searches::delete(
        ctx.state,
        &ctx.identity.principal,
        &proto::DeleteSavedEventSearch {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
            search_id: search_id.clone(),
            expected_revision,
        },
    )
    .map_err(ToolError::from_control)?;
    ctx.audit("mcp_manage_saved_searches", Some(&search_id), "success");
    Ok(ToolCallResult::json(json!({
        "owner_id": result.owner_id,
        "action": "delete",
        "deleted_search_id": result.deleted_search_id,
    })))
}

/// Bulk-marks up to 128 events reviewed or dismissed under `[mcp].allow_data_management`.
pub(super) fn tool_triage_events(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: TriageEventsArgs =
        parse_args(&args, "triage_events").map_err(ToolError::from_control)?;
    if parsed.changes.is_empty() || parsed.changes.len() > workflow::MAX_BATCH {
        return Err(ToolError::invalid_params(
            "triage_events requires 1 to 128 changes",
        ));
    }
    let mut camera_ids = Vec::with_capacity(parsed.changes.len());
    let mut proto_changes = Vec::with_capacity(parsed.changes.len());
    for item in parsed.changes {
        let camera_id = item.camera_id.trim().to_owned();
        let event_id = item.event_id.trim().to_owned();
        if camera_id.is_empty() || event_id.is_empty() {
            return Err(ToolError::invalid_params(
                "each triage change requires non-empty camera_id and event_id",
            ));
        }
        camera_ids.push(camera_id.clone());
        proto_changes.push(proto::EventReviewChange {
            target: Some(proto::EventWorkflowTarget {
                source_id: camera_id,
                event_id,
            }),
            expected_revision: item.expected_revision,
            reviewed: item.reviewed,
            dismissed: item.dismissed,
        });
    }
    camera_ids.sort_unstable();
    camera_ids.dedup();
    ctx.require_data_management(&camera_ids)?;
    let result = event_workflow::dispatch(
        ctx.state,
        &ctx.identity.principal,
        proto::EventWorkflowCommand {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
            expected_actor_id: String::new(),
            action: Some(proto::event_workflow_command::Action::Review(
                proto::MutateEventReviews {
                    changes: proto_changes,
                },
            )),
        },
    )
    .map_err(ToolError::from_control)?;
    let proto::ok::Result::EventWorkflowResult(workflow_result) = result else {
        return Err(ToolError::internal("unexpected event triage response"));
    };
    let states = workflow_result
        .states
        .into_iter()
        .map(proto_workflow_state_json)
        .collect::<Vec<_>>();
    ctx.audit("mcp_triage_events", None, "success");
    Ok(ToolCallResult::json(json!({
        "actor_id": workflow_result.actor_id,
        "count": states.len(),
        "states": states,
    })))
}

/// Lists, creates/updates, or removes shared event bookmarks.
pub(super) fn tool_manage_event_bookmarks(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    let parsed: ManageEventBookmarksArgs =
        parse_args(&args, "manage_event_bookmarks").map_err(ToolError::from_control)?;
    match parsed.action.as_str() {
        "list" => list_event_bookmarks(ctx, parsed),
        "set" => mutate_event_bookmark(ctx, parsed, true),
        "delete" => mutate_event_bookmark(ctx, parsed, false),
        _ => Err(ToolError::invalid_params(
            "manage_event_bookmarks action must be list, set, or delete",
        )),
    }
}

fn list_event_bookmarks(
    ctx: &McpContext<'_>,
    parsed: ManageEventBookmarksArgs,
) -> Result<ToolCallResult, ToolError> {
    let page_size = parsed.page_size.unwrap_or(BOOKMARK_PAGE_SIZE_DEFAULT);
    if !(1..=BOOKMARK_PAGE_SIZE_MAX).contains(&page_size) {
        return Err(ToolError::invalid_params(
            "page_size must be between 1 and 16",
        ));
    }
    let (start_ms, end_ms, inner_token) = resolve_bookmark_window_and_cursor(
        ctx.state,
        parsed.start_ms,
        parsed.end_ms,
        parsed.page_token.as_deref(),
    )
    .map_err(ToolError::from_control)?;
    let mut source_ids = parsed.camera_ids;
    if let Some(id) = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        source_ids.push(id.to_owned());
    }
    source_ids.sort_unstable();
    source_ids.dedup();
    let result = event_workflow::dispatch(
        ctx.state,
        &ctx.identity.principal,
        proto::EventWorkflowCommand {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
            expected_actor_id: String::new(),
            action: Some(proto::event_workflow_command::Action::ListBookmarks(
                proto::ListEventBookmarks {
                    source_ids,
                    start_ms,
                    end_ms,
                    by_me: parsed.by_me,
                    page_size,
                    page_token: inner_token.unwrap_or_default(),
                },
            )),
        },
    )
    .map_err(ToolError::from_control)?;
    let proto::ok::Result::EventWorkflowResult(workflow_result) = result else {
        return Err(ToolError::internal("unexpected event bookmarks response"));
    };
    let next_page_token = seal_next_bookmark_token(
        ctx.state,
        start_ms,
        end_ms,
        (!workflow_result.next_page_token.is_empty()).then_some(workflow_result.next_page_token),
    )
    .map_err(ToolError::from_control)?;
    let bookmarks = workflow_result
        .states
        .into_iter()
        .map(proto_workflow_state_json)
        .collect::<Vec<_>>();
    ctx.audit("mcp_list_event_bookmarks", None, "success");
    Ok(ToolCallResult::json(json!({
        "action": "list",
        "actor_id": workflow_result.actor_id,
        "start_ms": start_ms,
        "end_ms": end_ms,
        "count": bookmarks.len(),
        "total": workflow_result.total,
        "next_page_token": next_page_token,
        "bookmarks": bookmarks,
    })))
}

fn mutate_event_bookmark(
    ctx: &McpContext<'_>,
    parsed: ManageEventBookmarksArgs,
    active: bool,
) -> Result<ToolCallResult, ToolError> {
    let camera_id = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::invalid_params("camera_id is required"))?
        .to_owned();
    let event_id = parsed
        .event_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ToolError::invalid_params("event_id is required"))?
        .to_owned();
    ctx.require_data_management(std::slice::from_ref(&camera_id))?;
    let result = event_workflow::dispatch(
        ctx.state,
        &ctx.identity.principal,
        proto::EventWorkflowCommand {
            local_workspace_id: ctx.local_workspace_id().to_owned(),
            expected_actor_id: String::new(),
            action: Some(proto::event_workflow_command::Action::Bookmark(
                proto::EventBookmarkChange {
                    target: Some(proto::EventWorkflowTarget {
                        source_id: camera_id,
                        event_id: event_id.clone(),
                    }),
                    expected_revision: parsed.expected_revision,
                    active,
                    note: parsed.note.unwrap_or_default(),
                },
            )),
        },
    )
    .map_err(ToolError::from_control)?;
    let proto::ok::Result::EventWorkflowResult(workflow_result) = result else {
        return Err(ToolError::internal("unexpected event bookmark response"));
    };
    let state = workflow_result
        .states
        .into_iter()
        .next()
        .map(proto_workflow_state_json)
        .ok_or_else(|| ToolError::internal("event bookmark response missing state"))?;
    let action_label = if active { "set" } else { "delete" };
    ctx.audit("mcp_manage_event_bookmarks", Some(&event_id), "success");
    Ok(ToolCallResult::json(json!({
        "action": action_label,
        "actor_id": workflow_result.actor_id,
        "state": state,
    })))
}

fn resolve_bookmark_window_and_cursor(
    state: &ServerState,
    raw_start: Option<i64>,
    raw_end: Option<i64>,
    raw_token: Option<&str>,
) -> Result<(i64, i64, Option<String>), ControlCommandError> {
    if let Some(token) = raw_token.map(str::trim).filter(|value| !value.is_empty()) {
        if token.len() > EVENT_SEARCH_PAGE_TOKEN_BYTES_MAX {
            return Err(invalid("page_token exceeds 4096 bytes"));
        }
        let opened = open_event_page_token(state, token)?;
        let decoded: McpBookmarkPageCursor = serde_json::from_str(&opened)
            .map_err(|_| invalid("bookmark page_token is malformed"))?;
        if decoded.v != 1 || decoded.start_ms >= decoded.end_ms {
            return Err(invalid("bookmark page_token is malformed"));
        }
        if let Some(start) = raw_start
            && start != decoded.start_ms
        {
            return Err(invalid(
                "start_ms does not match the window sealed in page_token",
            ));
        }
        if let Some(end) = raw_end
            && end != decoded.end_ms
        {
            return Err(invalid(
                "end_ms does not match the window sealed in page_token",
            ));
        }
        return Ok((decoded.start_ms, decoded.end_ms, Some(decoded.cursor)));
    }
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let end_ms = raw_end.unwrap_or(now_ms);
    let start_ms =
        raw_start.unwrap_or_else(|| end_ms.saturating_sub(BOOKMARK_LIST_WINDOW_DEFAULT_MS));
    if start_ms >= end_ms {
        return Err(invalid("start_ms must precede end_ms"));
    }
    if end_ms.saturating_sub(start_ms) > EVENT_SEARCH_WINDOW_MAX_MS {
        return Err(invalid("bookmark date range must fit within 31 days"));
    }
    Ok((start_ms, end_ms, None))
}

fn seal_next_bookmark_token(
    state: &ServerState,
    start_ms: i64,
    end_ms: i64,
    cursor: Option<String>,
) -> Result<Option<String>, ControlCommandError> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let encoded = serde_json::to_string(&McpBookmarkPageCursor {
        v: 1,
        start_ms,
        end_ms,
        cursor,
    })
    .map_err(|_| invalid("failed to encode bookmark page cursor"))?;
    seal_event_page_token(state, encoded).map(Some)
}

fn proto_workflow_state_json(state: proto::EventWorkflowState) -> Value {
    let target = state.target.as_ref();
    json!({
        "camera_id": target.map(|t| t.source_id.as_str()),
        "event_id": target.map(|t| t.event_id.as_str()),
        "reviewed": state.reviewed,
        "dismissed": state.dismissed,
        "review_revision": state.review_revision,
        "reviewed_at_ms": state.reviewed_at_ms,
        "dismissed_at_ms": state.dismissed_at_ms,
        "updated_at_ms": state.updated_at_ms,
        "event_present": state.event_present,
        "media_available": state.media_available,
        "source_available": state.source_available,
        "bookmark": state.bookmark.map(|bookmark| json!({
            "active": bookmark.active,
            "note": bookmark.note,
            "revision": bookmark.revision,
            "created_by": bookmark.created_by,
            "created_at_ms": bookmark.created_at_ms,
            "updated_by": bookmark.updated_by,
            "updated_at_ms": bookmark.updated_at_ms,
            "event_start_ms": bookmark.event_start_ms,
            "event_kind": bookmark.event_kind,
            "audit": bookmark.audit.into_iter().map(|entry| json!({
                "revision": entry.revision,
                "actor_id": entry.actor_id,
                "occurred_at_ms": entry.occurred_at_ms,
                "action": entry.action,
            })).collect::<Vec<_>>(),
        })),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_metadata_search(
    state: &ServerState,
    catalog: &crate::storage::RecordingCatalogHandle,
    principal: &ApiPrincipal,
    access: &CameraAccess,
    parsed: &SearchEventsArgs,
    mut source_ids: Vec<String>,
    start_ms: i64,
    end_ms: i64,
    limit: usize,
    page_token: Option<String>,
) -> Result<EventSearchPage, ControlCommandError> {
    let mut text = parse_optional_text(parsed.query.as_deref(), parsed.text.as_deref())?;
    if let Some(raw_text) = text.as_deref() {
        let candidate_sources = if source_ids.is_empty() {
            camera_access::query_cameras(state, access, &[])?
                .into_iter()
                .map(|camera| camera.info.id)
                .collect()
        } else {
            source_ids.clone()
        };
        let normalized = normalize_camera_query_text(raw_text);
        let matched = matching_camera_source_ids(state, &candidate_sources, &normalized);
        if !matched.is_empty() {
            source_ids = matched;
            text = None;
        }
    }
    let query = EventMetadataQuery {
        event_ids: validate_bounded_list(&parsed.event_ids, "event_ids", EVENT_SEARCH_IDS_MAX)?,
        source_ids,
        event_types: validate_bounded_list(
            &parsed.event_types,
            "event_types",
            EVENT_SEARCH_TYPES_MAX,
        )?,
        origins: parse_origins(&parsed.origins)?,
        zones: validate_bounded_list(&parsed.zones, "zones", EVENT_SEARCH_ZONES_MAX)?,
        include_missing_zone: parsed.include_missing_zone,
        minimum_confidence: parse_min_confidence(parsed.min_confidence)?,
        confidence_bands: parse_confidence_bands(&parsed.confidence_bands)?,
        image: parse_image_filter(parsed.image_filter.as_deref())?,
        text,
        stream_id: parse_stream_id(parsed.stream_id.as_deref())?,
        start_time_ms: start_ms,
        end_time_ms: end_ms,
        preview_before_ms: DEFAULT_PREVIEW_BEFORE_MS,
        preview_after_ms: DEFAULT_PREVIEW_AFTER_MS,
        page_size: u32::try_from(limit).unwrap_or(100),
        page_token,
        include_preview_keyframes: false,
        workflow: parse_workflow_filter(
            principal,
            parsed.workflow.as_ref(),
            parsed.include_workflow_counts,
        )?,
    };
    EventSearch::new(catalog.clone())
        .search_metadata(query)
        .map_err(|error| event_search_error("search events", error))
}

#[allow(clippy::too_many_arguments)]
fn run_advanced_search(
    state: &ServerState,
    catalog: &crate::storage::RecordingCatalogHandle,
    principal: &ApiPrincipal,
    access: &CameraAccess,
    parsed: &SearchEventsArgs,
    source_ids: Vec<String>,
    start_ms: i64,
    end_ms: i64,
    limit: usize,
    page_token: Option<String>,
) -> Result<EventSearchPage, ControlCommandError> {
    if !parsed.event_ids.is_empty() {
        return Err(invalid(
            "event_ids cannot be combined with object_classes or search_field",
        ));
    }
    if !parsed.confidence_bands.is_empty() {
        return Err(invalid(
            "confidence_bands cannot be combined with object_classes or search_field; use min_confidence",
        ));
    }
    let expr = build_advanced_expression(parsed, &source_ids)?;
    let expression =
        validate_expression(EXPRESSION_VERSION, &expr).map_err(|error| invalid(error.message()))?;
    let hash = canonical_hash(EXPRESSION_VERSION, &expression);
    let summary = summarize_expression(&expression);
    let (authorized_cameras, camera_groups) = authorized_advanced_scope(state, access);
    let workflow = parse_workflow_filter(
        principal,
        parsed.workflow.as_ref(),
        parsed.include_workflow_counts,
    )?;
    let workflow_actor = workflow.as_ref().map(|item| item.actor_id.clone());
    let query = EventAdvancedSearchQuery {
        expression_version: EXPRESSION_VERSION,
        expression,
        canonical_hash: hash,
        normalized_summary: summary,
        authorized_cameras,
        camera_groups,
        stream_id: parse_stream_id(parsed.stream_id.as_deref())?,
        start_time_ms: start_ms,
        end_time_ms: end_ms,
        preview_before_ms: DEFAULT_PREVIEW_BEFORE_MS,
        preview_after_ms: DEFAULT_PREVIEW_AFTER_MS,
        page_size: u32::try_from(limit).unwrap_or(100),
        page_token,
        include_preview_keyframes: false,
        workflow,
        workflow_actor,
        semantic: None,
        policy_revision: 1,
        is_admin: principal.role == crate::access::AccessRole::Administrator,
        max_candidates: MAX_ADVANCED_CANDIDATES,
        cancelled: None,
    };
    EventSearch::new(catalog.clone())
        .search_advanced(query)
        .map_err(|error| event_search_error("search events", error))
}

fn build_advanced_expression(
    parsed: &SearchEventsArgs,
    source_ids: &[String],
) -> Result<Expression<PredicateInput>, ControlCommandError> {
    let mut clauses = Vec::new();
    if !source_ids.is_empty() {
        clauses.push(Expression::Predicate(PredicateInput::Label(
            LabelField::Camera,
            source_ids.to_vec(),
        )));
    }
    let event_types =
        validate_bounded_list(&parsed.event_types, "event_types", EVENT_SEARCH_TYPES_MAX)?;
    if !event_types.is_empty() {
        clauses.push(Expression::Predicate(PredicateInput::Label(
            LabelField::Kind,
            event_types,
        )));
    }
    let origins = parse_origins(&parsed.origins)?;
    if !origins.is_empty() {
        clauses.push(Expression::Predicate(PredicateInput::Origin(origins)));
    }
    append_zone_and_quality_clauses(parsed, &mut clauses)?;
    append_object_and_text_clauses(parsed, &mut clauses)?;
    if clauses.len() == 1 {
        Ok(clauses.remove(0))
    } else {
        Ok(Expression::And(clauses))
    }
}

fn append_zone_and_quality_clauses(
    parsed: &SearchEventsArgs,
    clauses: &mut Vec<Expression<PredicateInput>>,
) -> Result<(), ControlCommandError> {
    let zones = validate_bounded_list(&parsed.zones, "zones", EVENT_SEARCH_ZONES_MAX)?;
    match (!zones.is_empty(), parsed.include_missing_zone) {
        (true, true) => clauses.push(Expression::Or(vec![
            Expression::Predicate(PredicateInput::Label(LabelField::Zone, zones)),
            Expression::Predicate(PredicateInput::MissingZone),
        ])),
        (true, false) => clauses.push(Expression::Predicate(PredicateInput::Label(
            LabelField::Zone,
            zones,
        ))),
        (false, true) => clauses.push(Expression::Predicate(PredicateInput::MissingZone)),
        (false, false) => {}
    }
    if let Some(min_conf) = parse_min_confidence(parsed.min_confidence)? {
        clauses.push(Expression::Predicate(PredicateInput::Confidence(
            ConfidenceComparison::AtLeast,
            min_conf,
        )));
    }
    match parse_image_filter(parsed.image_filter.as_deref())? {
        EventImageFilter::Any => {}
        EventImageFilter::WithImage => {
            clauses.push(Expression::Predicate(PredicateInput::HasImage));
        }
        EventImageFilter::WithoutImage => clauses.push(Expression::Not(Box::new(
            Expression::Predicate(PredicateInput::HasImage),
        ))),
    }
    Ok(())
}

fn append_object_and_text_clauses(
    parsed: &SearchEventsArgs,
    clauses: &mut Vec<Expression<PredicateInput>>,
) -> Result<(), ControlCommandError> {
    let object_classes = validate_bounded_list(
        &parsed.object_classes,
        "object_classes",
        EVENT_SEARCH_OBJECT_CLASSES_MAX,
    )?;
    if !object_classes.is_empty() {
        let mut class_branches = Vec::with_capacity(object_classes.len() * 2);
        for class_name in &object_classes {
            class_branches.push(Expression::Predicate(PredicateInput::Text {
                field: Some(EventSearchField::ObjectClass),
                prefix: class_name.clone(),
            }));
        }
        class_branches.push(Expression::Predicate(PredicateInput::Label(
            LabelField::Kind,
            object_classes,
        )));
        clauses.push(Expression::Or(class_branches));
    }
    if let Some(text) = parse_optional_text(parsed.query.as_deref(), parsed.text.as_deref())? {
        let field = parse_search_field(parsed.search_field.as_deref())?;
        clauses.push(Expression::Predicate(PredicateInput::Text {
            field,
            prefix: text,
        }));
    } else if parsed
        .search_field
        .as_deref()
        .is_some_and(|field| field != "all")
    {
        return Err(invalid("search_field requires query or text"));
    }
    if clauses.is_empty() {
        return Err(invalid("advanced search requires at least one filter"));
    }
    Ok(())
}

type AuthorizedAdvancedScope = (Vec<String>, BTreeMap<String, BTreeSet<String>>);

fn authorized_advanced_scope(
    state: &ServerState,
    access: &CameraAccess,
) -> AuthorizedAdvancedScope {
    let mut cameras = Vec::new();
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in state.camera_entries() {
        if !access.allows(&entry.info.id) {
            continue;
        }
        let id = entry.info.id;
        for group_id in entry.groups {
            groups.entry(group_id).or_default().insert(id.clone());
        }
        cameras.push(id);
    }
    cameras.sort_unstable();
    cameras.dedup();
    (cameras, groups)
}

#[allow(clippy::too_many_arguments)]
fn build_search_response(
    catalog: &crate::storage::RecordingCatalogHandle,
    access: &CameraAccess,
    start_ms: i64,
    end_ms: i64,
    limit: usize,
    include_payload: bool,
    page: EventSearchPage,
    next_page_token: Option<String>,
) -> Result<Value, ControlCommandError> {
    let mut events = Vec::with_capacity(page.hits.len().min(limit));
    for hit in page
        .hits
        .into_iter()
        .filter(|h| access.allows(&h.source_id))
        .take(limit)
    {
        let payload = if include_payload {
            catalog
                .event_by_id(&hit.event_id)
                .ok()
                .flatten()
                .and_then(|event| event.payload)
                .map(Value::Object)
        } else {
            None
        };
        events.push(event_hit_json(hit, payload));
    }
    let mut response = json!({
        "start_ms": start_ms,
        "end_ms": end_ms,
        "limit": limit,
        "count": events.len(),
        "candidates_truncated": page.candidates_truncated,
        "next_page_token": next_page_token,
        "events": events,
    });
    if let Some(counts) = page.workflow_counts {
        response["workflow_counts"] = json!({
            "total": counts.total,
            "unreviewed": counts.unreviewed,
            "reviewed": counts.reviewed,
            "dismissed": counts.dismissed,
            "bookmarked": counts.bookmarked,
            "bookmarked_by_me": counts.bookmarked_by_me,
        });
    }
    if let Some(summary) = page.normalized_summary {
        response["normalized_summary"] = Value::String(summary);
    }
    Ok(response)
}

fn event_hit_json(hit: EventSearchHit, payload: Option<Value>) -> Value {
    let mut item = json!({
        "event_id": hit.event_id,
        "revision": hit.revision,
        "camera_id": hit.source_id,
        "event_type": hit.event_type,
        "origin": hit.origin,
        "start_time_ms": hit.start_time_ms,
        "end_time_ms": hit.end_time_ms,
        "confidence": hit.confidence,
        "bbox": hit.bbox,
        "bbox_attachment_id": hit.bbox_attachment_id,
        "zone": hit.zone,
        "text": hit.text,
        "has_image_attachment": hit.has_image_attachment,
        "image_available": hit.image_available,
        "canonical_attachment": hit.canonical_attachment.as_ref().map(attachment_json),
        "attachments": hit.attachments.iter().map(attachment_json).collect::<Vec<_>>(),
        "icon_key": hit.icon_key,
        "rejected_icon_key": hit.rejected_icon_key,
        "preview_start_ms": hit.preview_start_ms,
        "preview_end_ms": hit.preview_end_ms,
        "score": hit.score,
        "workflow": hit.workflow.map(workflow_state_json),
    });
    if let Some(raw_payload) = payload {
        item["payload"] = raw_payload;
    }
    item
}

fn attachment_json(attachment: &EventAttachment) -> Value {
    json!({
        "id": attachment.id,
        "attachment_type": attachment.attachment_type,
        "content_type": attachment.content_type,
        "byte_len": attachment.byte_len,
        "ordinal": attachment.ordinal,
        "timestamp_ms": attachment.timestamp_ms,
        "text": attachment.text,
    })
}

fn workflow_state_json(state: workflow::State) -> Value {
    json!({
        "reviewed": state.reviewed,
        "dismissed": state.dismissed,
        "review_revision": state.review_revision,
        "reviewed_at_ms": state.reviewed_at_ms,
        "dismissed_at_ms": state.dismissed_at_ms,
        "updated_at_ms": state.updated_at_ms,
        "bookmark": state.bookmark.map(|bookmark| json!({
            "active": bookmark.active,
            "note": bookmark.note,
            "revision": bookmark.revision,
            "created_by": bookmark.created_by,
            "created_at_ms": bookmark.created_at_ms,
            "updated_by": bookmark.updated_by,
            "updated_at_ms": bookmark.updated_at_ms,
        })),
    })
}

fn build_activity_query(
    ctx: &McpContext<'_>,
    access: &CameraAccess,
    parsed: ActivitySummaryArgs,
) -> Result<ActivitySummaryQuery, ControlCommandError> {
    let cfg = ctx.state.analytics.config();
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let end_ms = parsed.end_ms.unwrap_or(now_ms);
    let start_ms = parsed
        .start_ms
        .unwrap_or_else(|| end_ms.saturating_sub(ANALYTICS_WINDOW_DEFAULT_MS));
    if start_ms >= end_ms || end_ms.saturating_sub(start_ms) > MAX_RANGE_MS {
        return Err(invalid(
            "activity summary start_ms must precede end_ms within 10 years",
        ));
    }
    let max_ranked_rows = parsed.top_limit.unwrap_or(ANALYTICS_TOP_LIMIT_DEFAULT);
    if !(1..=ANALYTICS_TOP_LIMIT_MAX).contains(&max_ranked_rows) {
        return Err(invalid("top_limit must be between 1 and 32"));
    }
    if parsed.group_by.len() > ANALYTICS_GROUP_BY_MAX {
        return Err(invalid("group_by supports at most 4 dimensions"));
    }
    let filter = build_activity_filter(&ctx.identity.principal, access, &parsed)?;
    let group_by = parsed
        .group_by
        .iter()
        .map(|dim| parse_dimension(dim))
        .collect::<Result<Vec<_>, _>>()?;
    let (authorized_cameras, authorized_groups) =
        analytics::authorized_inventory(ctx.state, access);
    let mut query = ActivitySummaryQuery {
        start_time_ms: start_ms,
        end_time_ms: end_ms,
        timezone: parsed
            .timezone
            .filter(|tz| !tz.trim().is_empty())
            .unwrap_or_else(|| cfg.timezone.clone()),
        granularity: parse_granularity(parsed.granularity.as_deref())?,
        week_start: parse_week_start(parsed.week_start.as_deref(), cfg.week_start)?,
        filter,
        group_by,
        comparison: parse_comparison(parsed.comparison.as_deref())?,
        dense_buckets: parsed.dense_buckets,
        max_buckets: parsed.max_buckets.unwrap_or(ANALYTICS_MAX_BUCKETS_DEFAULT),
        max_series: parsed.max_series.unwrap_or(ANALYTICS_MAX_SERIES_DEFAULT),
        max_ranked_rows,
        include_heatmap: parsed.include_heatmap,
        now_ms,
        authorized_cameras,
        authorized_groups,
        group_policy_revision: 1,
    };
    query
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;
    Ok(query)
}

fn build_activity_filter(
    principal: &ApiPrincipal,
    access: &CameraAccess,
    parsed: &ActivitySummaryArgs,
) -> Result<ActivitySummaryFilter, ControlCommandError> {
    let mut source_ids = parsed.camera_ids.clone();
    if let Some(camera_id) = parsed
        .camera_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        source_ids.push(camera_id.to_owned());
    }
    source_ids.sort_unstable();
    source_ids.dedup();
    if !source_ids.is_empty() {
        camera_access::require_cameras(access, &source_ids)?;
    }
    Ok(ActivitySummaryFilter {
        source_ids: validate_bounded_list(&source_ids, "camera_ids", MAX_CAMERAS)?,
        group_ids: validate_bounded_list(&parsed.group_ids, "group_ids", MAX_FILTER_VALUES)?,
        event_types: validate_bounded_list(&parsed.event_types, "event_types", MAX_FILTER_VALUES)?,
        origins: parse_origins(&parsed.origins)?,
        zones: validate_bounded_list(&parsed.zones, "zones", MAX_FILTER_VALUES)?,
        include_missing_zone: parsed.include_missing_zone,
        confidence_bands: parse_confidence_bands(&parsed.confidence_bands)?,
        image: parse_image_filter(parsed.image_filter.as_deref())?,
        workflow: parse_workflow_filter(principal, parsed.workflow.as_ref(), false)?,
    })
}

fn saved_search_to_json(
    search: &proto::SavedEventSearchRecord,
) -> Result<Value, ControlCommandError> {
    let expression = search
        .expression
        .as_ref()
        .map(event_search_proto::proto_to_saved_doc)
        .transpose()?;
    let updated_at_ms = search
        .updated_at
        .as_ref()
        .map(|ts| ts.seconds.saturating_mul(1_000) + i64::from(ts.nanos / 1_000_000));
    Ok(json!({
        "search_id": search.search_id,
        "name": search.name,
        "revision": search.revision,
        "expression_version": search.expression_version,
        "expression": expression,
        "editable": search.editable,
        "tombstoned_references": search.tombstoned_references,
        "updated_at_ms": updated_at_ms,
    }))
}

fn resolve_event_window_and_cursor(
    state: &ServerState,
    explicit_start_ms: Option<i64>,
    explicit_end_ms: Option<i64>,
    raw_token: Option<&str>,
    expected_mode: PageCursorMode,
) -> Result<(i64, i64, Option<String>), ControlCommandError> {
    if let Some(token) = raw_token.map(str::trim).filter(|token| !token.is_empty()) {
        if token.len() > EVENT_SEARCH_PAGE_TOKEN_BYTES_MAX {
            return Err(invalid("event search page_token exceeds size limit"));
        }
        let unsealed = open_event_page_token(state, token)?;
        let parsed: McpEventPageCursor = serde_json::from_str(&unsealed)
            .map_err(|_| invalid("event search page_token is malformed"))?;
        if parsed.v != 1 || parsed.mode != expected_mode {
            return Err(invalid("event search page_token does not match this query"));
        }
        if explicit_start_ms.is_some_and(|start| start != parsed.start_ms)
            || explicit_end_ms.is_some_and(|end| end != parsed.end_ms)
        {
            return Err(invalid(
                "start_ms and end_ms must match the window sealed in page_token",
            ));
        }
        return Ok((parsed.start_ms, parsed.end_ms, Some(parsed.cursor)));
    }
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let end_ms = explicit_end_ms.unwrap_or(now_ms);
    let start_ms =
        explicit_start_ms.unwrap_or_else(|| end_ms.saturating_sub(EVENT_SEARCH_WINDOW_DEFAULT_MS));
    if start_ms >= end_ms {
        return Err(invalid("start_ms must precede end_ms"));
    }
    if end_ms.saturating_sub(start_ms) > EVENT_SEARCH_WINDOW_MAX_MS {
        return Err(invalid("event search window cannot exceed 31 days"));
    }
    Ok((start_ms, end_ms, None))
}

fn seal_next_page_token(
    state: &ServerState,
    mode: PageCursorMode,
    start_ms: i64,
    end_ms: i64,
    next_cursor: Option<String>,
) -> Result<Option<String>, ControlCommandError> {
    let Some(cursor) = next_cursor.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let payload = serde_json::to_string(&McpEventPageCursor {
        v: 1,
        mode,
        start_ms,
        end_ms,
        cursor,
    })
    .map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "failed to encode event search cursor",
        )
    })?;
    seal_event_page_token(state, payload).map(Some)
}

fn resolve_sources(
    state: &ServerState,
    access: &CameraAccess,
    camera_id: Option<&str>,
    camera_ids: &[String],
    source_id: Option<&str>,
    source_ids: &[String],
) -> Result<Vec<String>, ControlCommandError> {
    let mut requested = validate_bounded_list(camera_ids, "camera_ids", MAX_CAMERA_ACCESS_IDS)?;
    requested.extend(validate_bounded_list(
        source_ids,
        "source_ids",
        MAX_CAMERA_ACCESS_IDS,
    )?);
    if let Some(id) = camera_id.map(str::trim).filter(|id| !id.is_empty()) {
        requested.push(id.to_owned());
    }
    if let Some(id) = source_id.map(str::trim).filter(|id| !id.is_empty()) {
        requested.push(id.to_owned());
    }
    requested.sort_unstable();
    requested.dedup();
    if requested.len() > MAX_CAMERA_ACCESS_IDS {
        return Err(invalid("camera filter count exceeds limit"));
    }
    if !requested.is_empty() {
        camera_access::require_cameras(access, &requested)?;
        return Ok(requested);
    }
    if access.all_cameras {
        return Ok(Vec::new());
    }
    let mut allowed = access.camera_ids.clone();
    allowed.extend(
        camera_access::query_cameras(state, access, &[])?
            .into_iter()
            .map(|camera| camera.info.id),
    );
    allowed.sort_unstable();
    allowed.dedup();
    Ok(allowed)
}

fn parse_args<T: for<'de> Deserialize<'de>>(
    args: &Value,
    tool_name: &str,
) -> Result<T, ControlCommandError> {
    let normalized = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(normalized)
        .map_err(|error| invalid(&format!("invalid {tool_name} arguments: {error}")))
}

fn validate_bounded_list(
    values: &[String],
    field: &str,
    max_len: usize,
) -> Result<Vec<String>, ControlCommandError> {
    if values.len() > max_len {
        return Err(invalid(&format!("{field} cannot exceed {max_len} entries")));
    }
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.len() > EVENT_SEARCH_QUERY_BYTES_MAX {
            return Err(invalid(&format!(
                "{field} entries must be 1 to {EVENT_SEARCH_QUERY_BYTES_MAX} UTF-8 bytes"
            )));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

fn parse_optional_text(
    query: Option<&str>,
    text: Option<&str>,
) -> Result<Option<String>, ControlCommandError> {
    let query = query.map(str::trim).filter(|value| !value.is_empty());
    let text = text.map(str::trim).filter(|value| !value.is_empty());
    if query.is_some() && text.is_some() {
        return Err(invalid("specify either query or text, not both"));
    }
    let Some(value) = query.or(text) else {
        return Ok(None);
    };
    if value.len() > EVENT_SEARCH_QUERY_BYTES_MAX {
        return Err(invalid("event search text cannot exceed 256 UTF-8 bytes"));
    }
    Ok(Some(value.to_owned()))
}

fn parse_stream_id(raw: Option<&str>) -> Result<String, ControlCommandError> {
    let stream = raw
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("main");
    if matches!(stream, "main" | "sub") {
        Ok(stream.to_owned())
    } else {
        Err(invalid("stream_id must be main or sub"))
    }
}

fn parse_search_field(raw: Option<&str>) -> Result<Option<EventSearchField>, ControlCommandError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some("all") => Ok(None),
        Some(other) => EventSearchField::parse(other).map(Some).ok_or_else(|| {
            invalid("search_field must be all, event_type, object_class, face_name, or text")
        }),
    }
}

fn parse_origins(values: &[String]) -> Result<Vec<EventSource>, ControlCommandError> {
    if values.len() > 4 {
        return Err(invalid("origins cannot exceed 4 entries"));
    }
    values
        .iter()
        .map(|raw| match raw.trim() {
            "camera" => Ok(EventSource::Camera),
            "keeppeek" => Ok(EventSource::KeepPeek),
            _ => Err(invalid("origins must contain camera or keeppeek")),
        })
        .collect()
}

fn parse_min_confidence(raw: Option<f64>) -> Result<Option<f64>, ControlCommandError> {
    match raw {
        None => Ok(None),
        Some(value) if value.is_finite() && (0.0..=1.0).contains(&value) => Ok(Some(value)),
        Some(_) => Err(invalid("min_confidence must be finite between 0.0 and 1.0")),
    }
}

fn parse_confidence_bands(values: &[String]) -> Result<Vec<ConfidenceBand>, ControlCommandError> {
    if values.len() > 4 {
        return Err(invalid("confidence_bands cannot exceed 4 entries"));
    }
    values
        .iter()
        .map(|raw| match raw.trim() {
            "unknown" => Ok(ConfidenceBand::Unknown),
            "low" => Ok(ConfidenceBand::Low),
            "medium" => Ok(ConfidenceBand::Medium),
            "high" => Ok(ConfidenceBand::High),
            _ => Err(invalid(
                "confidence_bands must contain unknown, low, medium, or high",
            )),
        })
        .collect()
}

fn parse_image_filter(raw: Option<&str>) -> Result<EventImageFilter, ControlCommandError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some("any") => Ok(EventImageFilter::Any),
        Some("with_image") => Ok(EventImageFilter::WithImage),
        Some("without_image") => Ok(EventImageFilter::WithoutImage),
        Some(_) => Err(invalid(
            "image_filter must be any, with_image, or without_image",
        )),
    }
}

fn parse_workflow_filter(
    principal: &ApiPrincipal,
    filter: Option<&WorkflowFilterArgs>,
    include_counts: bool,
) -> Result<Option<workflow::Query>, ControlCommandError> {
    if filter.is_none() && !include_counts {
        return Ok(None);
    }
    let workspace = if principal.is_local() {
        super::mcp::MCP_LOCAL_WORKSPACE_ID
    } else {
        ""
    };
    let actor_id = event_workflow::actor_id(principal, workspace)?;
    let Some(filter) = filter else {
        return Ok(Some(workflow::Query::new(actor_id)));
    };
    let review = match filter.review.as_deref().map(str::trim) {
        None | Some("" | "any") => workflow::ReviewFilter::Any,
        Some("unreviewed") => workflow::ReviewFilter::Unreviewed,
        Some("reviewed") => workflow::ReviewFilter::Reviewed,
        Some("dismissed") => workflow::ReviewFilter::Dismissed,
        Some(_) => {
            return Err(invalid(
                "workflow.review must be any, unreviewed, reviewed, or dismissed",
            ));
        }
    };
    Ok(Some(workflow::Query {
        actor_id,
        review,
        bookmarked: filter.bookmarked,
        bookmarked_by_me: filter.bookmarked_by_me,
    }))
}

fn parse_granularity(raw: Option<&str>) -> Result<BucketGranularity, ControlCommandError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some("hour") => Ok(BucketGranularity::Hour),
        Some("day") => Ok(BucketGranularity::Day),
        Some("week") => Ok(BucketGranularity::Week),
        Some("month") => Ok(BucketGranularity::Month),
        Some("hour_of_day") => Ok(BucketGranularity::HourOfDay),
        Some("weekday_weekend") => Ok(BucketGranularity::WeekdayWeekend),
        Some(_) => Err(invalid(
            "granularity must be hour, day, week, month, hour_of_day, or weekday_weekend",
        )),
    }
}

fn parse_week_start(
    raw: Option<&str>,
    default: WeekStart,
) -> Result<WeekStart, ControlCommandError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some("monday") => Ok(WeekStart::Monday),
        Some("sunday") => Ok(WeekStart::Sunday),
        Some(_) => Err(invalid("week_start must be monday or sunday")),
    }
}

fn parse_dimension(raw: &str) -> Result<ActivityDimension, ControlCommandError> {
    match raw.trim() {
        "camera" => Ok(ActivityDimension::Camera),
        "group" => Ok(ActivityDimension::Group),
        "event_type" => Ok(ActivityDimension::EventType),
        "origin" => Ok(ActivityDimension::Origin),
        "zone" => Ok(ActivityDimension::Zone),
        "confidence_band" => Ok(ActivityDimension::ConfidenceBand),
        "image" => Ok(ActivityDimension::Image),
        "workflow" => Ok(ActivityDimension::Workflow),
        _ => Err(invalid(
            "group_by must contain camera, group, event_type, origin, zone, confidence_band, image, or workflow",
        )),
    }
}

fn parse_comparison(raw: Option<&str>) -> Result<ComparisonMode, ControlCommandError> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None | Some("none") => Ok(ComparisonMode::None),
        Some("previous_duration") => Ok(ComparisonMode::PreviousDuration),
        Some("previous_calendar") => Ok(ComparisonMode::PreviousCalendar),
        Some(_) => Err(invalid(
            "comparison must be none, previous_duration, or previous_calendar",
        )),
    }
}

fn empty_event_search_response(start_ms: i64, end_ms: i64, limit: usize) -> Value {
    json!({
        "start_ms": start_ms,
        "end_ms": end_ms,
        "limit": limit,
        "count": 0,
        "candidates_truncated": false,
        "next_page_token": null,
        "events": [],
    })
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{AccessRole, ClientClassification, ClientClassificationReason},
        cameras::{CameraConfig, CameraRecordingMode},
        config::Config,
        mcp::protocol::ERROR_FORBIDDEN,
        server::AuthenticatedApiRequest,
        storage::{RecordingCatalog, RecordingDemand, StorageConfig, metadata::TimelineEvent},
        webrtc::WebRtc,
    };
    use std::{
        collections::HashMap,
        net::{IpAddr, Ipv4Addr},
        path::PathBuf,
        time::{Duration, Instant},
    };

    struct TestFixture {
        dir: PathBuf,
        state: ServerState,
        router_tx: FacadeSender<RouterMessage>,
        catalog: Option<RecordingCatalog>,
        front_id: String,
        office_id: String,
    }

    impl Drop for TestFixture {
        fn drop(&mut self) {
            if let Some(catalog) = self.catalog.take() {
                catalog.shutdown();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn camera_config(ip: Ipv4Addr, name: &str) -> CameraConfig {
        CameraConfig {
            ip: IpAddr::V4(ip),
            name: Some(name.to_owned()),
            display_name: None,
            manufacturer: None,
            username: String::new(),
            password: String::new(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: crate::cameras::CameraBackend::Auto,
            transport: crate::cameras::CameraTransport::Tcp,
            events: Default::default(),
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::Off,
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        }
    }

    fn build_fixture(allow_data_management: bool, data_camera_ids: Vec<String>) -> TestFixture {
        let dir = std::env::temp_dir().join(format!("mcp-events-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let mut config = Config::default();
        config.mcp.enabled = true;
        config.mcp.allow_data_management = allow_data_management;
        config.mcp.data_camera_ids = data_camera_ids;
        config.storage.long_term_path = Some(dir.join("recordings").to_string_lossy().into_owned());
        config.storage.medium_term_path =
            Some(dir.join("recordings").to_string_lossy().into_owned());
        crate::config::write_private_file(
            &config_path,
            toml::to_string(&config).unwrap().as_bytes(),
        )
        .unwrap();
        let mut camera_configs = HashMap::new();
        camera_configs.insert(
            "exterior".to_owned(),
            vec![camera_config(Ipv4Addr::new(192, 0, 2, 20), "front-door")],
        );
        camera_configs.insert(
            "interior".to_owned(),
            vec![camera_config(Ipv4Addr::new(192, 0, 2, 21), "office")],
        );
        let storage = StorageConfig::from_toml(&config.storage);
        let catalog = RecordingCatalog::open(&dir.join("catalog.db")).unwrap();
        let state = ServerState::new(
            &config,
            &camera_configs,
            &HashMap::new(),
            &storage,
            RecordingDemand::new(Duration::ZERO),
            WebRtc::new(),
        )
        .with_camera_config_path(config_path)
        .with_recording_catalog(catalog.handle());
        let (_router, router_tx) = crate::runtime::Router::new().unwrap();
        let cameras = state.camera_entries();
        let front_id = cameras
            .iter()
            .find(|c| c.info.ip == "192.0.2.20")
            .unwrap()
            .info
            .id
            .clone();
        let office_id = cameras
            .iter()
            .find(|c| c.info.ip == "192.0.2.21")
            .unwrap()
            .info
            .id
            .clone();
        TestFixture {
            dir,
            state,
            router_tx,
            catalog: Some(catalog),
            front_id,
            office_id,
        }
    }

    fn local_admin_identity() -> AuthenticatedApiRequest {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        AuthenticatedApiRequest {
            principal: ApiPrincipal::local(ip),
            classification: ClientClassification {
                peer_address: ip,
                effective_address: ip,
                local: true,
                reason: ClientClassificationReason::DirectLocal,
            },
        }
    }

    fn scoped_user_identity(
        state: &ServerState,
        allowed_cameras: Vec<String>,
    ) -> AuthenticatedApiRequest {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let issued = state
            .access_manager
            .create_credential("mcp-events-viewer", None, AccessRole::User, None, now_ms)
            .unwrap();
        state
            .access_manager
            .set_camera_access(
                issued.metadata.id,
                issued.metadata.revision,
                CameraAccess {
                    all_cameras: false,
                    camera_ids: allowed_cameras,
                    group_ids: Vec::new(),
                },
            )
            .unwrap();
        let header = format!("Bearer {}", issued.access_key.canonical());
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let authenticated = state
            .access_manager
            .authenticate(ip, &[header.as_str()], now_ms, Instant::now())
            .unwrap();
        AuthenticatedApiRequest {
            principal: ApiPrincipal::credential(authenticated),
            classification: ClientClassification {
                peer_address: ip,
                effective_address: ip,
                local: true,
                reason: ClientClassificationReason::DirectLocal,
            },
        }
    }

    fn make_ctx<'a>(
        fixture: &'a TestFixture,
        identity: &'a AuthenticatedApiRequest,
        read_only_header: bool,
    ) -> McpContext<'a> {
        McpContext {
            state: &fixture.state,
            router_tx: &fixture.router_tx,
            identity,
            read_only_header,
            host_port: Some(8080),
            deadline: Instant::now() + Duration::from_secs(15),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_rich_event(
        catalog: &RecordingCatalog,
        id: &str,
        camera_id: &str,
        kind: &str,
        source: EventSource,
        start_time_ms: i64,
        confidence: f64,
        zone: Option<&str>,
        text: Option<&str>,
    ) {
        let mut payload = serde_json::Map::new();
        payload.insert("object_class".to_owned(), Value::String(kind.to_owned()));
        payload.insert("detector".to_owned(), Value::String("unit-test".to_owned()));
        catalog
            .handle()
            .insert_event(TimelineEvent {
                id: id.to_owned(),
                revision: 1,
                camera_id: camera_id.to_owned(),
                stream: Some("main".to_owned()),
                source,
                kind: kind.to_owned(),
                start_time_ms,
                end_time_ms: Some(start_time_ms + 2_000),
                confidence: Some(confidence),
                bbox: Some([0.1, 0.2, 0.5, 0.8]),
                bbox_attachment_id: Some("snap-1".to_owned()),
                zone: zone.map(str::to_owned),
                text: text.map(str::to_owned),
                payload: Some(payload),
                attachments: vec![EventAttachment {
                    id: "snap-1".to_owned(),
                    attachment_type: "snapshot".to_owned(),
                    content_type: "image/jpeg".to_owned(),
                    byte_len: Some(1234),
                    ordinal: 0,
                    timestamp_ms: Some(start_time_ms),
                    text: None,
                }],
                canonical_attachment_id: Some("snap-1".to_owned()),
                icon_key: kind.to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: None,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
    }

    fn tool_json(result: ToolCallResult) -> Value {
        result
            .structured_content
            .expect("tool result should carry structured JSON")
    }

    #[test]
    fn search_events_paginates_with_sealed_tokens_filters_objects_and_validates_inputs() {
        let fixture = build_fixture(false, Vec::new());
        let admin = local_admin_identity();
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let catalog = fixture.catalog.as_ref().unwrap();
        insert_rich_event(
            catalog,
            "evt-1",
            &fixture.front_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 60_000,
            0.94,
            Some("porch"),
            Some("delivery driver"),
        );
        insert_rich_event(
            catalog,
            "evt-2",
            &fixture.front_id,
            "vehicle",
            EventSource::Camera,
            now_ms - 50_000,
            0.88,
            Some("driveway"),
            Some("blue sedan"),
        );
        insert_rich_event(
            catalog,
            "evt-3",
            &fixture.office_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 40_000,
            0.61,
            None,
            None,
        );

        let page1 = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "limit": 2 }),
        )
        .unwrap();
        assert_eq!(page1["count"], 2);
        let token = page1["next_page_token"].as_str().unwrap().to_owned();
        let page2 = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "limit": 2, "page_token": token }),
        )
        .unwrap();
        assert_eq!(page2["count"], 1);
        assert!(page2["next_page_token"].is_null());
        assert_eq!(page1["start_ms"], page2["start_ms"]);
        assert_eq!(page1["end_ms"], page2["end_ms"]);

        let tampered = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "limit": 2, "page_token": format!("{token}x") }),
        )
        .unwrap_err();
        assert_eq!(tampered._http_status, 400);

        let mismatched_window = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "limit": 2, "start_ms": now_ms - 10_000, "page_token": token }),
        )
        .unwrap_err();
        assert_eq!(mismatched_window._http_status, 400);

        let unknown = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "bogus_filter": true }),
        )
        .unwrap_err();
        assert_eq!(unknown._http_status, 400);

        let payload_over_cap = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({ "limit": 11, "include_payload": true }),
        )
        .unwrap_err();
        assert_eq!(payload_over_cap._http_status, 400);

        let filtered = search_events(
            &fixture.state,
            &fixture.router_tx,
            &admin.principal,
            &json!({
                "object_classes": ["person"],
                "zones": ["porch"],
                "origins": ["keeppeek"],
                "min_confidence": 0.9,
                "include_payload": true,
                "include_workflow_counts": true,
                "limit": 5,
            }),
        )
        .unwrap();
        assert_eq!(filtered["count"], 1);
        let hit = &filtered["events"][0];
        assert_eq!(hit["event_id"], "evt-1");
        assert_eq!(hit["zone"], "porch");
        assert_eq!(hit["bbox"].as_array().unwrap().len(), 4);
        assert_eq!(hit["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(hit["payload"]["detector"], "unit-test");
        assert_eq!(filtered["workflow_counts"]["total"], 1);
    }

    #[test]
    fn activity_summary_computes_breakdowns_and_enforces_camera_scope() {
        let fixture = build_fixture(false, Vec::new());
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        let current_window_start = now_ms - 3_600_000;
        let catalog = fixture.catalog.as_ref().unwrap();
        insert_rich_event(
            catalog,
            "act-1",
            &fixture.front_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 1_200_000,
            0.92,
            Some("porch"),
            None,
        );
        insert_rich_event(
            catalog,
            "act-2",
            &fixture.office_id,
            "vehicle",
            EventSource::Camera,
            now_ms - 600_000,
            0.85,
            None,
            None,
        );

        let admin = local_admin_identity();
        let admin_ctx = make_ctx(&fixture, &admin, false);
        let admin_res = tool_json(
            tool_get_activity_summary(
                &admin_ctx,
                json!({
                    "start_ms": current_window_start,
                    "end_ms": now_ms,
                    "granularity": "hour",
                    "group_by": ["camera", "event_type"],
                    "comparison": "previous_duration",
                }),
            )
            .unwrap(),
        );
        assert_eq!(admin_res["totals"]["event_count"], 2);
        assert_eq!(admin_res["comparison"]["totals"]["event_count"], 0);
        assert_eq!(admin_res["by_camera"].as_array().unwrap().len(), 2);

        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);
        let viewer_res = tool_json(
            tool_get_activity_summary(
                &viewer_ctx,
                json!({
                    "start_ms": current_window_start,
                    "end_ms": now_ms,
                    "granularity": "hour",
                }),
            )
            .unwrap(),
        );
        assert_eq!(viewer_res["totals"]["event_count"], 1);

        let denied = tool_get_activity_summary(
            &viewer_ctx,
            json!({
                "camera_id": fixture.office_id,
                "start_ms": current_window_start,
                "end_ms": now_ms,
            }),
        )
        .unwrap_err();
        assert_eq!(denied.code, ERROR_FORBIDDEN);
    }

    #[test]
    fn saved_searches_enforce_data_management_gate_scope_readonly_and_lifecycle() {
        let locked = build_fixture(false, Vec::new());
        let admin = local_admin_identity();
        let locked_ctx = make_ctx(&locked, &admin, false);
        let expr = json!({
            "op": "predicate",
            "predicate": { "kind": "camera_ids", "values": [locked.front_id] }
        });
        let flag_off = tool_manage_saved_searches(
            &locked_ctx,
            json!({ "action": "save", "name": "Front only", "expression": expr }),
        )
        .unwrap_err();
        assert_eq!(flag_off.code, ERROR_FORBIDDEN);

        let fixture = build_fixture(true, Vec::new());
        let scoped_config = {
            let mut cfg = fixture.state.mcp.config();
            cfg.data_camera_ids = vec![fixture.front_id.clone()];
            cfg
        };
        fixture.state.mcp.apply_live_config(scoped_config);

        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);
        let viewer_save = tool_manage_saved_searches(
            &viewer_ctx,
            json!({
                "action": "save",
                "name": "Viewer attempt",
                "expression": {
                    "op": "predicate",
                    "predicate": { "kind": "event_types", "values": ["person"] }
                }
            }),
        )
        .unwrap_err();
        assert_eq!(viewer_save.code, ERROR_FORBIDDEN);

        let readonly_ctx = make_ctx(&fixture, &admin, true);
        let readonly_save = tool_manage_saved_searches(
            &readonly_ctx,
            json!({
                "action": "save",
                "name": "Readonly attempt",
                "expression": {
                    "op": "predicate",
                    "predicate": { "kind": "camera_ids", "values": [fixture.front_id] }
                }
            }),
        )
        .unwrap_err();
        assert_eq!(readonly_save.code, ERROR_FORBIDDEN);

        let admin_ctx = make_ctx(&fixture, &admin, false);
        let out_of_scope_cam = tool_manage_saved_searches(
            &admin_ctx,
            json!({
                "action": "save",
                "name": "Office denied",
                "expression": {
                    "op": "predicate",
                    "predicate": { "kind": "camera_ids", "values": [fixture.office_id] }
                }
            }),
        )
        .unwrap_err();
        assert_eq!(out_of_scope_cam.code, ERROR_FORBIDDEN);

        let out_of_scope_group = tool_manage_saved_searches(
            &admin_ctx,
            json!({
                "action": "save",
                "name": "Interior group denied",
                "expression": {
                    "op": "predicate",
                    "predicate": { "kind": "group_ids", "values": ["interior"] }
                }
            }),
        )
        .unwrap_err();
        assert_eq!(out_of_scope_group.code, ERROR_FORBIDDEN);

        let created = tool_json(
            tool_manage_saved_searches(
                &admin_ctx,
                json!({
                    "action": "save",
                    "name": "Front People",
                    "expression": {
                        "op": "and",
                        "children": [
                            { "op": "predicate", "predicate": { "kind": "camera_ids", "values": [fixture.front_id] } },
                            { "op": "predicate", "predicate": { "kind": "event_types", "values": ["person"] } }
                        ]
                    }
                }),
            )
            .unwrap(),
        );
        let search_id = created["search"]["search_id"].as_str().unwrap().to_owned();
        let revision = created["search"]["revision"].as_u64().unwrap();

        let listed = tool_json(tool_list_saved_searches(&admin_ctx, json!({})).unwrap());
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["searches"][0]["search_id"], search_id);

        let updated = tool_json(
            tool_manage_saved_searches(
                &admin_ctx,
                json!({
                    "action": "save",
                    "search_id": search_id,
                    "name": "Front People Updated",
                    "expected_revision": revision,
                    "expression": {
                        "op": "predicate",
                        "predicate": { "kind": "camera_ids", "values": [fixture.front_id] }
                    }
                }),
            )
            .unwrap(),
        );
        let next_revision = updated["search"]["revision"].as_u64().unwrap();
        assert!(next_revision > revision);

        let deleted = tool_json(
            tool_manage_saved_searches(
                &admin_ctx,
                json!({
                    "action": "delete",
                    "search_id": search_id,
                    "expected_revision": next_revision,
                }),
            )
            .unwrap(),
        );
        assert_eq!(deleted["deleted_search_id"], search_id);

        let after_delete = tool_json(tool_list_saved_searches(&admin_ctx, json!({})).unwrap());
        assert_eq!(after_delete["count"], 0);

        let audit = fixture.state.access_manager.list_audit(64);
        assert!(
            audit
                .iter()
                .any(|entry| entry.action == "mcp_manage_saved_searches")
        );
    }

    #[test]
    fn triage_and_event_bookmarks_enforce_gates_scope_cas_and_lifecycle() {
        let locked = build_fixture(false, Vec::new());
        let now_ms = i64::try_from(unix_time_ms()).unwrap();
        insert_rich_event(
            locked.catalog.as_ref().unwrap(),
            "tri-locked",
            &locked.front_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 10_000,
            0.9,
            None,
            None,
        );
        let admin = local_admin_identity();
        let locked_ctx = make_ctx(&locked, &admin, false);
        assert_eq!(
            tool_triage_events(
                &locked_ctx,
                json!({
                    "changes": [{
                        "camera_id": locked.front_id,
                        "event_id": "tri-locked",
                        "reviewed": true
                    }]
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_event_bookmarks(
                &locked_ctx,
                json!({
                    "action": "set",
                    "camera_id": locked.front_id,
                    "event_id": "tri-locked",
                    "note": "flagged"
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );

        let fixture = build_fixture(true, Vec::new());
        let mut cfg = fixture.state.mcp.config();
        cfg.data_camera_ids = vec![fixture.front_id.clone()];
        fixture.state.mcp.apply_live_config(cfg);
        insert_rich_event(
            fixture.catalog.as_ref().unwrap(),
            "tri-1",
            &fixture.front_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 20_000,
            0.95,
            Some("porch"),
            None,
        );
        insert_rich_event(
            fixture.catalog.as_ref().unwrap(),
            "tri-office",
            &fixture.office_id,
            "person",
            EventSource::KeepPeek,
            now_ms - 15_000,
            0.91,
            None,
            None,
        );

        let viewer = scoped_user_identity(&fixture.state, vec![fixture.front_id.clone()]);
        let viewer_ctx = make_ctx(&fixture, &viewer, false);
        assert_eq!(
            tool_triage_events(
                &viewer_ctx,
                json!({
                    "changes": [{
                        "camera_id": fixture.front_id,
                        "event_id": "tri-1",
                        "reviewed": true
                    }]
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_event_bookmarks(
                &viewer_ctx,
                json!({
                    "action": "set",
                    "camera_id": fixture.front_id,
                    "event_id": "tri-1",
                    "note": "viewer denied"
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );

        let readonly_ctx = make_ctx(&fixture, &admin, true);
        assert_eq!(
            tool_triage_events(
                &readonly_ctx,
                json!({
                    "changes": [{
                        "camera_id": fixture.front_id,
                        "event_id": "tri-1",
                        "reviewed": true
                    }]
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_event_bookmarks(
                &readonly_ctx,
                json!({
                    "action": "set",
                    "camera_id": fixture.front_id,
                    "event_id": "tri-1",
                    "note": "readonly denied"
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );

        let admin_ctx = make_ctx(&fixture, &admin, false);
        assert_eq!(
            tool_triage_events(
                &admin_ctx,
                json!({
                    "changes": [{
                        "camera_id": fixture.office_id,
                        "event_id": "tri-office",
                        "reviewed": true
                    }]
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );
        assert_eq!(
            tool_manage_event_bookmarks(
                &admin_ctx,
                json!({
                    "action": "set",
                    "camera_id": fixture.office_id,
                    "event_id": "tri-office",
                    "note": "out of scope"
                })
            )
            .unwrap_err()
            .code,
            ERROR_FORBIDDEN
        );

        let triaged = tool_json(
            tool_triage_events(
                &admin_ctx,
                json!({
                    "changes": [{
                        "camera_id": fixture.front_id,
                        "event_id": "tri-1",
                        "expected_revision": 0,
                        "reviewed": true,
                        "dismissed": false
                    }]
                }),
            )
            .unwrap(),
        );
        assert_eq!(triaged["count"], 1);
        assert_eq!(triaged["states"][0]["reviewed"], true);
        let review_rev = triaged["states"][0]["review_revision"].as_u64().unwrap();
        assert!(review_rev > 0);

        let conflict = tool_triage_events(
            &admin_ctx,
            json!({
                "changes": [{
                    "camera_id": fixture.front_id,
                    "event_id": "tri-1",
                    "expected_revision": 0,
                    "reviewed": true,
                    "dismissed": true
                }]
            }),
        )
        .unwrap_err();
        assert_eq!(conflict.code, crate::mcp::protocol::ERROR_CONFLICT);

        let bookmarked = tool_json(
            tool_manage_event_bookmarks(
                &admin_ctx,
                json!({
                    "action": "set",
                    "camera_id": fixture.front_id,
                    "event_id": "tri-1",
                    "expected_revision": 0,
                    "note": "delivery person at porch"
                }),
            )
            .unwrap(),
        );
        assert_eq!(bookmarked["state"]["bookmark"]["active"], true);
        assert_eq!(
            bookmarked["state"]["bookmark"]["note"],
            "delivery person at porch"
        );
        let bookmark_rev = bookmarked["state"]["bookmark"]["revision"]
            .as_u64()
            .unwrap();

        let listed_admin = tool_json(
            tool_manage_event_bookmarks(&readonly_ctx, json!({ "action": "list" })).unwrap(),
        );
        assert_eq!(listed_admin["count"], 1);
        assert_eq!(listed_admin["bookmarks"][0]["event_id"], "tri-1");

        let listed_viewer = tool_json(
            tool_manage_event_bookmarks(&viewer_ctx, json!({ "action": "list" })).unwrap(),
        );
        assert_eq!(listed_viewer["count"], 1);

        let deleted = tool_json(
            tool_manage_event_bookmarks(
                &admin_ctx,
                json!({
                    "action": "delete",
                    "camera_id": fixture.front_id,
                    "event_id": "tri-1",
                    "expected_revision": bookmark_rev
                }),
            )
            .unwrap(),
        );
        assert_eq!(deleted["state"]["bookmark"]["active"], false);

        let after_delete = tool_json(
            tool_manage_event_bookmarks(&admin_ctx, json!({ "action": "list" })).unwrap(),
        );
        assert_eq!(after_delete["count"], 0);

        let audit = fixture.state.access_manager.list_audit(64);
        assert!(audit.iter().any(|e| e.action == "mcp_triage_events"));
        assert!(
            audit
                .iter()
                .any(|e| e.action == "mcp_manage_event_bookmarks")
        );
    }
}
