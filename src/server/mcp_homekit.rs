use super::{
    ServerState,
    mcp::{McpContext, ToolError},
};
use crate::{
    config::{self, UpdateHomeKitError},
    homekit::{
        HomeKitCameraStatus, HomeKitHandle, HomeKitStatus,
        config::{
            CameraHomeKitConfig, HomeKitConfig, HomeKitProfile, HomeKitStreamPreference,
            MAX_HOMEKIT_CAMERAS,
        },
    },
    mcp::protocol::ToolCallResult,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SETTINGS_UI_PATH: &str = "/settings#integrations";
const PAIRING_NOTE: &str = "Setup codes, setup URIs, QR SVGs, and private keys are excluded from MCP responses. Open Settings -> Integrations -> Apple HomeKit as an Administrator in the local web UI to reveal a camera's setup code and QR code.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageHomeKitArgs {
    action: ManageHomeKitAction,
    #[serde(default)]
    expected_revision: Option<u64>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    bind: Option<String>,
    #[serde(default)]
    port_start: Option<u16>,
    #[serde(default)]
    port_end: Option<u16>,
    #[serde(default)]
    profile: Option<HomeKitProfile>,
    #[serde(default)]
    replace_cameras: bool,
    #[serde(default)]
    cameras: Option<Vec<ManageHomeKitCameraPatch>>,
    #[serde(default)]
    camera: Option<String>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ManageHomeKitAction {
    Configure,
    ResetPairings,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManageHomeKitCameraPatch {
    camera: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option_string")]
    name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option_u16")]
    port: Option<Option<u16>>,
    #[serde(default)]
    stream_preference: Option<HomeKitStreamPreference>,
    #[serde(default)]
    audio_enabled: Option<bool>,
    #[serde(default)]
    motion_enabled: Option<bool>,
}

#[derive(Debug, Serialize)]
struct HomeKitMcpPayload {
    revision: u64,
    configuration: SanitizedHomeKitConfig,
    status: HomeKitStatus,
    settings_ui_path: &'static str,
    pairing_note: &'static str,
}

#[derive(Debug, Serialize)]
struct SanitizedHomeKitConfig {
    enabled: bool,
    bind: String,
    port_start: u16,
    port_end: u16,
    profile: HomeKitProfile,
    cameras: BTreeMap<String, CameraHomeKitConfig>,
}

fn deserialize_double_option_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

fn deserialize_double_option_u16<'de, D>(deserializer: D) -> Result<Option<Option<u16>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Some(Option::<u16>::deserialize(deserializer)?))
}

/// Reads sanitized Apple HomeKit configuration, revision, and live accessory status over MCP.
pub(super) fn tool_get_homekit_status(ctx: &McpContext<'_>) -> Result<ToolCallResult, ToolError> {
    ctx.require_admin()?;
    let handle = require_homekit_handle(ctx.state)?;
    let payload = build_payload(handle);
    ctx.audit("mcp_get_homekit_status", None, "success");
    encode_payload(&payload)
}

/// Configures Apple HomeKit export settings or resets pairings for one camera over MCP.
pub(super) fn tool_manage_homekit(
    ctx: &McpContext<'_>,
    args: Value,
) -> Result<ToolCallResult, ToolError> {
    ctx.require_write()?;
    let request: ManageHomeKitArgs = serde_json::from_value(args).map_err(|error| {
        ToolError::invalid_params(format!("invalid manage_homekit arguments: {error}"))
    })?;
    let handle = require_homekit_handle(ctx.state)?;
    match request.action {
        ManageHomeKitAction::Configure => apply_configure(ctx, handle, request),
        ManageHomeKitAction::ResetPairings => apply_reset_pairings(ctx, handle, request),
    }
}

fn apply_configure(
    ctx: &McpContext<'_>,
    handle: &HomeKitHandle,
    request: ManageHomeKitArgs,
) -> Result<ToolCallResult, ToolError> {
    let expected_revision = request.expected_revision.ok_or_else(|| {
        ToolError::invalid_params(
            "manage_homekit action 'configure' requires expected_revision from get_homekit_status",
        )
    })?;
    if request.camera.is_some() || request.confirm {
        return Err(ToolError::invalid_params(
            "camera and confirm are only valid for action 'reset_pairings'",
        ));
    }
    let Some(config_path) = ctx.state.camera_config_path.as_deref() else {
        return Err(ToolError::internal(
            "KeepPeek configuration path is unavailable for HomeKit updates",
        ));
    };

    let _update_guard = ctx
        .state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_revision = handle.revision();
    if expected_revision != current_revision {
        return Err(revision_conflict_error(expected_revision, current_revision));
    }

    let current_status = handle.status();
    let candidate = build_candidate_config(handle.config(), &current_status.cameras, request)?;
    let saved = config::update_homekit(config_path, candidate, Some(expected_revision)).map_err(
        |error| match error {
            UpdateHomeKitError::RevisionConflict { expected, current } => {
                revision_conflict_error(expected, current)
            }
            UpdateHomeKitError::Other(other) => ToolError::invalid_params(other.to_string()),
        },
    )?;

    handle
        .apply_config(saved.homekit, None)
        .map_err(|error| ToolError::internal(error.to_string()))?;
    ctx.audit("mcp_manage_homekit", Some("configure"), "success");
    encode_payload(&build_payload(handle))
}

fn apply_reset_pairings(
    ctx: &McpContext<'_>,
    handle: &HomeKitHandle,
    request: ManageHomeKitArgs,
) -> Result<ToolCallResult, ToolError> {
    if !request.confirm {
        return Err(ToolError::invalid_params(
            "manage_homekit action 'reset_pairings' requires confirm = true",
        ));
    }
    let selector = request
        .camera
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ToolError::invalid_params(
                "manage_homekit action 'reset_pairings' requires a non-empty camera selector",
            )
        })?;
    let status = handle.status();
    let profile_identity = resolve_camera_identity(selector, &status.cameras, &handle.config())?;
    handle
        .reset_pairings(&profile_identity)
        .map_err(|error| ToolError::invalid_params(error.to_string()))?;
    ctx.audit(
        "mcp_manage_homekit",
        Some(&profile_identity),
        "reset_pairings",
    );
    encode_payload(&build_payload(handle))
}

fn build_candidate_config(
    current: HomeKitConfig,
    live_cameras: &[HomeKitCameraStatus],
    request: ManageHomeKitArgs,
) -> Result<HomeKitConfig, ToolError> {
    let mut candidate = current;
    if let Some(enabled) = request.enabled {
        candidate.enabled = enabled;
    }
    if let Some(bind) = request.bind {
        candidate.bind = bind.trim().to_owned();
    }
    if let Some(port_start) = request.port_start {
        candidate.port_start = port_start;
    }
    if let Some(port_end) = request.port_end {
        candidate.port_end = port_end;
    }
    if let Some(profile) = request.profile {
        candidate.profile = profile;
    }
    if request.replace_cameras {
        candidate.cameras.clear();
    }
    if let Some(patches) = request.cameras {
        if patches.len() > MAX_HOMEKIT_CAMERAS {
            return Err(ToolError::invalid_params(format!(
                "cameras patch list exceeds maximum of {MAX_HOMEKIT_CAMERAS} entries"
            )));
        }
        for patch in patches {
            let profile_identity =
                resolve_camera_identity(patch.camera.trim(), live_cameras, &candidate)?;
            let mut entry = candidate
                .cameras
                .get(&profile_identity)
                .cloned()
                .unwrap_or_default();
            apply_camera_patch(&mut entry, patch);
            candidate.cameras.insert(profile_identity, entry);
        }
    }
    candidate
        .validate()
        .map_err(|error| ToolError::invalid_params(error.to_string()))?;
    Ok(candidate)
}

fn apply_camera_patch(entry: &mut CameraHomeKitConfig, patch: ManageHomeKitCameraPatch) {
    if let Some(enabled) = patch.enabled {
        entry.enabled = enabled;
    }
    if let Some(name_opt) = patch.name {
        entry.name = name_opt
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
    }
    if let Some(port_opt) = patch.port {
        entry.port = port_opt;
    }
    if let Some(preference) = patch.stream_preference {
        entry.stream_preference = preference;
    }
    if let Some(audio_enabled) = patch.audio_enabled {
        entry.audio_enabled = audio_enabled;
    }
    if let Some(motion_enabled) = patch.motion_enabled {
        entry.motion_enabled = motion_enabled;
    }
}

fn resolve_camera_identity(
    selector: &str,
    live_cameras: &[HomeKitCameraStatus],
    config: &HomeKitConfig,
) -> Result<String, ToolError> {
    if selector.is_empty() {
        return Err(ToolError::invalid_params(
            "HomeKit camera selector must not be empty",
        ));
    }
    if let Some(cam) = live_cameras
        .iter()
        .find(|cam| cam.profile_identity == selector || cam.camera_id == selector)
    {
        return Ok(cam.profile_identity.clone());
    }
    if config.cameras.contains_key(selector) {
        return Ok(selector.to_owned());
    }
    let name_matches: Vec<&HomeKitCameraStatus> = live_cameras
        .iter()
        .filter(|cam| {
            cam.camera_name.eq_ignore_ascii_case(selector)
                || cam.display_name.eq_ignore_ascii_case(selector)
        })
        .collect();
    match name_matches.as_slice() {
        [only] => Ok(only.profile_identity.clone()),
        [] => Err(ToolError::invalid_params(format!(
            "unknown camera '{selector}'; pass profile_identity, camera_id (IP), or camera_name from get_homekit_status"
        ))),
        _ => Err(ToolError::invalid_params(format!(
            "camera name '{selector}' matched multiple cameras; pass profile_identity or camera_id instead"
        ))),
    }
}

fn require_homekit_handle(state: &ServerState) -> Result<&HomeKitHandle, ToolError> {
    state
        .homekit
        .as_ref()
        .ok_or_else(|| ToolError::internal("Apple HomeKit service is unavailable on this server"))
}

fn revision_conflict_error(expected: u64, current: u64) -> ToolError {
    ToolError::invalid_params(format!(
        "HomeKit configuration revision conflict: expected {expected}, current is {current}; call get_homekit_status to reload"
    ))
    .with_data(json!({
        "code": "revision_conflict",
        "expected_revision": expected,
        "current_revision": current,
    }))
}

fn build_payload(handle: &HomeKitHandle) -> HomeKitMcpPayload {
    let config = handle.config();
    HomeKitMcpPayload {
        revision: handle.revision(),
        configuration: SanitizedHomeKitConfig {
            enabled: config.enabled,
            bind: config.bind,
            port_start: config.port_start,
            port_end: config.port_end,
            profile: config.profile,
            cameras: config.cameras,
        },
        status: handle.status(),
        settings_ui_path: SETTINGS_UI_PATH,
        pairing_note: PAIRING_NOTE,
    }
}

fn encode_payload(payload: &HomeKitMcpPayload) -> Result<ToolCallResult, ToolError> {
    let value = serde_json::to_value(payload).map_err(|error| {
        ToolError::internal(format!("failed to encode HomeKit MCP payload: {error}"))
    })?;
    Ok(ToolCallResult::json(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        access::{AccessManager, AccessRole, CameraAccess, IssuedCredential},
        config::mcp::McpConfig,
        homekit::{HomeKitCameraTarget, HomeKitService, connection::SnapshotError},
        mcp::protocol::ERROR_FORBIDDEN,
        privacy::PrivacyRegistry,
        runtime::Router,
        server::handle_request,
        shutdown::Shutdown,
        webrtc::WebRtc,
    };
    use rouille::{Request, Response};
    use std::sync::Arc;

    fn post_mcp(body: &Value, headers: Vec<(String, String)>, remote_addr: &str) -> Request {
        let mut all_headers = vec![
            ("Host".to_owned(), "127.0.0.1:8080".to_owned()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ];
        all_headers.extend(headers);
        Request::fake_http_from(
            remote_addr.parse().unwrap(),
            "POST",
            "/mcp",
            all_headers,
            serde_json::to_vec(body).unwrap(),
        )
    }

    fn read_json(response: Response) -> Value {
        let (mut reader, _) = response.data.into_reader_and_size();
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).unwrap();
        serde_json::from_slice(&buf).unwrap()
    }

    fn allocate_free_homekit_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(port >= 1024, "ephemeral port {port} below MIN_HOMEKIT_PORT");
        port
    }

    #[test]
    fn mcp_get_and_manage_homekit_enforce_roles_writes_revision_and_zero_secrets() {
        let dir =
            std::env::temp_dir().join(format!("keeppeek-mcp-homekit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.toml");
        let db_path = dir.join("homekit.db");
        config::write_private_file(&config_path, b"host = \"127.0.0.1\"\nport = 8080\n").unwrap();

        let profile_id = "00000000-0000-4000-8000-000000000099";
        let shutdown = Shutdown::new();
        let target = HomeKitCameraTarget {
            profile_identity: profile_id.to_owned(),
            camera_id: "192.0.2.10".to_owned(),
            camera_ip: "192.0.2.10".parse().unwrap(),
            camera_name: "Front Door".to_owned(),
            manufacturer: "KeepPeek".to_owned(),
            model: "TestCam".to_owned(),
            serial_number: "SN-10".to_owned(),
            firmware_revision: "1.0.0".to_owned(),
        };
        let service = HomeKitService::start_with_offline_mdns(
            &db_path,
            HomeKitConfig::default(),
            vec![target],
            WebRtc::default(),
            Arc::new(PrivacyRegistry::default()),
            Arc::new(|_, _, _| Err(SnapshotError::Unavailable)),
            shutdown.clone(),
        )
        .unwrap();

        let mut cfg = crate::config::Config::default();
        cfg.access.require_secure_remote = false;
        cfg.mcp = McpConfig {
            enabled: true,
            allow_writes: true,
            ..Default::default()
        };

        let access_manager = AccessManager::ephemeral(cfg.access_key);
        let IssuedCredential {
            metadata: user_meta,
            access_key: user_key,
        } = access_manager
            .create_credential(
                "Viewer",
                Some("User role test"),
                AccessRole::User,
                None,
                1_000,
            )
            .unwrap();
        access_manager
            .set_camera_access(
                user_meta.id,
                user_meta.revision,
                CameraAccess {
                    all_cameras: true,
                    group_ids: Vec::new(),
                    camera_ids: Vec::new(),
                },
            )
            .unwrap();

        let state = ServerState::new(
            &cfg,
            &std::collections::HashMap::new(),
            &std::collections::HashMap::new(),
            &crate::storage::StorageConfig::default(),
            crate::storage::RecordingDemand::new(std::time::Duration::from_secs(5)),
            WebRtc::new(),
        )
        .with_camera_config_path(config_path)
        .with_access_manager(access_manager)
        .with_homekit(service.handle());
        let (_router, router_tx) = Router::new().unwrap();

        let user_auth = vec![(
            "Authorization".to_owned(),
            format!("Bearer {}", user_key.canonical()),
        )];
        let denied = read_json(handle_request(
            &post_mcp(
                &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_homekit_status","arguments":{}}}),
                user_auth,
                "198.51.100.42:50000",
            ),
            &router_tx,
            &state,
        ));
        assert_eq!(denied["error"]["code"], ERROR_FORBIDDEN);

        // Read-only header still allows get_homekit_status, blocks manage_homekit.
        let ro_headers = vec![("X-KeepPeek-MCP-Read-Only".to_owned(), "true".to_owned())];
        let initial = read_json(handle_request(
            &post_mcp(
                &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_homekit_status","arguments":{}}}),
                ro_headers.clone(),
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        let initial_val = &initial["result"]["structuredContent"];
        assert_eq!(initial_val["revision"], 0);
        assert_eq!(initial_val["configuration"]["enabled"], false);
        assert_eq!(
            initial_val["status"]["cameras"][0]["camera_name"],
            "Front Door"
        );

        let ro_write = read_json(handle_request(
            &post_mcp(
                &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"manage_homekit","arguments":{"action":"configure","expected_revision":0,"enabled":true}}}),
                ro_headers,
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        assert_eq!(ro_write["error"]["code"], ERROR_FORBIDDEN);

        // Configure by camera_name with optimistic concurrency and verify live startup + zero secrets.
        let homekit_port = allocate_free_homekit_port();
        let updated = read_json(handle_request(
            &post_mcp(
                &json!({
                    "jsonrpc":"2.0",
                    "id":4,
                    "method":"tools/call",
                    "params":{
                        "name":"manage_homekit",
                        "arguments":{
                            "action":"configure",
                            "expected_revision":0,
                            "enabled":true,
                            "bind":"127.0.0.1",
                            "port_start":homekit_port,
                            "port_end":homekit_port,
                            "cameras":[{
                                "camera":"front door",
                                "enabled":true,
                                "name":"Porch Cam",
                                "stream_preference":"main",
                                "audio_enabled":false,
                                "motion_enabled":true
                            }]
                        }
                    }
                }),
                vec![],
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        let updated_val = &updated["result"]["structuredContent"];
        assert_eq!(updated_val["revision"], 1);
        assert_eq!(updated_val["configuration"]["enabled"], true);
        assert_eq!(
            updated_val["configuration"]["cameras"][profile_id]["name"],
            "Porch Cam"
        );
        assert_eq!(
            updated_val["status"]["cameras"][0]["state"], "running",
            "unexpected HomeKit camera status: {}",
            updated_val["status"]["cameras"][0]
        );

        let secret_reveal = service.handle().reveal_setup_payload(profile_id).unwrap();
        let serialized = updated.to_string();
        assert!(!serialized.contains(&secret_reveal.setup_code));
        assert!(!serialized.contains(&secret_reveal.setup_uri));
        assert!(!serialized.contains("X-HM://"));

        // Stale revision fails with structured revision_conflict.
        let conflict = read_json(handle_request(
            &post_mcp(
                &json!({
                    "jsonrpc":"2.0",
                    "id":5,
                    "method":"tools/call",
                    "params":{
                        "name":"manage_homekit",
                        "arguments":{"action":"configure","expected_revision":0,"enabled":false}
                    }
                }),
                vec![],
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        assert_eq!(conflict["error"]["data"]["code"], "revision_conflict");

        // Reset pairings requires confirm = true, then rotates setup code without leaking it.
        let unconfirmed = read_json(handle_request(
            &post_mcp(
                &json!({
                    "jsonrpc":"2.0",
                    "id":6,
                    "method":"tools/call",
                    "params":{
                        "name":"manage_homekit",
                        "arguments":{"action":"reset_pairings","camera":"192.0.2.10","confirm":false}
                    }
                }),
                vec![],
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        assert!(unconfirmed["error"].is_object());

        let reset = read_json(handle_request(
            &post_mcp(
                &json!({
                    "jsonrpc":"2.0",
                    "id":7,
                    "method":"tools/call",
                    "params":{
                        "name":"manage_homekit",
                        "arguments":{"action":"reset_pairings","camera":"192.0.2.10","confirm":true}
                    }
                }),
                vec![],
                "127.0.0.1:50001",
            ),
            &router_tx,
            &state,
        ));
        let rotated = service.handle().reveal_setup_payload(profile_id).unwrap();
        assert_ne!(rotated.setup_code, secret_reveal.setup_code);
        assert!(!reset.to_string().contains(&rotated.setup_code));

        shutdown.cancel();
        service.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
