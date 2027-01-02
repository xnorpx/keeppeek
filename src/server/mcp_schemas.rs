//! Complete MCP JSON Schema definitions for KeepPeek MCP tools.
//!
//! Every tool declares explicit parameter properties, types, bounds, enums, and
//! secret-reference constraints so LLM clients can construct valid requests
//! without guessing hidden field names.

use crate::mcp::protocol::{ToolAnnotations, ToolDefinition};
use serde_json::{Value, json};

const SECRET_REF_PATTERN: &str = r"^\{secret:[A-Z_][A-Z0-9_]*(\|url)?\}$";
const SECRET_KEY_PATTERN: &str = r"^[A-Z_][A-Z0-9_]*$";

/// Returns the tool definitions visible to the caller's role.
pub(super) fn tool_definitions(is_admin: bool) -> Vec<ToolDefinition> {
    let mut tools = user_tool_definitions();
    if !is_admin {
        return tools;
    }
    tools.extend(admin_read_tool_definitions());
    tools.extend(admin_diagnostics_tool_definitions());
    tools.extend(admin_onboarding_tool_definitions());
    tools.extend(admin_camera_debug_tool_definitions());
    tools.extend(admin_config_write_tool_definitions());
    tools.extend(admin_management_write_tool_definitions());
    tools.extend(admin_data_management_tool_definitions());
    tools.extend(admin_maintenance_tool_definitions());
    tools
}

fn tool_def(
    name: &str,
    description: &str,
    input_schema: Value,
    annotations: ToolAnnotations,
) -> ToolDefinition {
    ToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema,
        annotations,
    }
}

fn user_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "get_server_health",
            "Read canonical KeepPeek server and camera health (filtered to permitted cameras for User role).",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "search_events",
            "Search stored timeline events with structured object, zone, confidence, workflow, and HMAC-sealed pagination filters.",
            search_events_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_activity_summary",
            "Compute bounded hourly, daily, or weekly event analytics, camera and type breakdowns, and period comparisons across permitted cameras.",
            activity_summary_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_saved_searches",
            "List saved event searches owned by the authenticated caller.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_recording_coverage",
            "Inspect recorded intervals and coverage gaps for permitted cameras over a bounded time window.",
            recording_coverage_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_camera_snapshot",
            "Capture one privacy-gated, downscaled JPEG snapshot for a permitted camera when [mcp].allow_snapshots is true. Size is bounded by [mcp].max_snapshot_bytes.",
            json!({
                "type": "object",
                "required": ["camera_id"],
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "source_preference": {
                        "type": "string",
                        "enum": ["auto", "live", "isapi", "dahua", "onvif", "reolink", "latest_event"]
                    }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_timeline_frame",
            "Extract one privacy-gated, downscaled JPEG frame from recorded main or sub footage near timestamp_ms when [mcp].allow_snapshots is true.",
            timeline_frame_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "sample_timeline_frames",
            "Sample up to [mcp].max_timeline_sample_frames downscaled JPEG frames evenly across a recorded window when [mcp].allow_snapshots is true.",
            sample_timeline_frames_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_recording_segments",
            "List paginated recorded catalog segments for one permitted camera with timestamps, byte sizes, finalized, protected, pinned, archive, and optional codec metadata.",
            recording_segments_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_exports",
            "List media export jobs owned by the caller across permitted cameras.",
            json!({
                "type": "object",
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "status": { "type": "string", "enum": ["running", "ready", "failed", "cancelled", "expired"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_export_status",
            "Inspect status, progress, file name, and SHA-256 provenance for one owned export job.",
            json!({
                "type": "object",
                "required": ["export_id"],
                "properties": {
                    "export_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_operational_events",
            "List recent operational camera outage and recovery events filtered to permitted cameras.",
            json!({
                "type": "object",
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_event_snapshot",
            "Retrieve one privacy-gated, downscaled still JPEG thumbnail for a recorded event on a permitted camera when [mcp].allow_snapshots is true. Never returns video.",
            json!({
                "type": "object",
                "required": ["camera_id"],
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "event_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_privacy_status",
            "Read privacy mode status, schedule, and active override state for permitted cameras.",
            json!({
                "type": "object",
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "manage_event_bookmarks",
            "List shared event bookmarks (read-only for permitted cameras) or set/delete a bookmark note (requires Administrator role, [mcp].allow_data_management = true, data_camera_ids scope, and writable MCP).",
            manage_event_bookmarks_schema(),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "manage_retention_pins",
            "List retention pins (read-only for permitted cameras) or create/delete a pin protecting a recording window from automatic cleanup (requires Administrator role, [mcp].allow_data_management = true, data_camera_ids scope, and writable MCP).",
            manage_retention_pins_schema(),
            ToolAnnotations::write(false, false),
        ),
    ]
}

fn search_events_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "camera_id": { "type": "string" },
            "camera_ids": { "type": "array", "maxItems": 127, "items": { "type": "string" } },
            "source_id": { "type": "string" },
            "source_ids": { "type": "array", "maxItems": 127, "items": { "type": "string" } },
            "event_ids": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "event_types": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "object_classes": { "type": "array", "maxItems": 32, "items": { "type": "string" } },
            "origins": { "type": "array", "maxItems": 4, "items": { "type": "string", "enum": ["camera", "keeppeek"] } },
            "zones": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "include_missing_zone": { "type": "boolean" },
            "min_confidence": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
            "confidence_bands": { "type": "array", "maxItems": 4, "items": { "type": "string", "enum": ["unknown", "low", "medium", "high"] } },
            "image_filter": { "type": "string", "enum": ["any", "with_image", "without_image"] },
            "workflow": workflow_filter_schema(),
            "query": { "type": "string", "maxLength": 256 },
            "text": { "type": "string", "maxLength": 256 },
            "search_field": { "type": "string", "enum": ["all", "event_type", "object_class", "face_name", "text"] },
            "stream_id": { "type": "string", "enum": ["main", "sub"] },
            "start_ms": { "type": "integer" },
            "end_ms": { "type": "integer" },
            "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
            "page_token": { "type": "string", "maxLength": 4096 },
            "include_workflow_counts": { "type": "boolean" },
            "include_payload": { "type": "boolean", "description": "Include raw event payload JSON when limit <= 10." }
        },
        "additionalProperties": false
    })
}

fn workflow_filter_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "review": { "type": "string", "enum": ["any", "unreviewed", "reviewed", "dismissed"] },
            "bookmarked": { "type": "boolean" },
            "bookmarked_by_me": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn activity_summary_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "start_ms": { "type": "integer" },
            "end_ms": { "type": "integer" },
            "granularity": { "type": "string", "enum": ["hour", "day", "week", "month", "hour_of_day", "weekday_weekend"] },
            "timezone": { "type": "string", "maxLength": 128 },
            "week_start": { "type": "string", "enum": ["monday", "sunday"] },
            "camera_id": { "type": "string" },
            "camera_ids": { "type": "array", "maxItems": 127, "items": { "type": "string" } },
            "group_ids": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "event_types": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "origins": { "type": "array", "maxItems": 4, "items": { "type": "string", "enum": ["camera", "keeppeek"] } },
            "zones": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "include_missing_zone": { "type": "boolean" },
            "confidence_bands": { "type": "array", "maxItems": 4, "items": { "type": "string", "enum": ["unknown", "low", "medium", "high"] } },
            "image_filter": { "type": "string", "enum": ["any", "with_image", "without_image"] },
            "workflow": workflow_filter_schema(),
            "group_by": {
                "type": "array",
                "maxItems": 4,
                "items": { "type": "string", "enum": ["camera", "group", "event_type", "origin", "zone", "confidence_band", "image", "workflow"] }
            },
            "comparison": { "type": "string", "enum": ["none", "previous_duration", "previous_calendar"] },
            "dense_buckets": { "type": "boolean" },
            "include_heatmap": { "type": "boolean" },
            "max_buckets": { "type": "integer", "minimum": 1, "maximum": 366 },
            "max_series": { "type": "integer", "minimum": 1, "maximum": 64 },
            "top_limit": { "type": "integer", "minimum": 1, "maximum": 32 }
        },
        "additionalProperties": false
    })
}

fn recording_coverage_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "camera_id": { "type": "string" },
            "start_ms": { "type": "integer", "minimum": 0 },
            "end_ms": { "type": "integer", "minimum": 0 },
            "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
            "page_size": { "type": "integer", "minimum": 1, "maximum": 50 },
            "max_segments": { "type": "integer", "minimum": 1, "maximum": 256 },
            "minimum_gap_ms": { "type": "integer", "minimum": 0 },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "state": { "type": "string" },
            "group": { "type": "string" },
            "search": { "type": "string" },
            "page_token": { "type": "string", "maxLength": 4096 }
        },
        "additionalProperties": false
    })
}

fn admin_read_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "search_logs",
            "Search the bounded redacted server log buffer by level, target, camera, query, sequence, or timestamp.",
            json!({
                "type": "object",
                "properties": {
                    "level": { "type": "string", "enum": ["trace", "debug", "info", "warn", "error"] },
                    "target": { "type": "string" },
                    "camera": { "type": "string" },
                    "query": { "type": "string" },
                    "since_sequence": { "type": "integer", "minimum": 0 },
                    "since_timestamp_ms": { "type": "integer", "minimum": 0 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_logging_settings",
            "Read the active log filter directive, default filter, version, and log buffer statistics.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_configuration",
            "Read a paginated KeepPeek configuration snapshot with effective values, templates, and secret references preserved.",
            json!({
                "type": "object",
                "properties": {
                    "page_size": { "type": "integer", "minimum": 1, "maximum": 64 },
                    "page_token": { "type": "string" }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_secret_keys",
            "List sorted secret key names stored in secrets.toml without exposing any secret values.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "plan_configuration_change",
            "Dry-run a camera, default, or template configuration change without writing files; works even in read-only mode.",
            plan_configuration_change_schema(),
            ToolAnnotations::read_only(),
        ),
    ]
}

fn admin_diagnostics_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "get_storage_status",
            "Inspect storage configuration, disk pressure, named volumes, archive status, and recording maintenance state.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_notification_status",
            "Summarize notification rules, cloud push status, and MQTT delivery health without exposing secrets.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "discover_cameras",
            "Run a bounded read-only LAN camera discovery probe across private IPv4 subnets or list discoverable networks.",
            json!({
                "type": "object",
                "properties": {
                    "list_networks_only": { "type": "boolean" },
                    "networks": { "type": "array", "items": { "type": "string" } },
                    "subnets": { "type": "array", "items": { "type": "integer", "minimum": 0, "maximum": 255 } },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 10 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations {
                read_only_hint: true,
                destructive_hint: false,
                idempotent_hint: true,
                open_world_hint: true,
            },
        ),
        tool_def(
            "get_runtime_configuration",
            "Read runtime storage, retention, and listener settings and revision.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_runtime_profiles",
            "List saved runtime camera profiles and active profile selection.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_metrics_snapshot",
            "Read a bounded snapshot of Prometheus runtime metrics text and generation timestamp.",
            json!({
                "type": "object",
                "properties": {
                    "prefix": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "inspect_camera_pipeline",
            "Read redacted ingress, router, and recording pipeline status across cameras without requiring [mcp].allow_camera_debugging.",
            json!({
                "type": "object",
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_access_audit",
            "Read recent redacted authentication and access-control audit events plus credential/session summary counts.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_restore_status",
            "Inspect live configuration restore staging/verification journal state from .backups/restore-journal.json.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_homekit_status",
            "Inspect sanitized Apple HomeKit export settings, revision, Bonjour mDNS health, and per-camera accessory status without exposing setup codes or keys.",
            json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            ToolAnnotations::read_only(),
        ),
    ]
}

fn admin_onboarding_tool_definitions() -> Vec<ToolDefinition> {
    let open_world_read = ToolAnnotations {
        read_only_hint: true,
        destructive_hint: false,
        idempotent_hint: true,
        open_world_hint: true,
    };
    let secret_request_annotations = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: false,
        idempotent_hint: false,
        open_world_hint: false,
    };
    let device_write_annotations = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
    };
    vec![
        tool_def(
            "search_camera_catalog",
            "Search the embedded camera catalog by brand or model and optionally attach credential-free RTSP stream hints for a camera IP.",
            search_camera_catalog_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "probe_camera_streams",
            "Probe ONVIF and RTSP camera streams using single {secret:KEY} references or up to 5 credential_candidates; stops on first auth match or lockout.",
            probe_camera_streams_schema(),
            open_world_read,
        ),
        tool_def(
            "request_secret_entry",
            "Create a bounded single-use loopback secret entry handoff link and CLI commands without passing secret values through MCP.",
            request_secret_entry_schema(),
            secret_request_annotations,
        ),
        tool_def(
            "get_secret_entry_status",
            "Check the value-free status and configured key names of a pending or completed secret entry handoff.",
            single_string_arg_schema("handoff_id", 128),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "get_camera_device_settings",
            "Inspect live on-camera hardware settings and supported sections via Reolink, Hikvision ISAPI, Dahua CGI, TP-Link Tapo, or ONVIF.",
            single_string_arg_schema("camera_id", 256),
            open_world_read,
        ),
        tool_def(
            "update_camera_device_settings",
            "Preview (dry_run defaults to true) or apply bounded on-camera hardware setting updates when [mcp].allow_camera_device_writes is true; excludes firmware, factory reset, password, and network changes.",
            update_camera_device_settings_schema(),
            device_write_annotations,
        ),
        tool_def(
            "control_camera_ptz",
            "Inspect PTZ capabilities and presets (`status`, `list_presets`) or drive pan/tilt/zoom movement (`move`, `stop`, `goto_preset`; requires Administrator and `[mcp].allow_writes = true`).",
            control_camera_ptz_schema(),
            ToolAnnotations {
                read_only_hint: false,
                destructive_hint: false,
                idempotent_hint: false,
                open_world_hint: true,
            },
        ),
    ]
}

fn admin_camera_debug_tool_definitions() -> Vec<ToolDefinition> {
    let camera_debug_annotations = ToolAnnotations {
        read_only_hint: false,
        destructive_hint: true,
        idempotent_hint: false,
        open_world_hint: true,
    };
    vec![tool_def(
        "camera_debugging",
        "WARNING: Administrator-only raw camera protocol debugging gated by [mcp].allow_camera_debugging = true. Grants full raw access to live video bitstreams, audio streams, decrypted network captures (PCAPNG), and camera credentials for configured or debug_camera_ids-scoped cameras.",
        camera_debugging_schema(),
        camera_debug_annotations,
    )]
}

fn camera_debugging_schema() -> Value {
    let mut properties = serde_json::Map::new();
    insert_camera_debug_target_properties(&mut properties);
    insert_camera_debug_option_properties(&mut properties);
    insert_camera_debug_read_artifact_properties(&mut properties);
    json!({
        "type": "object",
        "required": ["action"],
        "properties": properties,
        "additionalProperties": false
    })
}

fn insert_camera_debug_target_properties(properties: &mut serde_json::Map<String, Value>) {
    insert_property_entries(
        properties,
        &[
            (
                "action",
                json!({
                    "type": "string",
                    "enum": [
                        "inspect_pipeline", "capture", "compare_transports",
                        "export_repro_fixture", "list_captures", "delete_capture",
                        "read_artifact"
                    ]
                }),
            ),
            (
                "camera_id",
                json!({ "type": "string", "minLength": 1, "maxLength": 128 }),
            ),
            (
                "capture_id",
                json!({ "type": "string", "minLength": 1, "maxLength": 128 }),
            ),
            (
                "stream",
                json!({ "type": "string", "enum": ["main", "sub", "both"] }),
            ),
        ],
    );
    insert_camera_debug_collection_properties(properties);
}

fn insert_camera_debug_collection_properties(properties: &mut serde_json::Map<String, Value>) {
    insert_property_entries(
        properties,
        &[
            (
                "artifacts",
                json!({
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 6,
                    "items": {
                        "type": "string",
                        "enum": [
                            "pcapng",
                            "video_bitstream",
                            "audio_bitstream",
                            "muxed_mp4",
                            "protocol_transcript",
                            "traces"
                        ]
                    }
                }),
            ),
            (
                "protocols",
                json!({
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 6,
                    "items": {
                        "type": "string",
                        "enum": [
                            "rtsp",
                            "audio",
                            "onvif",
                            "isapi",
                            "reolink_http",
                            "reo_proto"
                        ]
                    }
                }),
            ),
        ],
    );
}

fn insert_camera_debug_option_properties(properties: &mut serde_json::Map<String, Value>) {
    insert_property_entries(
        properties,
        &[
            (
                "duration_seconds",
                json!({ "type": "integer", "minimum": 1, "maximum": 60 }),
            ),
            (
                "max_bytes",
                json!({ "type": "integer", "minimum": 65536, "maximum": 268435456 }),
            ),
            (
                "include_raw_auth",
                json!({
                    "type": "boolean",
                    "description": "Defaults to true for raw debugging actions (capture, compare_transports); set false to redact credentials."
                }),
            ),
            (
                "trigger_probe",
                json!({
                    "type": "boolean",
                    "description": "Defaults to false. Set true to trigger an active protocol probe during capture."
                }),
            ),
            (
                "mode",
                json!({
                    "type": "string",
                    "enum": ["media_transports", "event_channels"],
                    "description": "Comparison mode for compare_transports."
                }),
            ),
        ],
    );
    insert_camera_debug_export_and_trace_properties(properties);
}

fn insert_camera_debug_export_and_trace_properties(
    properties: &mut serde_json::Map<String, Value>,
) {
    insert_property_entries(
        properties,
        &[
            (
                "strip_credentials",
                json!({
                    "type": "boolean",
                    "description": "Defaults to true for export_repro_fixture. Set false only when unredacted credentials in the fixture are explicitly intended."
                }),
            ),
            (
                "anonymize_network",
                json!({
                    "type": "boolean",
                    "description": "Defaults to true for export_repro_fixture to anonymize IP addresses and host identifiers."
                }),
            ),
            (
                "trim_media",
                json!({
                    "type": "string",
                    "enum": [
                        "headers_and_minimal_failing_slice",
                        "synthetic_payloads",
                        "keep_raw_frames"
                    ]
                }),
            ),
            ("delete_all", json!({ "type": "boolean" })),
            (
                "trace_filter",
                json!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 512,
                    "description": "Optional tracing EnvFilter directive applied temporarily during capture or compare_transports when traces are enabled."
                }),
            ),
        ],
    );
}

fn insert_property_entries(
    properties: &mut serde_json::Map<String, Value>,
    entries: &[(&str, Value)],
) {
    for (key, value) in entries {
        properties.insert((*key).to_owned(), value.clone());
    }
}

fn insert_camera_debug_read_artifact_properties(properties: &mut serde_json::Map<String, Value>) {
    let entries = [
        (
            "artifact",
            json!({ "type": "string", "minLength": 1, "maxLength": 128 }),
        ),
        (
            "offset",
            json!({
                "type": "integer",
                "minimum": 0,
                "description": "Byte offset for read_artifact (defaults to 0)."
            }),
        ),
        (
            "length",
            json!({
                "type": "integer",
                "minimum": 1,
                "maximum": 131072,
                "description": "Maximum chunk length in bytes for read_artifact (defaults to 65536)."
            }),
        ),
        (
            "encoding",
            json!({
                "type": "string",
                "enum": ["auto", "base64", "utf8"],
                "description": "Payload encoding for read_artifact (defaults to auto)."
            }),
        ),
    ];
    for (key, value) in entries {
        properties.insert(key.to_owned(), value);
    }
}

fn single_string_arg_schema(field: &str, max_length: u64) -> Value {
    json!({
        "type": "object",
        "required": [field],
        "properties": {
            field: { "type": "string", "minLength": 1, "maxLength": max_length }
        },
        "additionalProperties": false
    })
}

fn search_camera_catalog_schema() -> Value {
    json!({
        "type": "object",
        "required": ["query"],
        "properties": {
            "query": { "type": "string", "minLength": 1, "maxLength": 128 },
            "ip": { "type": "string", "description": "Optional camera IPv4 or IPv6 address for credential-free RTSP stream hints." },
            "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
        },
        "additionalProperties": false
    })
}

fn probe_camera_streams_schema() -> Value {
    let candidate = json!({
        "type": "object",
        "required": ["username_secret_reference", "password_secret_reference"],
        "properties": {
            "username_secret_reference": secret_ref_string_schema(),
            "password_secret_reference": secret_ref_string_schema(),
            "uid_secret_reference": secret_ref_string_schema()
        },
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "required": ["ip"],
        "properties": {
            "ip": { "type": "string", "description": "Private-network or configured camera IPv4 or IPv6 address." },
            "onvif_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "main_rtsp_url": { "type": "string", "description": "Optional RTSP URL without embedded credentials." },
            "sub_rtsp_url": { "type": "string", "description": "Optional RTSP URL without embedded credentials." },
            "transport": { "type": "string", "enum": ["tcp", "udp"] },
            "query_onvif": { "type": "boolean" },
            "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 15 },
            "username_secret_reference": secret_ref_string_schema(),
            "password_secret_reference": secret_ref_string_schema(),
            "uid_secret_reference": secret_ref_string_schema(),
            "credential_candidates": {
                "type": "array",
                "minItems": 1,
                "maxItems": 5,
                "items": candidate
            }
        },
        "additionalProperties": false
    })
}

fn request_secret_entry_schema() -> Value {
    json!({
        "type": "object",
        "required": ["keys"],
        "properties": {
            "keys": {
                "type": "array",
                "minItems": 1,
                "maxItems": 16,
                "items": {
                    "type": "object",
                    "required": ["key", "purpose"],
                    "properties": {
                        "key": { "type": "string", "minLength": 1, "maxLength": 128, "pattern": SECRET_KEY_PATTERN },
                        "purpose": { "type": "string", "minLength": 1, "maxLength": 160 }
                    },
                    "additionalProperties": false
                }
            },
            "ttl_seconds": { "type": "integer", "minimum": 60, "maximum": 300 }
        },
        "additionalProperties": false
    })
}

fn control_camera_ptz_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id", "action"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "action": {
                "type": "string",
                "enum": ["status", "move", "stop", "goto_preset", "list_presets"]
            },
            "pan": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
            "tilt": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
            "zoom": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
            "duration_ms": {
                "type": "integer",
                "minimum": 100,
                "maximum": 5000,
                "description": "Pulse duration in milliseconds before automatic stop (defaults to 500 ms when omitted for action='move')."
            },
            "preset_id": { "type": "integer", "minimum": 1, "maximum": 65535 }
        },
        "additionalProperties": false
    })
}

fn update_camera_device_settings_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id", "settings"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "dry_run": {
                "type": "boolean",
                "description": "Defaults to true. Set false only after explicit operator approval when [mcp].allow_camera_device_writes is true."
            },
            "settings": {
                "type": "object",
                "description": "Bounded hardware setting sections (encoder, imaging, lighting, motion, osd, time, ptz). Factory reset, reboot, firmware, credentials, and network changes are prohibited. Applying non-dry-run ptz.goto_preset also requires [mcp].allow_writes = true.",
                "properties": {
                    "encoder": {
                        "type": "object",
                        "description": "Encoder stream settings (keyframe_interval: \"lowest\", keyframe_interval_secs, gov_length; Reolink adds stream; ISAPI adds stream_id, width, height, bitrate_kbps, frame_rate_hundredths; ONVIF adds token, width, height, quality, bitrate_limit, frame_rate_limit).",
                        "properties": {
                            "stream": { "type": "string", "enum": ["main", "sub", "ext"] },
                            "stream_id": { "type": "string", "minLength": 1, "maxLength": 64 },
                            "token": { "type": "string", "minLength": 1, "maxLength": 128 },
                            "keyframe_interval": { "type": "string", "enum": ["lowest"] },
                            "keyframe_interval_secs": { "type": "integer", "minimum": 1, "maximum": 300 },
                            "gov_length": { "type": "integer", "minimum": 1, "maximum": 600 },
                            "width": { "type": "integer", "minimum": 64, "maximum": 7680 },
                            "height": { "type": "integer", "minimum": 64, "maximum": 4320 },
                            "bitrate_kbps": { "type": "integer", "minimum": 32, "maximum": 100000 },
                            "bitrate_limit": { "type": "integer", "minimum": 32, "maximum": 100000 },
                            "frame_rate_hundredths": { "type": "integer", "minimum": 100, "maximum": 12000 },
                            "frame_rate_limit": { "type": "integer", "minimum": 1, "maximum": 120 },
                            "quality": { "type": "number", "minimum": 0, "maximum": 100 }
                        },
                        "additionalProperties": true
                    },
                    "imaging": {
                        "type": "object",
                        "properties": {
                            "brightness": { "type": "integer", "minimum": 0, "maximum": 255 },
                            "contrast": { "type": "integer", "minimum": 0, "maximum": 255 },
                            "saturation": { "type": "integer", "minimum": 0, "maximum": 255 },
                            "sharpness": { "type": "integer", "minimum": 0, "maximum": 255 },
                            "day_night": { "type": "string", "minLength": 1, "maxLength": 32 }
                        },
                        "additionalProperties": true
                    },
                    "lighting": {
                        "type": "object",
                        "properties": {
                            "ir_mode": { "type": "string", "minLength": 1, "maxLength": 32 },
                            "spotlight": { "type": "boolean" },
                            "night_vision": { "type": "string", "minLength": 1, "maxLength": 32 }
                        },
                        "additionalProperties": true
                    },
                    "motion": {
                        "type": "object",
                        "description": "Motion and smart detection settings (enabled, sensitivity, canonical detections map across motion/person/vehicle/animal/package/line_crossing/intrusion/tamper; ISAPI Motion 2.0 adds target_types, full_grid, notify_surveillance_center, rules; Tapo adds alarm and ai_detection).",
                        "properties": {
                            "enabled": { "type": "boolean" },
                            "sensitivity": { "type": "integer", "minimum": 0, "maximum": 100 },
                            "full_grid": { "type": "boolean" },
                            "notify_surveillance_center": { "type": "boolean" }
                        },
                        "additionalProperties": true
                    },
                    "osd": {
                        "type": "object",
                        "properties": {
                            "show_name": { "type": "boolean" },
                            "show_time": { "type": "boolean" },
                            "name": { "type": "string", "maxLength": 128 }
                        },
                        "additionalProperties": true
                    },
                    "time": {
                        "type": "object",
                        "properties": {
                            "timezone": { "type": "string", "minLength": 1, "maxLength": 128 },
                            "ntp_enabled": { "type": "boolean" }
                        },
                        "additionalProperties": true
                    },
                    "ptz": {
                        "type": "object",
                        "properties": {
                            "goto_preset": {
                                "oneOf": [
                                    { "type": "string", "minLength": 1, "maxLength": 64 },
                                    { "type": "integer", "minimum": 1, "maximum": 65535 },
                                    {
                                        "type": "object",
                                        "required": ["id"],
                                        "properties": {
                                            "id": {
                                                "oneOf": [
                                                    { "type": "string", "minLength": 1, "maxLength": 64 },
                                                    { "type": "integer", "minimum": 1, "maximum": 65535 }
                                                ]
                                            }
                                        },
                                        "additionalProperties": false
                                    }
                                ]
                            }
                        },
                        "additionalProperties": false
                    }
                },
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    })
}

fn admin_config_write_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "apply_configuration_plan",
            "Apply a previously validated configuration plan by plan_id and expected_configuration_revision.",
            json!({
                "type": "object",
                "required": ["plan_id", "expected_configuration_revision"],
                "properties": {
                    "plan_id": { "type": "string" },
                    "expected_configuration_revision": { "type": "string" }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "plan_config_patch",
            "Dry-run an RFC 6902 JSON Patch or RFC 7396 JSON Merge Patch against config.toml. Rejects MCP_PROTECTED_FIELDS and raw secrets, runs full Config validation, and returns a redacted diff plus plan_id.",
            plan_config_patch_schema(),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "apply_config_patch",
            "Atomically apply a plan_id produced by plan_config_patch when expected_configuration_revision still matches.",
            json!({
                "type": "object",
                "required": ["plan_id", "expected_configuration_revision"],
                "properties": {
                    "plan_id": { "type": "string", "minLength": 1 },
                    "expected_configuration_revision": { "type": "string", "minLength": 1 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "update_runtime_configuration",
            "Update runtime host, port, or storage settings (including profile and short_term_max_bytes); syncs named_volumes and catalog volume limits and requires expected_configuration_revision.",
            update_runtime_configuration_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_storage_volumes",
            "Configure [[storage.named_volumes.volumes]], [[storage.named_volumes.placement]], and [storage.archive] with {secret:KEY} credential validation.",
            manage_storage_volumes_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_notification_rule",
            "List, draft, publish, enable, disable, or delete [[notifications.rules]]. Non-browser destinations must use {secret:KEY} references.",
            manage_notification_rule_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_mqtt_forwarder",
            "Configure [event_forwarder.mqtt] broker, topic, QoS, outbox, Home Assistant discovery, and optional {secret:KEY} password reference.",
            manage_mqtt_forwarder_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_camera_ingest",
            "Configure [camera_ingest.ftp], [camera_ingest.smtp], and [[camera_ingest.sources]] (source passwords require {secret:KEY}).",
            manage_camera_ingest_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_privacy",
            "Configure [privacy] default and per-camera recurring schedules.",
            manage_privacy_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_peek_layouts",
            "Read or replace [peek_layouts] shared and per-user dashboard layouts with revision checking.",
            manage_peek_layouts_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "manage_configuration_template",
            "List, create, update, or delete reusable camera configuration templates.",
            manage_configuration_template_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "update_system_settings",
            "Update non-secret system sections ([server], [webrtc], [analytics], [battery_wake], [cloud_notifications] booleans, [direct_card], [logging].service, [operational_events], [remote_relay] enabled/keepalive, [sharing], [updates], [usage_reporting], [access] with loopback anti-lockout, and non-privilege [mcp] limits).",
            update_system_settings_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "restart_server",
            "Request a clean supervised KeepPeek restart when restart_required is true. Requires Administrator role, [mcp].allow_writes = true, confirm = true, and a supervised process.",
            json!({
                "type": "object",
                "required": ["confirm"],
                "properties": {
                    "confirm": { "type": "boolean", "const": true },
                    "expected_configuration_revision": { "type": "string", "minLength": 1 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
    ]
}

fn admin_management_write_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "manage_camera",
            "Add, update, or remove a camera by IP address. Credentials must use {secret:KEY} or {secret:KEY|url} references only.",
            manage_camera_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "restart_camera_ingress",
            "Restart one camera ingress worker pipeline to recover a stalled connection without editing config.toml.",
            single_string_arg_schema("camera_id", 256),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "manage_homekit",
            "Configure Apple HomeKit camera export settings (with expected_revision) or reset pairings for a camera (with confirm = true). Setup codes and QR payloads are never returned over MCP.",
            manage_homekit_schema(),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "set_runtime_profile",
            "Switch the active runtime camera profile or revert to the base profile using expected_revision.",
            json!({
                "type": "object",
                "required": ["expected_revision"],
                "properties": {
                    "expected_revision": { "type": "integer", "minimum": 0 },
                    "profile_id": { "type": ["string", "null"] },
                    "definition_revision": { "type": "integer", "minimum": 0 },
                    "definition_digest": { "type": "string" }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, true),
        ),
        tool_def(
            "set_logging_filter",
            "Update and persist the live tracing log filter directive.",
            json!({
                "type": "object",
                "required": ["filter"],
                "properties": {
                    "filter": { "type": "string", "minLength": 1, "maxLength": 512 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, true),
        ),
        tool_def(
            "manage_saved_searches",
            "Create, update, or delete an owner-scoped saved event search. Requires Administrator role, [mcp].allow_data_management = true, and no X-KeepPeek-MCP-Read-Only header.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["save", "delete"] },
                    "search_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "expected_revision": { "type": "integer", "minimum": 0 },
                    "expression": {
                        "type": "object",
                        "description": "Version-1 saved search boolean expression document ({ op: 'and'|'or'|'not'|'predicate', ... })."
                    }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "disable_mcp_access",
            "Immediately disable KeepPeek MCP server access ([mcp].enabled = false) and invalidate pending secret-entry handoffs. Permitted for Administrator callers even when [mcp].allow_writes is false (blocked under X-KeepPeek-MCP-Read-Only: true). Re-enabling MCP always requires a human Administrator in the Web UI or direct config.toml edit.",
            json!({
                "type": "object",
                "required": ["confirm"],
                "properties": {
                    "confirm": {
                        "type": "boolean",
                        "const": true,
                        "description": "Must be true to confirm disabling MCP access immediately."
                    },
                    "reason": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 256,
                        "description": "Optional short note explaining why the assistant disabled MCP access."
                    }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, true),
        ),
    ]
}

fn tristate_schema(value_schema: Value) -> Value {
    json!({
        "oneOf": [
            value_schema,
            {
                "type": "object",
                "properties": {
                    "set": value_schema,
                    "clear": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        ]
    })
}

fn secret_ref_string_schema() -> Value {
    json!({
        "type": "string",
        "pattern": SECRET_REF_PATTERN,
        "description": "Secret reference formatted as {secret:KEY} or {secret:KEY|url}; raw credentials are rejected."
    })
}

fn plan_configuration_change_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision", "change"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "targets": {
                "type": "object",
                "description": "Specify exactly one selector field (omit when changing defaults).",
                "properties": {
                    "camera_ids": { "type": "array", "items": { "type": "string" } },
                    "group_id": { "type": "string" },
                    "all_cameras": { "type": "boolean" },
                    "filtered_cameras": {
                        "type": "object",
                        "properties": {
                            "search": { "type": "string" },
                            "backend": { "type": "string", "enum": ["auto", "retina", "reo_proto"] },
                            "recording_mode": {
                                "type": "string",
                                "enum": ["sub", "main", "both", "event_boost", "off", "event_only"]
                            }
                        },
                        "additionalProperties": false
                    }
                },
                "additionalProperties": false
            },
            "change": {
                "type": "object",
                "description": "Specify exactly one of patch, template_id, or defaults.",
                "properties": {
                    "patch": camera_patch_schema(),
                    "template_id": { "type": "string" },
                    "defaults": camera_defaults_patch_schema()
                },
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    })
}

fn camera_patch_schema() -> Value {
    let backend_enum = json!({ "type": "string", "enum": ["auto", "retina", "reo_proto"] });
    let transport_enum = json!({ "type": "string", "enum": ["tcp", "udp"] });
    let mode_enum = json!({
        "type": "string",
        "enum": ["sub", "main", "both", "event_boost", "off", "event_only"]
    });
    let stream_enum = json!({ "type": "string", "enum": ["sub", "main"] });
    json!({
        "type": "object",
        "properties": {
            "name": tristate_schema(json!({ "type": "string" })),
            "display_name": tristate_schema(json!({ "type": "string" })),
            "manufacturer": tristate_schema(json!({ "type": "string" })),
            "username_secret_reference": tristate_schema(secret_ref_string_schema()),
            "username": tristate_schema(secret_ref_string_schema()),
            "password_secret_reference": tristate_schema(secret_ref_string_schema()),
            "password": tristate_schema(secret_ref_string_schema()),
            "onvif_port": tristate_schema(json!({ "type": "integer", "minimum": 1, "maximum": 65535 })),
            "http_port": tristate_schema(json!({ "type": "integer", "minimum": 1, "maximum": 65535 })),
            "main_rtsp_url": tristate_schema(json!({ "type": "string" })),
            "sub_rtsp_url": tristate_schema(json!({ "type": "string" })),
            "uid_secret_reference": tristate_schema(secret_ref_string_schema()),
            "uid": tristate_schema(secret_ref_string_schema()),
            "backend": tristate_schema(backend_enum),
            "transport": tristate_schema(transport_enum),
            "events": { "type": ["object", "null"], "description": "Camera events configuration or { clear: true }." },
            "record_generic_motion_events": tristate_schema(json!({ "type": "boolean" })),
            "recording_mode": tristate_schema(mode_enum),
            "event_recording_duration_secs": tristate_schema(json!({ "type": "integer", "minimum": 1 })),
            "event_pre_recording_duration_secs": tristate_schema(json!({ "type": "integer", "minimum": 0 })),
            "event_recording_stream": tristate_schema(stream_enum),
            "recorded_audio": { "type": ["object", "null"], "description": "Recorded audio settings or { clear: true }." },
            "live_audio": { "type": ["object", "null"], "description": "Live audio settings or { clear: true }." },
            "tapo": { "type": ["object", "null"], "description": "TP-Link Tapo camera control settings (secret refs only) or { clear: true }." }
        },
        "additionalProperties": false
    })
}

fn camera_defaults_patch_schema() -> Value {
    let backend_enum = json!({ "type": "string", "enum": ["auto", "retina", "reo_proto"] });
    let transport_enum = json!({ "type": "string", "enum": ["tcp", "udp"] });
    let mode_enum = json!({
        "type": "string",
        "enum": ["sub", "main", "both", "event_boost", "off", "event_only"]
    });
    let stream_enum = json!({ "type": "string", "enum": ["sub", "main"] });
    json!({
        "type": "object",
        "properties": {
            "username_secret_reference": tristate_schema(secret_ref_string_schema()),
            "username": tristate_schema(secret_ref_string_schema()),
            "password_secret_reference": tristate_schema(secret_ref_string_schema()),
            "password": tristate_schema(secret_ref_string_schema()),
            "backend": tristate_schema(backend_enum),
            "transport": tristate_schema(transport_enum),
            "record_generic_motion_events": tristate_schema(json!({ "type": "boolean" })),
            "recording_mode": tristate_schema(mode_enum),
            "event_recording_duration_secs": tristate_schema(json!({ "type": "integer", "minimum": 1 })),
            "event_pre_recording_duration_secs": tristate_schema(json!({ "type": "integer", "minimum": 0 })),
            "event_recording_stream": tristate_schema(stream_enum)
        },
        "additionalProperties": false
    })
}

fn update_runtime_configuration_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "host": { "type": "string" },
            "port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "move_existing_recordings": { "type": "boolean" },
            "storage": {
                "type": "object",
                "properties": {
                    "profile": { "type": "string", "enum": ["balanced", "low_memory", "high_throughput", "custom"] },
                    "clear_profile": { "type": "boolean" },
                    "short_term_max_bytes": { "type": "integer", "minimum": 1 },
                    "medium_term_path": { "type": "string" },
                    "long_term_path": { "type": "string" },
                    "recording_catalog_path": { "type": "string" },
                    "event_thumbnail_path": { "type": "string" },
                    "event_thumbnail_max_mb": { "type": "integer", "minimum": 1 },
                    "short_term_secs": { "type": "integer", "minimum": 1 },
                    "medium_term_secs": { "type": "integer", "minimum": 1 },
                    "flush_interval_secs": { "type": "integer", "minimum": 1 },
                    "write_buffer_bytes": { "type": "integer", "minimum": 1 },
                    "long_term_max_gb": { "type": "integer", "minimum": 0 },
                    "minimum_free_gb": { "type": "integer", "minimum": 0 },
                    "maximum_used_percent": { "type": "integer", "minimum": 0, "maximum": 99 },
                    "warning_free_gb": { "type": "integer", "minimum": 0 },
                    "critical_free_gb": { "type": "integer", "minimum": 0 },
                    "cleanup_hysteresis_gb": { "type": "integer", "minimum": 0 },
                    "pre_recording_stream_max_bytes": { "type": "integer", "minimum": 1 },
                    "pre_recording_global_max_bytes": { "type": "integer", "minimum": 1 },
                    "retention": storage_retention_schema(),
                    "clear_retention": {
                        "type": "boolean",
                        "description": "Set true to remove [storage.retention] from config.toml; cannot be combined with retention."
                    }
                },
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    })
}

fn storage_retention_schema() -> Value {
    let lifetimes = json!({
        "type": "object",
        "properties": {
            "continuous_days": { "type": "number", "minimum": 0 },
            "motion_days": { "type": "number", "minimum": 0 },
            "events": {
                "type": "object",
                "additionalProperties": { "type": "number", "minimum": 0 }
            }
        },
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "description": "Validated [storage.retention] lifetimes in fractional days.",
        "properties": {
            "default": lifetimes,
            "cameras": {
                "type": "object",
                "maxProperties": 127,
                "additionalProperties": lifetimes
            }
        },
        "additionalProperties": false
    })
}

fn clearable_object_schema(object_schema: Value) -> Value {
    json!({
        "oneOf": [
            object_schema,
            { "type": "null" },
            {
                "type": "object",
                "required": ["clear"],
                "properties": { "clear": { "type": "boolean", "const": true } },
                "additionalProperties": false
            }
        ]
    })
}

fn tapo_camera_config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "protocol": { "type": "string", "enum": ["auto", "legacy_https", "klap_v1", "klap_v2", "klap_auto"] },
            "control_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "media_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "media_backend": { "type": "string", "enum": ["rtsp", "tapo-8800"] },
            "account_username": secret_ref_string_schema(),
            "account_password": secret_ref_string_schema(),
            "cloud_email": secret_ref_string_schema(),
            "cloud_password": secret_ref_string_schema(),
            "tls_mode": { "type": "string", "enum": ["pinned_sha256", "strict", "insecure_local"] },
            "tls_sha256": { "type": "string", "minLength": 64, "maxLength": 95 },
            "child_device_id": { "type": "string", "minLength": 1, "maxLength": 128 },
            "event_poll_interval_secs": { "type": "integer", "minimum": 1 },
            "ptz_step_ms": { "type": "integer", "minimum": 50 },
            "doorbell_listen_udp": { "type": "boolean" },
            "dual_lens": { "type": "boolean" },
            "media_channel": { "type": "integer", "minimum": 0, "maximum": 15 }
        },
        "additionalProperties": false
    })
}

fn camera_events_config_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "mode": { "type": "string", "enum": ["auto", "vendor", "onvif-pullpoint", "rtsp-metadata", "disabled"] },
            "metadata_stream": { "type": "string", "enum": ["auto", "enabled", "disabled"] },
            "event_service_url": { "type": ["string", "null"] },
            "source_tokens": { "type": "array", "maxItems": 32, "items": { "type": "string" } },
            "include_topics": { "type": "array", "maxItems": 32, "items": { "type": "string" } },
            "exclude_topics": { "type": "array", "maxItems": 32, "items": { "type": "string" } },
            "snapshots": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn audio_offset_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "default_offset_ms": { "type": "integer" },
            "main_offset_ms": { "type": ["integer", "null"] },
            "sub_offset_ms": { "type": ["integer", "null"] }
        },
        "additionalProperties": false
    })
}

fn manage_camera_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action", "ip", "expected_configuration_revision"],
        "properties": {
            "action": { "type": "string", "enum": ["upsert", "remove"] },
            "ip": { "type": "string", "description": "Camera IPv4 or IPv6 address." },
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "name": { "type": ["string", "null"] },
            "display_name": { "type": ["string", "null"] },
            "manufacturer": { "type": ["string", "null"] },
            "username": secret_ref_string_schema(),
            "username_secret_reference": secret_ref_string_schema(),
            "password": secret_ref_string_schema(),
            "password_secret_reference": secret_ref_string_schema(),
            "uid": {
                "oneOf": [
                    secret_ref_string_schema(),
                    { "type": "null" }
                ]
            },
            "uid_secret_reference": {
                "oneOf": [
                    secret_ref_string_schema(),
                    { "type": "null" }
                ]
            },
            "onvif_port": { "type": ["integer", "null"], "minimum": 1, "maximum": 65535 },
            "http_port": { "type": ["integer", "null"], "minimum": 1, "maximum": 65535 },
            "main_rtsp_url": {
                "type": ["string", "null"],
                "description": "RTSP URL without embedded credentials; configure username and password with {secret:KEY}."
            },
            "sub_rtsp_url": {
                "type": ["string", "null"],
                "description": "RTSP URL without embedded credentials; configure username and password with {secret:KEY}."
            },
            "backend": { "type": "string", "enum": ["auto", "retina", "reo_proto"] },
            "transport": { "type": "string", "enum": ["tcp", "udp"] },
            "events": clearable_object_schema(camera_events_config_schema()),
            "record_generic_motion_events": { "type": "boolean" },
            "recording_mode": {
                "type": "string",
                "enum": ["sub", "main", "both", "event_boost", "off", "event_only"]
            },
            "event_recording_duration_secs": { "type": "integer", "minimum": 1 },
            "event_pre_recording_duration_secs": { "type": "integer", "minimum": 0 },
            "event_recording_stream": { "type": "string", "enum": ["sub", "main"] },
            "recorded_audio": clearable_object_schema(audio_offset_schema()),
            "live_audio": clearable_object_schema(audio_offset_schema()),
            "tapo": clearable_object_schema(tapo_camera_config_schema())
        },
        "additionalProperties": false
    })
}

fn plan_config_patch_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "operations": {
                "type": "array",
                "minItems": 1,
                "maxItems": 128,
                "items": {
                    "type": "object",
                    "required": ["op", "path"],
                    "properties": {
                        "op": { "type": "string", "enum": ["add", "replace", "remove"] },
                        "path": { "type": "string", "minLength": 2 },
                        "value": {}
                    },
                    "additionalProperties": false
                }
            },
            "merge_patch": {
                "type": "object",
                "description": "RFC 7396 JSON Merge Patch object targeting config.toml."
            }
        },
        "additionalProperties": false
    })
}

fn manage_storage_volumes_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "volumes": { "type": "array", "items": { "type": "object" } },
            "placement": { "type": "array", "items": { "type": "object" } },
            "archive": { "type": "object" },
            "clear_archive": { "type": "boolean" },
            "clear_named_volumes": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn manage_notification_rule_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["list", "upsert_draft", "publish", "set_enabled", "delete"] },
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "rule_id": { "type": "string", "minLength": 1 },
            "expected_revision": { "type": "integer", "minimum": 0 },
            "rule": { "type": "object" },
            "enabled": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn manage_mqtt_forwarder_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "enabled": { "type": "boolean" },
            "broker_url": { "type": "string" },
            "client_id": { "type": "string" },
            "instance_id": { "type": "string" },
            "forwarder_id": { "type": "string" },
            "topic_prefix": { "type": "string" },
            "username": { "type": "string" },
            "clear_username": { "type": "boolean" },
            "password": secret_ref_string_schema(),
            "clear_password": { "type": "boolean" },
            "tls_ca_path": { "type": "string" },
            "clear_tls_ca_path": { "type": "boolean" },
            "qos": { "type": "integer", "minimum": 0, "maximum": 2 },
            "retain_events": { "type": "boolean" },
            "retain_health": { "type": "boolean" },
            "outbox_max_mb": { "type": "integer", "minimum": 1 },
            "retry_min_ms": { "type": "integer", "minimum": 1 },
            "retry_max_ms": { "type": "integer", "minimum": 1 },
            "home_assistant": { "type": "object" }
        },
        "additionalProperties": false
    })
}

fn manage_camera_ingest_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "ftp": { "type": "object" },
            "smtp": { "type": "object" },
            "sources": { "type": "array", "items": { "type": "object" } },
            "clear": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn manage_privacy_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "default": { "type": "object" },
            "clear_default": { "type": "boolean" },
            "cameras": { "type": "object" },
            "clear_cameras": { "type": "array", "items": { "type": "string" } }
        },
        "additionalProperties": false
    })
}

fn manage_peek_layouts_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["get", "replace"] },
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "peek_layouts": { "type": "object" }
        },
        "additionalProperties": false
    })
}

fn manage_configuration_template_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["list", "create", "update", "delete"] },
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "template_id": { "type": "string" },
            "name": { "type": "string" },
            "description": { "type": "string" },
            "expected_revision": { "type": "integer", "minimum": 0 },
            "expected_template_version": { "type": "integer", "minimum": 0 },
            "username_secret_reference": secret_ref_string_schema(),
            "password_secret_reference": secret_ref_string_schema(),
            "onvif_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "http_port": { "type": "integer", "minimum": 1, "maximum": 65535 },
            "backend": { "type": "string", "enum": ["auto", "retina", "reo_proto"] },
            "transport": { "type": "string", "enum": ["tcp", "udp"] },
            "record_generic_motion_events": { "type": "boolean" },
            "recording_mode": { "type": "string", "enum": ["sub", "main", "both", "event_boost", "off", "event_only"] },
            "event_recording_duration_secs": { "type": "integer", "minimum": 1 },
            "event_pre_recording_duration_secs": { "type": "integer", "minimum": 0 },
            "event_recording_stream": { "type": "string", "enum": ["sub", "main"] }
        },
        "additionalProperties": false
    })
}

fn update_system_settings_schema() -> Value {
    json!({
        "type": "object",
        "required": ["expected_configuration_revision"],
        "properties": {
            "expected_configuration_revision": { "type": "string", "minLength": 1 },
            "server": { "type": "object" },
            "webrtc": { "type": "object" },
            "analytics": { "type": "object" },
            "battery_wake": { "type": "object" },
            "cloud_notifications": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "encrypted_details_enabled": { "type": "boolean" },
                    "encrypted_snapshots_enabled": { "type": "boolean" },
                    "image_previews_enabled": { "type": "boolean" }
                },
                "additionalProperties": false
            },
            "direct_card": { "type": "object" },
            "logging": { "type": "object" },
            "operational_events": { "type": "object" },
            "remote_relay": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "keepalive_secs": { "type": "integer", "minimum": 10, "maximum": 120 }
                },
                "additionalProperties": false
            },
            "sharing": { "type": "object" },
            "updates": { "type": "object" },
            "usage_reporting": { "type": "object" },
            "access": { "type": "object" },
            "mcp": {
                "type": "object",
                "description": "Non-privilege MCP limits and timers only; privilege flags and scope allowlists are forbidden.",
                "properties": {
                    "max_concurrent_requests": { "type": "integer", "minimum": 1, "maximum": 32 },
                    "max_response_bytes": { "type": "integer", "minimum": 4096, "maximum": 262144 },
                    "request_timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 60 },
                    "max_snapshot_bytes": { "type": "integer", "minimum": 16384, "maximum": 1048576 },
                    "max_snapshot_dimension": { "type": "integer", "minimum": 160, "maximum": 1920 },
                    "snapshot_min_interval_seconds": { "type": "integer", "minimum": 1, "maximum": 300 },
                    "max_timeline_sample_frames": { "type": "integer", "minimum": 1, "maximum": 16 },
                    "max_debug_capture_bytes": { "type": "integer", "minimum": 1048576, "maximum": 268435456 },
                    "max_debug_storage_bytes": { "type": "integer", "minimum": 16777216, "maximum": 4294967296_u64 }
                },
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    })
}

fn manage_homekit_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["configure", "reset_pairings"] },
            "expected_revision": { "type": "integer", "minimum": 0 },
            "enabled": { "type": "boolean" },
            "bind": { "type": "string", "minLength": 1 },
            "port_start": { "type": "integer", "minimum": 1024, "maximum": 65535 },
            "port_end": { "type": "integer", "minimum": 1024, "maximum": 65535 },
            "profile": { "type": "string", "enum": ["legacy", "experimental_2026"] },
            "replace_cameras": { "type": "boolean" },
            "cameras": {
                "type": "array",
                "maxItems": 256,
                "items": {
                    "type": "object",
                    "required": ["camera"],
                    "properties": {
                        "camera": { "type": "string", "minLength": 1 },
                        "enabled": { "type": "boolean" },
                        "name": { "type": ["string", "null"], "maxLength": 64 },
                        "port": { "type": ["integer", "null"], "minimum": 1024, "maximum": 65535 },
                        "stream_preference": { "type": "string", "enum": ["auto", "main", "sub"] },
                        "audio_enabled": { "type": "boolean" },
                        "motion_enabled": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }
            },
            "camera": { "type": "string", "minLength": 1 },
            "confirm": { "type": "boolean" }
        },
        "additionalProperties": false
    })
}

fn timeline_frame_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id", "timestamp_ms"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "timestamp_ms": { "type": "integer", "minimum": 0 },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "tolerance_ms": { "type": "integer", "minimum": 0, "maximum": 60000 },
            "prefer_keyframe": { "type": "boolean" },
            "max_dimension": { "type": "integer", "minimum": 160, "maximum": 1920 },
            "max_bytes": { "type": "integer", "minimum": 16384, "maximum": 1048576 }
        },
        "additionalProperties": false
    })
}

fn sample_timeline_frames_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id", "start_ms", "end_ms"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "start_ms": { "type": "integer", "minimum": 0 },
            "end_ms": { "type": "integer", "minimum": 1 },
            "count": { "type": "integer", "minimum": 1, "maximum": 16 },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "tolerance_ms": { "type": "integer", "minimum": 0, "maximum": 60000 },
            "prefer_keyframe": { "type": "boolean" },
            "max_dimension": { "type": "integer", "minimum": 160, "maximum": 1920 }
        },
        "additionalProperties": false
    })
}

fn recording_segments_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "start_ms": { "type": "integer", "minimum": 0 },
            "end_ms": { "type": "integer", "minimum": 1 },
            "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
            "include_codec_info": { "type": "boolean", "description": "Probe MP4 init headers for codec and resolution (requires limit <= 20)." },
            "page_token": { "type": "string", "maxLength": 4096 }
        },
        "additionalProperties": false
    })
}

fn admin_data_management_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "triage_events",
            "Bulk-mark 1 to 128 events reviewed or dismissed with optimistic concurrency revision checks. Requires Administrator role, [mcp].allow_data_management = true, data_camera_ids scope, and writable MCP.",
            triage_events_schema(),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "create_clip_export",
            "Create a standalone MP4 clip export for a bounded recording window. Requires Administrator role, [mcp].allow_data_management = true, data_camera_ids scope, and writable MCP.",
            json!({
                "type": "object",
                "required": ["camera_id", "start_ms", "end_ms"],
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "start_ms": { "type": "integer", "minimum": 0 },
                    "end_ms": { "type": "integer", "minimum": 1 },
                    "stream": { "type": "string", "enum": ["main", "sub"] },
                    "allow_partial": { "type": "boolean" },
                    "burn_in_timestamp": { "type": "boolean" },
                    "export_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "create_timelapse_export",
            "Preview (preview_only: true) or create a silent timelapse MP4 export. Requires Administrator role, [mcp].allow_data_management = true, and data_camera_ids scope.",
            timelapse_export_schema(),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "cancel_export",
            "Cancel a running export job owned by the caller. Requires Administrator role, [mcp].allow_data_management = true, and writable MCP.",
            json!({
                "type": "object",
                "required": ["export_id"],
                "properties": {
                    "export_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, true),
        ),
        tool_def(
            "delete_export",
            "Delete a non-running, unshared export job and its stored artifacts. Requires Administrator role, [mcp].allow_data_management = true, and writable MCP.",
            json!({
                "type": "object",
                "required": ["export_id"],
                "properties": {
                    "export_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "read_export_chunk",
            "Read a bounded base64 byte chunk (1..=131072 B) from a ready export media or timelapse manifest file with SHA-256 provenance. Requires Administrator role and [mcp].allow_data_management = true.",
            json!({
                "type": "object",
                "required": ["export_id"],
                "properties": {
                    "export_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "artifact": { "type": "string", "enum": ["media", "manifest"] },
                    "offset": { "type": "integer", "minimum": 0 },
                    "length": { "type": "integer", "minimum": 1, "maximum": 131072 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
    ]
}

fn timelapse_export_schema() -> Value {
    json!({
        "type": "object",
        "required": ["camera_id", "start_ms", "end_ms"],
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "start_ms": { "type": "integer", "minimum": 0 },
            "end_ms": { "type": "integer", "minimum": 1 },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "interval_ms": { "type": "integer", "minimum": 1000 },
            "target_sample_count": { "type": "integer", "minimum": 1, "maximum": 3600 },
            "tolerance_ms": { "type": "integer", "minimum": 0, "maximum": 60000 },
            "output_fps": { "type": "integer", "minimum": 1, "maximum": 60 },
            "max_width": { "type": "integer", "minimum": 160, "maximum": 3840 },
            "max_height": { "type": "integer", "minimum": 120, "maximum": 2160 },
            "timestamp_overlay": { "type": "boolean" },
            "allow_partial": { "type": "boolean" },
            "preview_only": { "type": "boolean" },
            "confirmed_expensive": { "type": "boolean" },
            "expected_source_fingerprint": { "type": "string", "maxLength": 128 },
            "export_id": { "type": "string", "minLength": 1, "maxLength": 128 }
        },
        "additionalProperties": false
    })
}

fn triage_events_schema() -> Value {
    json!({
        "type": "object",
        "required": ["changes"],
        "properties": {
            "changes": {
                "type": "array",
                "minItems": 1,
                "maxItems": 128,
                "items": {
                    "type": "object",
                    "required": ["camera_id", "event_id"],
                    "properties": {
                        "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                        "event_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                        "expected_revision": { "type": "integer", "minimum": 0 },
                        "reviewed": { "type": "boolean" },
                        "dismissed": { "type": "boolean" }
                    },
                    "additionalProperties": false
                }
            }
        },
        "additionalProperties": false
    })
}

fn manage_event_bookmarks_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["list", "set", "delete"] },
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "camera_ids": { "type": "array", "maxItems": 128, "items": { "type": "string" } },
            "event_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "expected_revision": { "type": "integer", "minimum": 0 },
            "note": { "type": "string", "maxLength": 1024 },
            "start_ms": { "type": "integer" },
            "end_ms": { "type": "integer" },
            "by_me": { "type": "boolean" },
            "page_size": { "type": "integer", "minimum": 1, "maximum": 16 },
            "page_token": { "type": "string", "maxLength": 4096 }
        },
        "additionalProperties": false
    })
}

fn manage_retention_pins_schema() -> Value {
    json!({
        "type": "object",
        "required": ["action"],
        "properties": {
            "action": { "type": "string", "enum": ["list", "create", "delete"] },
            "pin_id": { "type": "string", "minLength": 1, "maxLength": 128 },
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "camera_ids": { "type": "array", "maxItems": 128, "items": { "type": "string" } },
            "stream": { "type": "string", "enum": ["main", "sub"] },
            "start_ms": { "type": "integer" },
            "end_ms": { "type": "integer" },
            "event_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "label": { "type": "string", "maxLength": 128 },
            "note": { "type": "string", "maxLength": 1024 },
            "page_size": { "type": "integer", "minimum": 1, "maximum": 100 },
            "page_token": { "type": "string", "maxLength": 4096 }
        },
        "additionalProperties": false
    })
}

fn admin_maintenance_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool_def(
            "preview_recording_deletion",
            "Prepare a nonce- and revision-guarded preview for irreversible recording deletion. Requires Administrator role, [mcp].allow_destructive_data_writes = true, data_camera_ids scope, and writable MCP.",
            json!({
                "type": "object",
                "required": ["camera_id"],
                "properties": {
                    "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "stream": { "type": "string", "enum": ["main", "sub"] },
                    "recording_id": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "start_ms": { "type": "integer" },
                    "end_ms": { "type": "integer" },
                    "reason": { "type": "string", "enum": ["operator", "privacy"] }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "confirm_recording_deletion",
            "Confirm a prepared recording deletion job with confirmation_nonce, confirmation_text, and expected_revision. Requires Administrator role, [mcp].allow_destructive_data_writes = true, data_camera_ids scope, and writable MCP.",
            json!({
                "type": "object",
                "required": ["job_id", "confirmation_nonce", "confirmation_text", "expected_revision"],
                "properties": {
                    "job_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "confirmation_nonce": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "confirmation_text": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "expected_revision": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
        tool_def(
            "get_maintenance_job",
            "Inspect status, progress, and objects for one recording maintenance job owned by the calling Administrator.",
            single_string_arg_schema("job_id", 128),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "list_maintenance_jobs",
            "List recent recording maintenance jobs for the calling Administrator.",
            json!({
                "type": "object",
                "properties": {
                    "after_job_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::read_only(),
        ),
        tool_def(
            "cancel_maintenance_job",
            "Cancel a prepared or pending recording deletion job. Requires Administrator role, [mcp].allow_destructive_data_writes = true, data_camera_ids scope, and writable MCP.",
            single_string_arg_schema("job_id", 128),
            ToolAnnotations::write(false, true),
        ),
        tool_def(
            "preview_event_deletion",
            "Prepare a bounded (max 1000 events), nonce- and revision-guarded plan for permanent event history deletion. Always excludes retention-pinned events and excludes active bookmarks unless include_bookmarked is true. Requires Administrator role, [mcp].allow_destructive_data_writes = true, data_camera_ids scope, and writable MCP.",
            preview_event_deletion_schema(),
            ToolAnnotations::write(false, false),
        ),
        tool_def(
            "confirm_event_deletion",
            "Permanently delete events snapshotted in a prepared plan after verifying confirmation_nonce, confirmation_text, expected_revision, camera scope, and unchanged event targets. Cleans catalog indexes, reconciles analytics rollups, and unlinks unreferenced thumbnails. Requires Administrator role, [mcp].allow_destructive_data_writes = true, data_camera_ids scope, and writable MCP.",
            json!({
                "type": "object",
                "required": ["plan_id", "confirmation_nonce", "confirmation_text", "expected_revision"],
                "properties": {
                    "plan_id": { "type": "string", "minLength": 32, "maxLength": 32 },
                    "confirmation_nonce": { "type": "string", "minLength": 64, "maxLength": 64 },
                    "confirmation_text": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "expected_revision": { "type": "integer", "minimum": 1 }
                },
                "additionalProperties": false
            }),
            ToolAnnotations::write(true, false),
        ),
    ]
}

fn preview_event_deletion_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "camera_id": { "type": "string", "minLength": 1, "maxLength": 256 },
            "camera_ids": { "type": "array", "maxItems": 127, "items": { "type": "string" } },
            "event_types": { "type": "array", "maxItems": 64, "items": { "type": "string" } },
            "origins": {
                "type": "array",
                "maxItems": 4,
                "items": { "type": "string", "enum": ["camera", "keeppeek"] }
            },
            "start_ms": { "type": "integer" },
            "end_ms": { "type": "integer" },
            "event_ids": { "type": "array", "maxItems": 500, "items": { "type": "string" } },
            "include_bookmarked": {
                "type": "boolean",
                "description": "Defaults to false so active shared event bookmarks are excluded from deletion."
            },
            "purge_workflow_metadata": {
                "type": "boolean",
                "description": "Defaults to true to remove review rows (and bookmark rows when include_bookmarked is true) alongside deleted events."
            },
            "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
        },
        "additionalProperties": false
    })
}
