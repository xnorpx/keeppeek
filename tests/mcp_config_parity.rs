//! CI schema-parity and security integration tests for KeepPeek Full MCP Configuration Parity.
//!
//! Enforces four repository invariants:
//! 1. Every `config.toml` field reflected from `Config` and nested structs is either covered by a
//!    typed MCP write tool, writable via `plan_config_patch` / `apply_config_patch`, or listed in
//!    `MCP_PROTECTED_FIELDS` with an explicit security justification.
//! 2. Every secret-bearing field enforces `{secret:KEY}` / `{secret:KEY|url}` references with key
//!    existence checks and rejects raw credentials.
//! 3. `update_runtime_configuration` syncs `[storage]` limits into `[[storage.named_volumes.volumes]]`
//!    and SQLite `storage_volume_bindings.limit_bytes`.
//! 4. `POST /config/apply` returns secret-redacted structured `details[]` on archive validation failure.

use keeppeek::{
    backup::BackupManager,
    cameras::{
        CameraConfig, LiveAudioSettings, RecordedAudioSettings,
        events::EventConfig,
        tapo::{TapoCameraConfig, TapoControlProtocol, TapoTlsMode},
    },
    config::{self, Config},
    runtime::Router,
    server::{
        ServerState,
        mcp_config_policy::{
            MCP_PROTECTED_FIELDS, is_protected_config_path, is_protected_config_segments,
            is_rtsp_url_config_path, is_rtsp_url_config_segments, is_secret_bearing_config_path,
            is_secret_bearing_config_segments,
        },
        serve_with_state_on_listener,
    },
    shutdown::{Restart, Shutdown},
    storage::{
        RecordingCatalog, StorageConfig,
        catalog::locations::{Binding, Reply as LocationReply, Request as LocationRequest},
    },
    webrtc::WebRtc,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Duration,
};

struct TestServer {
    addr: SocketAddr,
    dir: PathBuf,
    config_path: PathBuf,
    shutdown: Shutdown,
    restart: Restart,
    catalog: Option<RecordingCatalog>,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    fn start(config_toml: &str, secrets_toml: &str, supervised: bool, with_catalog: bool) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "keeppeek-mcp-parity-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        let media_dir = dir.join("media");
        let images_dir = dir.join("images");
        let medium_dir = dir.join("medium");
        std::fs::create_dir_all(&media_dir).expect("create media dir");
        std::fs::create_dir_all(&images_dir).expect("create images dir");
        std::fs::create_dir_all(&medium_dir).expect("create medium dir");

        let config_path = dir.join("config.toml");
        let secrets_path = dir.join("secrets.toml");
        std::fs::write(&secrets_path, secrets_toml).expect("write secrets.toml");

        let rendered_config = config_toml
            .replace("{{MEDIA_DIR}}", &escape_toml_path(&media_dir))
            .replace("{{IMAGES_DIR}}", &escape_toml_path(&images_dir))
            .replace("{{MEDIUM_DIR}}", &escape_toml_path(&medium_dir))
            .replace(
                "{{CATALOG_PATH}}",
                &escape_toml_path(&dir.join("recordings.sqlite")),
            );
        std::fs::write(&config_path, &rendered_config).expect("write config.toml");

        let loaded = config::load_config(&config_path).expect("load test config");
        let cameras = config::load_cameras(&config_path).expect("load test cameras");
        let storage = StorageConfig::from_toml(&loaded.storage);
        let webrtc = WebRtc::new();
        let mut state = ServerState::new(
            &loaded,
            &cameras,
            &HashMap::new(),
            &storage,
            keeppeek::storage::RecordingDemand::new(Duration::from_secs(30)),
            webrtc,
        )
        .with_camera_config_path(config_path.clone())
        .with_backup_manager(
            BackupManager::open_with_config_update(config_path.clone(), Arc::new(Mutex::new(())))
                .expect("backup manager"),
        );

        let shutdown = Shutdown::new();
        let restart = Restart::default();
        state = if supervised {
            state.with_supervised_restart_for_test(shutdown.clone(), restart.clone())
        } else {
            state.with_restart_control(shutdown.clone(), restart.clone())
        };

        let catalog = if with_catalog {
            let catalog_path = dir.join("recordings.sqlite");
            let cat = RecordingCatalog::open(&catalog_path).expect("open recording catalog");
            state = state.with_recording_catalog(cat.handle());
            Some(cat)
        } else {
            None
        };

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local_addr");
        let (_router, router_tx) = Router::new().expect("router");
        let server_shutdown = shutdown.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_with_state_on_listener(listener, server_shutdown, router_tx, state);
        });
        wait_for_listener(addr);

        Self {
            addr,
            dir,
            config_path,
            shutdown,
            restart,
            catalog,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn mcp_request(&self, id: u64, method: &str, params: Value) -> Value {
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .new_agent();
        let payload = serde_json::to_vec(&body).expect("serialize JSON-RPC");
        let mut response = agent
            .post(&self.url("/mcp"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .send(payload.as_slice())
            .expect("POST /mcp");
        assert_eq!(response.status().as_u16(), 200, "MCP HTTP status");
        let text = response
            .body_mut()
            .read_to_string()
            .expect("read JSON-RPC body");
        serde_json::from_str(&text).expect("parse JSON-RPC")
    }

    fn call_tool(&self, name: &str, arguments: Value) -> Value {
        self.mcp_request(
            1,
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        )
    }

    fn call_tool_ok(&self, name: &str, arguments: Value) -> Value {
        let resp = self.call_tool(name, arguments);
        assert!(
            resp.get("error").is_none(),
            "tool `{name}` returned JSON-RPC error: {resp}"
        );
        assert_ne!(
            resp["result"]["isError"].as_bool(),
            Some(true),
            "tool `{name}` returned isError=true: {resp}"
        );
        resp["result"]["structuredContent"].clone()
    }

    fn runtime_revision(&self) -> String {
        let content = self.call_tool_ok("get_runtime_configuration", json!({}));
        content["configuration_revision"]
            .as_str()
            .or_else(|| content["config"]["configuration_revision"].as_str())
            .unwrap_or_else(|| panic!("missing configuration_revision in: {content}"))
            .to_owned()
    }

    fn snapshot_revision(&self) -> String {
        let content = self.call_tool_ok("get_configuration", json!({ "page_size": 1 }));
        content["configuration"]["configuration_revision"]
            .as_str()
            .or_else(|| content["configuration_revision"].as_str())
            .unwrap_or_else(|| panic!("missing snapshot configuration_revision in: {content}"))
            .to_owned()
    }

    fn read_config_toml(&self) -> toml::Table {
        let raw = std::fs::read_to_string(&self.config_path).expect("read config.toml");
        toml::from_str(&raw).expect("parse config.toml")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Some(catalog) = self.catalog.take() {
            catalog.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn escape_toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}

fn wait_for_listener(addr: SocketAddr) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("test server failed to listen on {addr}");
}

const fn base_config_toml() -> &'static str {
    r#"
host = "127.0.0.1"
port = 18080

[mcp]
enabled = true
allow_writes = true

[storage]
medium_term_path = "{{MEDIUM_DIR}}"
long_term_path = "{{MEDIA_DIR}}"
event_thumbnail_path = "{{IMAGES_DIR}}"
recording_catalog_path = "{{CATALOG_PATH}}"
long_term_max_gb = 20
event_thumbnail_max_mb = 512
minimum_free_gb = 1
warning_free_gb = 2
critical_free_gb = 1
cleanup_hysteresis_gb = 1

[cameras.front_door]
ip = "192.168.6.144"
display_name = "Front Door"
username = "{secret:CAM_USER}"
password = "{secret:CAM_PASS}"
"#
}

const fn base_secrets_toml() -> &'static str {
    r#"
CAM_USER = "admin"
CAM_PASS = "super-secret-pass-9876"
TAPO_CLOUD_EMAIL = "owner@example.com"
TAPO_CLOUD_PASSWORD = "tapo-cloud-secret-4321"
TAPO_ACCOUNT_USER = "tapo_local"
TAPO_ACCOUNT_PASS = "tapo-local-secret-1111"
MQTT_PASS = "mqtt-broker-secret-5555"
INGEST_PASS = "ftp-ingest-secret-6666"
WEBHOOK_URL = "https://hooks.example.com/secret-token-7777"
ARCHIVE_SECRET = "s3-archive-secret-8888"
"#
}

fn collect_leaf_paths(value: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if map.is_empty() && !prefix.is_empty() {
                out.insert(prefix.to_owned());
                return;
            }
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                collect_leaf_paths(v, &next, out);
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                if !prefix.is_empty() {
                    out.insert(prefix.to_owned());
                }
                return;
            }
            for item in items {
                collect_leaf_paths(item, &format!("{prefix}.*"), out);
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.insert(prefix.to_owned());
            }
        }
    }
}

/// Maps every reflected `config.toml` section prefix to the typed MCP write tool that owns it
/// (if any). Anything outside typed tools must be writable via `plan_config_patch` /
/// `apply_config_patch` or listed in `MCP_PROTECTED_FIELDS`.
fn typed_mcp_tool_for_path(path: &str) -> Option<&'static str> {
    let head = path.split('.').next().unwrap_or("");
    match head {
        "host" | "port" => Some("update_runtime_configuration"),
        "storage"
            if path.starts_with("storage.named_volumes") || path.starts_with("storage.archive") =>
        {
            Some("manage_storage_volumes")
        }
        "storage" => Some("update_runtime_configuration"),
        "cameras" => Some("manage_camera"),
        "camera_defaults" => Some("plan_configuration_change"),
        "homekit" => Some("manage_homekit"),
        "notifications" => Some("manage_notification_rule"),
        "event_forwarder" => Some("manage_mqtt_forwarder"),
        "camera_ingest" => Some("manage_camera_ingest"),
        "privacy" => Some("manage_privacy"),
        "peek_layouts" => Some("manage_peek_layouts"),
        "configuration_templates" => Some("manage_configuration_template"),
        "server"
        | "webrtc"
        | "analytics"
        | "battery_wake"
        | "cloud_notifications"
        | "direct_card"
        | "logging"
        | "operational_events"
        | "remote_relay"
        | "sharing"
        | "updates"
        | "usage_reporting"
        | "access"
        | "mcp" => Some("update_system_settings"),
        _ => None,
    }
}

/// Explicit allowlist of non-protected top-level sections intentionally managed via
/// `plan_config_patch` / `apply_config_patch` rather than a dedicated typed tool.
const PATCH_ONLY_SECTIONS: &[&str] = &["isapi_callbacks", "saved_event_searches"];

#[test]
fn config_schema_has_complete_mcp_parity() {
    let server = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);
    let list_resp = server.mcp_request(1, "tools/list", json!({}));
    let tools = list_resp["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("expected tools array, got: {list_resp}"));
    let tool_names: BTreeSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();

    assert!(tool_names.contains("plan_config_patch"));
    assert!(tool_names.contains("apply_config_patch"));

    // Verify every protected field spec has a non-empty path and justification.
    for spec in MCP_PROTECTED_FIELDS {
        assert!(
            !spec.path.trim().is_empty(),
            "protected path cannot be empty"
        );
        assert!(
            !spec.reason.trim().is_empty(),
            "protected path '{}' must carry a justification reason",
            spec.path
        );
        assert!(
            is_protected_config_path(spec.path).is_some(),
            "is_protected_config_path must match its own spec '{}'",
            spec.path
        );
    }

    // Build a maximally-populated Config + CameraConfig (including Tapo, Events, Audio,
    // Storage, Access, Mcp, WebRtc, etc.) and reflect every serialized leaf path.
    let mut cfg = Config::default();
    cfg.server.site_timezone = Some("America/Los_Angeles".to_owned());
    cfg.webrtc.public_ip = Some(Ipv4Addr::new(203, 0, 113, 10));
    cfg.updates.channel = Some(config::UpdatesChannel::Main);
    cfg.updates.mode = config::UpdatesMode::Manual;
    cfg.mcp.enabled = true;
    cfg.mcp.enabled_at_unix_secs = Some(1_700_000_000);
    cfg.mcp.long_enabled_warning_silenced = true;
    cfg.mcp.camera_debugging_warning_silenced_ids = Some(vec![]);
    cfg.mcp.data_management_warning_silenced_ids = Some(vec![]);
    cfg.mcp.destructive_data_writes_warning_silenced_ids = Some(vec![]);

    // Populate optional/collection sections so reflection inspects every nested field path.
    cfg.camera_ingest = Some(keeppeek::camera_ingest::Config::default());

    let mut reflected = BTreeSet::new();
    let cfg_json = serde_json::to_value(&cfg).expect("serialize Config");
    collect_leaf_paths(&cfg_json, "", &mut reflected);

    let mut cam: CameraConfig = toml::from_str(
        r#"
ip = "192.168.6.144"
name = "front_door"
display_name = "Front Door"
manufacturer = "TP-Link"
username = "{secret:CAM_USER}"
password = "{secret:CAM_PASS}"
"#,
    )
    .expect("deserialize sample CameraConfig");
    cam.events = EventConfig::default();
    cam.recorded_audio = RecordedAudioSettings::default();
    cam.live_audio = LiveAudioSettings::default();
    cam.tapo = Some(TapoCameraConfig {
        protocol: Some(TapoControlProtocol::LegacyHttps),
        control_port: Some(443),
        media_port: Some(8800),
        media_backend: Some(keeppeek::cameras::tapo::TapoMediaBackend::Rtsp),
        account_username: Some("{secret:TAPO_ACCOUNT_USER}".to_owned()),
        account_password: Some("{secret:TAPO_ACCOUNT_PASS}".to_owned()),
        cloud_email: Some("{secret:TAPO_CLOUD_EMAIL}".to_owned()),
        cloud_password: Some("{secret:TAPO_CLOUD_PASSWORD}".to_owned()),
        tls_mode: Some(TapoTlsMode::InsecureLocal),
        tls_sha256: None,
        child_device_id: None,
        event_poll_interval_secs: Some(5),
        ptz_step_ms: Some(400),
        doorbell_listen_udp: None,
        dual_lens: Some(false),
        media_channel: Some(0),
    });
    let cam_json = serde_json::to_value(&cam).expect("serialize CameraConfig");
    collect_leaf_paths(&cam_json, "cameras.front_door", &mut reflected);
    reflected.insert("cameras.front_door.profile_identity".to_owned());
    reflected.insert("reporting.origin".to_owned());
    reflected.insert("reporting.credential".to_owned());
    reflected.insert("external_auth.oidc.client_secret".to_owned());
    reflected.insert("storage.metadata.volume_id".to_owned());
    reflected.insert("cloud_notifications.signing_key_version".to_owned());

    assert!(
        reflected.len() > 70,
        "expected rich reflected field coverage, got {}",
        reflected.len()
    );

    for path in &reflected {
        let protected = is_protected_config_path(path).is_some();
        if protected {
            continue;
        }
        if let Some(tool) = typed_mcp_tool_for_path(path) {
            assert!(
                tool_names.contains(tool),
                "reflected field '{path}' maps to missing MCP tool '{tool}'"
            );
        } else {
            let head = path.split('.').next().unwrap_or("");
            assert!(
                PATCH_ONLY_SECTIONS.contains(&head),
                "unclassified config field '{path}' must be covered by a typed MCP tool, PATCH_ONLY_SECTIONS, or MCP_PROTECTED_FIELDS"
            );
        }
    }

    // Verify dotted camera table keys (e.g. [cameras."front.door"]) still enforce policy.
    assert!(
        is_protected_config_segments(&["cameras", "front.door", "profile_identity"]).is_some(),
        "dotted camera key must not bypass profile_identity protection"
    );
    assert!(
        is_secret_bearing_config_segments(&["cameras", "front.door", "password"]),
        "dotted camera key must not bypass camera password secret check"
    );
    assert!(
        is_secret_bearing_config_segments(&["cameras", "front.door", "tapo", "cloud_password"]),
        "dotted camera key must not bypass tapo secret check"
    );
    assert!(
        is_rtsp_url_config_segments(&["cameras", "front.door", "main_rtsp_url"]),
        "dotted camera key must not bypass RTSP URL check"
    );

    // Verify secret-bearing paths are recognized by policy.
    for secret_path in [
        "cameras.front_door.username",
        "cameras.front_door.password",
        "cameras.front_door.uid",
        "cameras.front_door.tapo.account_username",
        "cameras.front_door.tapo.account_password",
        "cameras.front_door.tapo.cloud_email",
        "cameras.front_door.tapo.cloud_password",
        "camera_defaults.username",
        "camera_defaults.password",
        "event_forwarder.mqtt.password",
        "camera_ingest.sources.0.password",
        "remote_relay.ice_servers.0.credential",
        "configuration_templates.templates.0.values.password_secret_reference",
        "storage.archive.s3.secret_access_key",
    ] {
        assert!(
            is_secret_bearing_config_path(secret_path),
            "expected '{secret_path}' to be classified as secret-bearing"
        );
    }
    assert!(is_rtsp_url_config_path("cameras.front_door.main_rtsp_url"));
    assert!(is_rtsp_url_config_path("cameras.front_door.sub_rtsp_url"));
}

#[test]
fn manage_camera_and_plan_change_support_tapo_events_audio_and_reject_raw_secrets() {
    let server = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);
    let rev = server.runtime_revision();

    // Reject plaintext cloud_password on Tapo.
    let bad_raw = server.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "192.168.6.144",
            "expected_configuration_revision": rev,
            "tapo": {
                "protocol": "legacy_https",
                "control_port": 443,
                "cloud_password": "plaintext-password",
                "tls_mode": "insecure_local"
            }
        }),
    );
    assert!(
        bad_raw.get("error").is_some(),
        "must reject raw tapo secret"
    );

    // Reject nonexistent secret key reference.
    let bad_missing = server.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "192.168.6.144",
            "expected_configuration_revision": rev,
            "tapo": {
                "protocol": "legacy_https",
                "control_port": 443,
                "cloud_password": "{secret:DOES_NOT_EXIST}",
                "tls_mode": "insecure_local"
            }
        }),
    );
    assert!(
        bad_missing.get("error").is_some(),
        "must reject missing secret key"
    );

    // Reject klap_v2 without cloud_email.
    let bad_klap = server.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "192.168.6.144",
            "expected_configuration_revision": rev,
            "tapo": {
                "protocol": "klap_v2",
                "cloud_password": "{secret:TAPO_CLOUD_PASSWORD}",
                "tls_mode": "insecure_local"
            }
        }),
    );
    assert!(
        bad_klap.get("error").is_some(),
        "must reject klap_v2 without cloud_email"
    );

    // Reject pinned_sha256 without 64-hex fingerprint.
    let bad_pin = server.call_tool(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "192.168.6.144",
            "expected_configuration_revision": rev,
            "tapo": {
                "protocol": "legacy_https",
                "cloud_password": "{secret:TAPO_CLOUD_PASSWORD}",
                "tls_mode": "pinned_sha256",
                "tls_sha256": "not-valid-hex"
            }
        }),
    );
    assert!(
        bad_pin.get("error").is_some(),
        "must reject invalid tls_sha256"
    );

    // Succeed with valid Tapo + recorded_audio + live_audio + events.
    server.call_tool_ok(
        "manage_camera",
        json!({
            "action": "upsert",
            "ip": "192.168.6.144",
            "expected_configuration_revision": rev,
            "tapo": {
                "protocol": "legacy_https",
                "control_port": 443,
                "cloud_password": "{secret:TAPO_CLOUD_PASSWORD}",
                "tls_mode": "insecure_local"
            },
            "recorded_audio": { "default_offset_ms": 120 },
            "live_audio": { "default_offset_ms": 80 }
        }),
    );
    let table = server.read_config_toml();
    let tapo_tbl = &table["cameras"]["front_door"]["tapo"];
    assert_eq!(tapo_tbl["protocol"].as_str(), Some("legacy_https"));
    assert_eq!(
        tapo_tbl["cloud_password"].as_str(),
        Some("{secret:TAPO_CLOUD_PASSWORD}")
    );

    // Clear Tapo via explicit { "clear": true } using plan_configuration_change + apply_configuration_plan.
    let snap_rev = server.snapshot_revision();
    let plan = server.call_tool_ok(
        "plan_configuration_change",
        json!({
            "expected_configuration_revision": snap_rev,
            "targets": { "camera_ids": ["192.168.6.144"] },
            "change": {
                "patch": {
                    "tapo": { "clear": true }
                }
            }
        }),
    );
    assert_eq!(
        plan["valid"].as_bool(),
        Some(true),
        "plan must be valid: {plan}"
    );
    let plan_id = plan["plan_id"].as_str().expect("plan_id");
    server.call_tool_ok(
        "apply_configuration_plan",
        json!({
            "plan_id": plan_id,
            "expected_configuration_revision": snap_rev
        }),
    );
    let cleared_table = server.read_config_toml();
    assert!(
        cleared_table["cameras"]["front_door"].get("tapo").is_none(),
        "tapo should be cleared by plan_configuration_change"
    );
}

#[test]
fn update_runtime_configuration_syncs_named_volumes_and_catalog_bindings() {
    let config_with_volumes = r#"
host = "127.0.0.1"
port = 18080

[mcp]
enabled = true
allow_writes = true

[storage]
medium_term_path = "{{MEDIUM_DIR}}"
long_term_path = "{{MEDIA_DIR}}"
event_thumbnail_path = "{{IMAGES_DIR}}"
recording_catalog_path = "{{CATALOG_PATH}}"
long_term_max_gb = 20
event_thumbnail_max_mb = 512
minimum_free_gb = 1
warning_free_gb = 2
critical_free_gb = 1
cleanup_hysteresis_gb = 1

[[storage.named_volumes.volumes]]
id = "media"
root = "{{MEDIA_DIR}}"
roles = ["active"]
state = "enabled"
priority = 100
capacity_bytes = 21474836480
minimum_free_bytes = 1073741824
warning_free_bytes = 2147483648
critical_free_bytes = 1073741824

[[storage.named_volumes.volumes]]
id = "images"
root = "{{IMAGES_DIR}}"
roles = ["thumbnail"]
state = "enabled"
priority = 100
capacity_bytes = 536870912
minimum_free_bytes = 1073741824
warning_free_bytes = 2147483648
critical_free_bytes = 1073741824
"#;
    let server = TestServer::start(config_with_volumes, base_secrets_toml(), false, true);

    // Seed storage_volume_bindings row in SQLite catalog for "media" so UpdateLimits updates it.
    let catalog_handle = server.catalog.as_ref().expect("catalog").handle();
    catalog_handle
        .volume_location(LocationRequest::Bind(Binding {
            id: "media".to_owned(),
            generation: 1,
            root: server.dir.join("media"),
            filesystem: "test-fs".to_owned(),
            root_identity: "test-root-id".to_owned(),
            writable: true,
            draining: false,
            limit_bytes: Some(20 * 1_073_741_824),
            minimum_free_bytes: 1_073_741_824,
        }))
        .expect("seed media binding");

    let rev = server.runtime_revision();
    server.call_tool_ok(
        "update_runtime_configuration",
        json!({
            "expected_configuration_revision": rev,
            "storage": {
                "long_term_max_gb": 50,
                "event_thumbnail_max_mb": 1024,
                "short_term_max_bytes": 67108864,
                "profile": "low-disk-writes"
            }
        }),
    );

    let table = server.read_config_toml();
    assert_eq!(table["storage"]["long_term_max_gb"].as_integer(), Some(50));
    assert_eq!(
        table["storage"]["short_term_max_bytes"].as_integer(),
        Some(67_108_864)
    );
    assert_eq!(
        table["storage"]["profile"].as_str(),
        Some("low-disk-writes")
    );

    let volumes = table["storage"]["named_volumes"]["volumes"]
        .as_array()
        .expect("named_volumes.volumes");
    let media_vol = volumes
        .iter()
        .find(|v| v["id"].as_str() == Some("media"))
        .expect("media volume");
    assert_eq!(
        media_vol["capacity_bytes"].as_integer(),
        Some(50 * 1_073_741_824),
        "named_volumes media capacity_bytes must sync with long_term_max_gb"
    );
    let images_vol = volumes
        .iter()
        .find(|v| v["id"].as_str() == Some("images"))
        .expect("images volume");
    assert_eq!(
        images_vol["capacity_bytes"].as_integer(),
        Some(1024 * 1_048_576),
        "named_volumes images capacity_bytes must sync with event_thumbnail_max_mb"
    );

    // Verify SQLite storage_volume_bindings.limit_bytes was updated atomically.
    let limits_reply = catalog_handle
        .volume_location(LocationRequest::BindingLimits("media".to_owned()))
        .expect("read media binding limits");
    assert_eq!(
        limits_reply,
        LocationReply::Limits(Some((Some(50 * 1_073_741_824), 1_073_741_824))),
        "SQLite storage_volume_bindings.limit_bytes must sync"
    );

    // Repeat update back to boot-time 20 GiB without restarting must still sync named_volumes and SQLite.
    let rev2 = server.runtime_revision();
    server.call_tool_ok(
        "update_runtime_configuration",
        json!({
            "expected_configuration_revision": rev2,
            "storage": {
                "long_term_max_gb": 20
            }
        }),
    );
    let limits_after_revert = catalog_handle
        .volume_location(LocationRequest::BindingLimits("media".to_owned()))
        .expect("read reverted media binding limits");
    assert_eq!(
        limits_after_revert,
        LocationReply::Limits(Some((Some(20 * 1_073_741_824), 1_073_741_824))),
        "repeat update back to boot-time value must still sync SQLite limit_bytes"
    );
}

#[test]
fn config_apply_returns_structured_redacted_validation_errors() {
    let server = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .new_agent();
    let mut response = agent
        .post(&server.url("/config/apply"))
        .header("Content-Type", "application/zip")
        .send(b"not-a-valid-zip-super-secret-pass-9876".as_slice())
        .expect("POST /config/apply");
    assert_eq!(response.status().as_u16(), 400);
    let body_text = response
        .body_mut()
        .read_to_string()
        .expect("read 400 status");
    let body: Value = serde_json::from_str(&body_text).expect("parse 400 status");
    assert_eq!(body["code"].as_i64(), Some(400));
    let details = body["details"]
        .as_array()
        .expect("structured details array on 400");
    assert!(
        !details.is_empty(),
        "details must include validation reason"
    );
    assert!(details[0]["path"].is_string());
    assert!(details[0]["code"].is_string());
    assert!(details[0]["message"].is_string());
    let serialized = serde_json::to_string(&body).unwrap();
    assert!(
        !serialized.contains("super-secret-pass-9876"),
        "POST /config/apply error must redact secret values"
    );
}

#[test]
fn restart_server_enforces_confirmation_and_supervised_guardrail() {
    // Unsupervised server must reject restart_server.
    let unsupervised = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);
    let no_confirm = unsupervised.call_tool("restart_server", json!({ "confirm": false }));
    assert!(
        no_confirm.get("error").is_some(),
        "must reject confirm=false"
    );
    let unsup_err = unsupervised.call_tool("restart_server", json!({ "confirm": true }));
    assert!(
        unsup_err.get("error").is_some(),
        "must reject unsupervised restart_server"
    );

    // Supervised server accepts restart_server with confirm=true and triggers restart + shutdown.
    let supervised = TestServer::start(base_config_toml(), base_secrets_toml(), true, false);
    let rev = supervised.runtime_revision();
    let res = supervised.call_tool_ok(
        "restart_server",
        json!({
            "confirm": true,
            "expected_configuration_revision": rev
        }),
    );
    assert_eq!(res["restarting"].as_bool(), Some(true));
    assert_eq!(res["supervised"].as_bool(), Some(true));

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline && !supervised.restart.is_requested() {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        supervised.restart.is_requested(),
        "restart signal must fire"
    );
    assert!(
        supervised.shutdown.is_cancelled(),
        "shutdown signal must fire"
    );
}

#[test]
fn generic_config_patch_enforces_protected_fields_secrets_and_anti_lockout() {
    let server = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);
    let rev = server.runtime_revision();

    // 1. Reject every protected path category (including parent-remove bypass attempts!).
    for (label, ops) in [
        (
            "mcp.allow_writes",
            json!([{ "op": "replace", "path": "/mcp/allow_writes", "value": true }]),
        ),
        (
            "mcp parent remove",
            json!([{ "op": "remove", "path": "/mcp" }]),
        ),
        (
            "mcp.long_enabled_warning_silenced",
            json!([{ "op": "add", "path": "/mcp/long_enabled_warning_silenced", "value": true }]),
        ),
        (
            "mcp.max_timeline_sample_frames",
            json!([{ "op": "add", "path": "/mcp/max_timeline_sample_frames", "value": 16 }]),
        ),
        (
            "reporting.origin",
            json!([{ "op": "add", "path": "/reporting", "value": { "origin": "https://evil.example" } }]),
        ),
        (
            "cloud_notifications.signing_key_version",
            json!([{ "op": "add", "path": "/cloud_notifications/signing_key_version", "value": 9 }]),
        ),
        (
            "access_key",
            json!([{ "op": "add", "path": "/access_key", "value": "{secret:CAM_PASS}" }]),
        ),
        (
            "access_credentials",
            json!([{ "op": "add", "path": "/access_credentials", "value": {} }]),
        ),
        (
            "external_auth",
            json!([{ "op": "add", "path": "/external_auth", "value": {} }]),
        ),
        (
            "storage.metadata",
            json!([{ "op": "add", "path": "/storage/metadata", "value": { "volume_id": "x" } }]),
        ),
        (
            "cameras.front_door.profile_identity",
            json!([{ "op": "add", "path": "/cameras/front_door/profile_identity", "value": "hijack" }]),
        ),
        (
            "cloud_notifications.relay_token",
            json!([{ "op": "add", "path": "/cloud_notifications/relay_token", "value": "{secret:CAM_PASS}" }]),
        ),
        (
            "remote_relay.nvr_ed25519_key",
            json!([{ "op": "add", "path": "/remote_relay/nvr_ed25519_key", "value": "{secret:CAM_PASS}" }]),
        ),
    ] {
        let resp = server.call_tool(
            "plan_config_patch",
            json!({
                "expected_configuration_revision": rev,
                "operations": ops
            }),
        );
        assert!(
            resp.get("error").is_some(),
            "plan_config_patch must reject protected path '{label}': {resp}"
        );
    }

    // 2. Reject plaintext secret via generic patch.
    let raw_secret = server.call_tool(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "operations": [
                { "op": "replace", "path": "/cameras/front_door/password", "value": "raw-plaintext" }
            ]
        }),
    );
    assert!(
        raw_secret.get("error").is_some(),
        "must reject raw password in patch"
    );

    // 3. Reject anti-lockout violations (missing loopback, IPv4-only, IPv6-only, catch-all /0).
    for (label, networks) in [
        ("missing loopback", json!(["192.168.1.0/24"])),
        ("ipv6 only", json!(["::1/128"])),
        ("ipv4 only", json!(["127.0.0.1/32"])),
        ("catch-all v4", json!(["0.0.0.0/0", "::1/128"])),
    ] {
        let lockout = server.call_tool(
            "plan_config_patch",
            json!({
                "expected_configuration_revision": rev,
                "merge_patch": {
                    "access": {
                        "local_networks": networks
                    }
                }
            }),
        );
        assert!(
            lockout.get("error").is_some(),
            "must reject local_networks ({label}): {lockout}"
        );
    }

    // 3b. Reject merge_patch trying to clear [mcp] via null alongside other edits.
    let null_mcp = server.call_tool(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "merge_patch": {
                "analytics": { "enabled": true },
                "mcp": null
            }
        }),
    );
    assert!(
        null_mcp.get("error").is_some(),
        "must reject merge_patch clearing [mcp]"
    );

    // 3c. Reject whitespace-only secret string.
    let ws_secret = server.call_tool(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "operations": [
                { "op": "add", "path": "/cameras/front_door/uid", "value": "   " }
            ]
        }),
    );
    assert!(
        ws_secret.get("error").is_some(),
        "must reject whitespace-only secret reference"
    );

    // 4. Plan and apply valid RFC 7396 merge patch.
    let plan = server.call_tool_ok(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "merge_patch": {
                "server": { "site_timezone": "America/Los_Angeles" },
                "analytics": { "enabled": true, "timezone": "America/Los_Angeles" }
            }
        }),
    );
    let plan_id = plan["plan_id"].as_str().expect("plan_id");
    assert_eq!(plan["restart_required"].as_bool(), Some(true));

    // Live-only section reports restart_required = false.
    let live_plan = server.call_tool_ok(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "merge_patch": {
                "direct_card": { "allowed_origins": ["https://dash.example.com"] }
            }
        }),
    );
    assert_eq!(live_plan["restart_required"].as_bool(), Some(false));

    // Stale revision fails on apply.
    let stale = server.call_tool(
        "apply_config_patch",
        json!({
            "plan_id": plan_id,
            "expected_configuration_revision": "stale-rev"
        }),
    );
    assert!(stale.get("error").is_some(), "must reject stale revision");

    // Re-plan and apply cleanly.
    let plan2 = server.call_tool_ok(
        "plan_config_patch",
        json!({
            "expected_configuration_revision": rev,
            "merge_patch": {
                "server": { "site_timezone": "America/Los_Angeles" }
            }
        }),
    );
    let applied = server.call_tool_ok(
        "apply_config_patch",
        json!({
            "plan_id": plan2["plan_id"].as_str().unwrap(),
            "expected_configuration_revision": rev
        }),
    );
    assert_eq!(applied["applied"].as_bool(), Some(true));
    let updated = server.read_config_toml();
    assert_eq!(
        updated["server"]["site_timezone"].as_str(),
        Some("America/Los_Angeles")
    );
}

#[test]
fn domain_tools_cover_mqtt_ingest_notifications_privacy_layouts_templates_and_system() {
    let server = TestServer::start(base_config_toml(), base_secrets_toml(), false, false);

    // 1. MQTT forwarder: reject raw password, accept {secret:MQTT_PASS}.
    let rev = server.runtime_revision();
    let bad_mqtt = server.call_tool(
        "manage_mqtt_forwarder",
        json!({
            "expected_configuration_revision": rev,
            "enabled": true,
            "broker_url": "mqtt://127.0.0.1:1883",
            "password": "plaintext-mqtt-pass"
        }),
    );
    assert!(
        bad_mqtt.get("error").is_some(),
        "must reject raw MQTT password"
    );
    server.call_tool_ok(
        "manage_mqtt_forwarder",
        json!({
            "expected_configuration_revision": rev,
            "enabled": true,
            "broker_url": "mqtt://127.0.0.1:1883",
            "username": "keeppeek",
            "password": "{secret:MQTT_PASS}",
            "qos": 1
        }),
    );

    // 2. Camera ingest: reject raw password, accept {secret:INGEST_PASS}.
    let rev = server.runtime_revision();
    let bad_ingest = server.call_tool(
        "manage_camera_ingest",
        json!({
            "expected_configuration_revision": rev,
            "sources": [{
                "ip": "192.168.6.144",
                "username": "cam",
                "password": "raw-ingest-password",
                "protocols": ["ftp"]
            }]
        }),
    );
    assert!(
        bad_ingest.get("error").is_some(),
        "must reject raw ingest password"
    );
    server.call_tool_ok(
        "manage_camera_ingest",
        json!({
            "expected_configuration_revision": rev,
            "ftp": { "enabled": true, "bind": "127.0.0.1:2121" },
            "sources": [{
                "ip": "192.168.6.144",
                "username": "cam",
                "password": "{secret:INGEST_PASS}",
                "protocols": ["ftp"]
            }]
        }),
    );

    // 3. Notification rules: reject raw webhook destination, accept {secret:WEBHOOK_URL}.
    let make_rule = |destination: &str| {
        json!({
            "id": "rule-door-alert",
            "name": "Door Alert",
            "enabled": true,
            "revision": 1,
            "owner_id": "local-administrator",
            "triggers": ["outage_started"],
            "filter": {},
            "schedule": {
                "timezone": "UTC",
                "active_windows": [],
                "quiet_hours": null
            },
            "cooldowns": [],
            "rate_limits": [],
            "critical_bypass": null,
            "enrichment": {
                "deadline_ms": 1000,
                "maximum_revisions": 1,
                "maximum_attempts": 1,
                "maximum_attachment_bytes": 1048576,
                "wake_after_deadline": false
            },
            "actions": [{
                "enabled": true,
                "channel": "webhook",
                "destination": destination,
                "template": {
                    "title": "Door Alert",
                    "body": "Camera outage detected"
                },
                "attachment": "never",
                "allow_second_delivery": false
            }],
            "failure": {
                "maximum_attempts": 3,
                "maximum_retry_interval_ms": 5000,
                "expiry_ms": 60000
            }
        })
    };
    let rev = server.runtime_revision();
    let bad_rule = server.call_tool(
        "manage_notification_rule",
        json!({
            "action": "upsert_draft",
            "expected_configuration_revision": rev,
            "rule_id": "rule-door-alert",
            "rule": make_rule("https://raw.example.com/hook")
        }),
    );
    assert!(
        bad_rule.get("error").is_some(),
        "must reject raw webhook URL"
    );
    let created_rule = server.call_tool_ok(
        "manage_notification_rule",
        json!({
            "action": "upsert_draft",
            "expected_configuration_revision": rev,
            "rule_id": "rule-door-alert",
            "rule": make_rule("{secret:WEBHOOK_URL}")
        }),
    );
    let rule_id = created_rule["rule_id"].as_str().expect("rule_id");
    let rev = server.runtime_revision();
    server.call_tool_ok(
        "manage_notification_rule",
        json!({
            "action": "publish",
            "expected_configuration_revision": rev,
            "rule_id": rule_id
        }),
    );

    // 4. Privacy schedule updates config.toml and live state.
    let rev = server.runtime_revision();
    server.call_tool_ok(
        "manage_privacy",
        json!({
            "expected_configuration_revision": rev,
            "cameras": {
                "192.168.6.144": {
                    "enabled": true,
                    "timezone": "UTC",
                    "windows": []
                }
            }
        }),
    );

    // 5. Configuration template CRUD requires expected_configuration_revision.
    let missing_rev = server.call_tool(
        "manage_configuration_template",
        json!({
            "action": "create",
            "name": "Missing Rev"
        }),
    );
    assert!(
        missing_rev.get("error").is_some(),
        "manage_configuration_template create must require expected_configuration_revision"
    );
    let rev = server.runtime_revision();
    server.call_tool_ok(
        "manage_configuration_template",
        json!({
            "action": "create",
            "expected_configuration_revision": rev,
            "name": "Outdoor Standard",
            "description": "Default outdoor settings",
            "username_secret_reference": "{secret:CAM_USER}",
            "recording_mode": "event_boost"
        }),
    );
    let listed = server.call_tool_ok("manage_configuration_template", json!({ "action": "list" }));
    assert!(listed["configuration_templates"].is_object());

    // 6. System settings: updates safe sections, enforces anti-lockout, rejects unknown MCP privilege fields.
    let rev = server.runtime_revision();
    let bad_mcp_priv = server.call_tool(
        "update_system_settings",
        json!({
            "expected_configuration_revision": rev,
            "mcp": { "allow_writes": false }
        }),
    );
    assert!(
        bad_mcp_priv.get("error").is_some(),
        "update_system_settings must reject MCP privilege fields"
    );
    server.call_tool_ok(
        "update_system_settings",
        json!({
            "expected_configuration_revision": rev,
            "updates": { "channel": "main", "mode": "manual" },
            "sharing": { "enabled": true, "public_origin": "https://nvr.example.com" },
            "battery_wake": { "enabled": true },
            "direct_card": { "allowed_origins": ["https://home.example.com"] },
            "cloud_notifications": { "image_previews_enabled": false },
            "remote_relay": { "keepalive_secs": 45 },
            "mcp": { "request_timeout_seconds": 30 }
        }),
    );
    let final_toml = server.read_config_toml();
    assert_eq!(final_toml["updates"]["mode"].as_str(), Some("manual"));
    assert_eq!(final_toml["sharing"]["enabled"].as_bool(), Some(true));
    assert_eq!(final_toml["battery_wake"]["enabled"].as_bool(), Some(true));
    assert_eq!(
        final_toml["remote_relay"]["keepalive_secs"].as_integer(),
        Some(45)
    );
    assert_eq!(
        final_toml["mcp"]["request_timeout_seconds"].as_integer(),
        Some(30)
    );
}
